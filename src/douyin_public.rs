use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
    time::Duration,
};

use anyhow::{Result, ensure};
use serde::Deserialize;
use tokio::{fs, io::AsyncWriteExt, process::Command};
use url::Url;

use super::{DOWNLOAD_TIMEOUT, DownloadIssue, MAX_DOWNLOAD};

const EMBED_ORIGIN: &str = "https://open.douyin.com/";
pub(super) const OPTION_ID: &str = "video-public-player";

#[derive(Deserialize)]
pub(super) struct Clip {
    url: String,
    pub title: Option<String>,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
}

fn media_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| {
            ["zjcdn.com", "douyinvod.com"].iter().any(|domain| {
                host == *domain
                    || host
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            })
        })
}

fn unavailable() -> DownloadIssue {
    DownloadIssue::new(
        "public_stream_unavailable",
        "Trình phát công khai của Douyin chưa cung cấp video cho liên kết này.".into(),
    )
}

pub(super) async fn inspect(id: &str) -> Result<Clip> {
    let dependency = || {
        DownloadIssue::new(
            "browser_dependency",
            "Chế độ Douyin không cookie cần Node.js, Playwright và Chromium có sandbox.".into(),
        )
    };
    let mut command = Command::new("node");
    command
        .args(["-e", include_str!("douyin_public.cjs"), id])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(26), command.output())
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| dependency())?;
    if !result.status.success() {
        let value: serde_json::Value =
            serde_json::from_slice(&result.stdout).unwrap_or(serde_json::Value::Null);
        return Err(if value["code"] == "browser_dependency" {
            dependency()
        } else {
            unavailable()
        }
        .into());
    }
    let clip: Clip = serde_json::from_slice(&result.stdout).map_err(|_| unavailable())?;
    if !Url::parse(&clip.url).is_ok_and(|url| media_url(&url))
        || clip.width == 0
        || clip.height == 0
        || !clip.duration.is_finite()
        || clip.duration <= 0.0
    {
        return Err(unavailable().into());
    }
    Ok(clip)
}

fn client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() < 4 && media_url(attempt.url()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    let client = reqwest::Client::builder()
        .redirect(redirect)
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(20))
        .timeout(DOWNLOAD_TIMEOUT)
        .build()?;
    Ok(CLIENT.get_or_init(|| client))
}

async fn fetch(clip: &Clip, dir: &Path) -> Result<PathBuf> {
    let url = Url::parse(&clip.url).map_err(|_| unavailable())?;
    ensure!(media_url(&url), "invalid Douyin media address");
    let network_error = || {
        DownloadIssue::new(
            "network",
            "Không tải được tệp từ trình phát công khai của Douyin.".into(),
        )
    };
    let mut response = client()?
        .get(url)
        .header(reqwest::header::REFERER, EMBED_ORIGIN)
        .send()
        .await
        .map_err(|_| network_error())?;
    if matches!(response.status().as_u16(), 403 | 404 | 410) {
        return Err(DownloadIssue::new(
            "public_stream_expired",
            "Địa chỉ phát công khai của Douyin đã hết hạn hoặc bị từ chối.".into(),
        )
        .into());
    }
    if response.status() != reqwest::StatusCode::OK {
        return Err(network_error().into());
    }
    if !response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            matches!(
                value.split(';').next(),
                Some("video/mp4" | "application/octet-stream")
            )
        })
    {
        return Err(unavailable().into());
    }
    let too_large =
        || DownloadIssue::new("file_too_large", "Video Douyin vượt giới hạn 1 GiB.".into());
    if response
        .content_length()
        .is_some_and(|size| size > MAX_DOWNLOAD)
    {
        return Err(too_large().into());
    }
    let staged = tempfile::Builder::new()
        .prefix("douyin-")
        .tempfile_in(dir)?;
    let mut file = fs::File::from_std(staged.reopen()?);
    let mut size = 0u64;
    while let Some(chunk) = response.chunk().await.map_err(|_| network_error())? {
        size += chunk.len() as u64;
        if size > MAX_DOWNLOAD {
            return Err(too_large().into());
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    let duration = crate::render::video_duration(staged.path())
        .await
        .map_err(|_| unavailable())?;
    ensure!(
        (duration as f64 / 1000.0 - clip.duration).abs() <= 0.8,
        "Tệp công khai Douyin chưa đủ thời lượng của video."
    );
    let path = dir.join("source.mp4");
    staged.persist_noclobber(&path)?;
    Ok(path)
}

pub(super) async fn download(id: &str, clip: &Clip, dir: &Path) -> Result<PathBuf> {
    match fetch(clip, dir).await {
        Err(error)
            if error
                .downcast_ref::<DownloadIssue>()
                .is_some_and(|issue| issue.code == "public_stream_expired") =>
        {
            fetch(&inspect(id).await?, dir).await
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_only_secure_douyin_cdn_addresses() {
        assert!(media_url(
            &Url::parse("https://v3-dy-o.zjcdn.com/video.mp4").unwrap()
        ));
        assert!(media_url(
            &Url::parse("https://v3.douyinvod.com/video.mp4").unwrap()
        ));
        for url in [
            "http://v3-dy-o.zjcdn.com/video.mp4",
            "https://v3-dy-o.zjcdn.com.evil.example/video.mp4",
            "https://fakezjcdn.com/video.mp4",
            "https://name@v3-dy-o.zjcdn.com/video.mp4",
            "https://v3-dy-o.zjcdn.com:8443/video.mp4",
            "https://127.0.0.1/video.mp4",
        ] {
            assert!(!media_url(&Url::parse(url).unwrap()), "{url}");
        }
    }
}
