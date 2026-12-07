use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use url::Url;

#[path = "douyin_public.rs"]
mod douyin_public;

const DEFAULT_VIDEO_FORMAT: &str = "bv[height<=1080][vcodec^=avc1]+ba[ext=m4a]/b[height<=1080][vcodec^=avc1][acodec^=mp4a]/bv[height<=1080]+ba/b[height<=1080]/bv+ba/b/bv";
const SOURCE_ERROR: &str = "Enter a single video link from YouTube, Bilibili, X, TikTok, Instagram, Douyin, Facebook, Xiaohongshu, Pinterest or Reddit";
const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;
const MAX_COOKIE_FILE: u64 = 2 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(45);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Platform {
    Youtube,
    Bilibili,
    X,
    Tiktok,
    Instagram,
    Douyin,
    Facebook,
    Xiaohongshu,
    Pinterest,
    Reddit,
}

impl Platform {
    fn title(self) -> &'static str {
        match self {
            Self::Youtube => "YouTube",
            Self::Bilibili => "Bilibili",
            Self::Douyin => "Douyin",
            Self::X => "X",
            Self::Tiktok => "TikTok",
            Self::Instagram => "Instagram",
            Self::Facebook => "Facebook",
            Self::Xiaohongshu => "Xiaohongshu",
            Self::Pinterest => "Pinterest",
            Self::Reddit => "Reddit",
        }
    }

    fn extractors(self) -> &'static str {
        match self {
            Self::Youtube => "youtube,youtube:clip,youtube:tab,end",
            Self::Bilibili => "bilibili,bilibilibangumi,end",
            Self::X => "twitter,end",
            Self::Tiktok => "tiktok,vm.tiktok,end",
            Self::Instagram => "instagram,end",
            Self::Douyin => "douyin,end",
            Self::Facebook => "facebook,facebook:reel,end",
            Self::Xiaohongshu => "xiaohongshu,end",
            Self::Pinterest => "pinterest,end",
            Self::Reddit => "reddit,end",
        }
    }

    fn cookies_variable(self) -> &'static str {
        match self {
            Self::Youtube => "OPENCREATOR_YTDLP_COOKIES_YOUTUBE",
            Self::Bilibili => "OPENCREATOR_YTDLP_COOKIES_BILIBILI",
            Self::X => "OPENCREATOR_YTDLP_COOKIES_X",
            Self::Tiktok => "OPENCREATOR_YTDLP_COOKIES_TIKTOK",
            Self::Instagram => "OPENCREATOR_YTDLP_COOKIES_INSTAGRAM",
            Self::Douyin => "OPENCREATOR_YTDLP_COOKIES_DOUYIN",
            Self::Facebook => "OPENCREATOR_YTDLP_COOKIES_FACEBOOK",
            Self::Xiaohongshu => "OPENCREATOR_YTDLP_COOKIES_XIAOHONGSHU",
            Self::Pinterest => "OPENCREATOR_YTDLP_COOKIES_PINTEREST",
            Self::Reddit => "OPENCREATOR_YTDLP_COOKIES_REDDIT",
        }
    }
}

struct Source {
    platform: Platform,
    url: Url,
    short_link: bool,
}

pub fn normalize_video_url(raw: &str) -> Result<String> {
    Ok(parse_source(raw)?.url.into())
}

fn parse_source(value: &str) -> Result<Source> {
    let input = value
        .trim()
        .trim_end_matches(['。', '，', '！', '）', '】', '」']);
    ensure!(input.len() <= 4096, "{SOURCE_ERROR}");
    if !input.contains(char::is_whitespace)
        && let Ok(url) = Url::parse(input)
    {
        return parse_source_url(url);
    }
    let mut found: Option<Source> = None;
    for (start, _) in input.match_indices("http") {
        if input[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || "/?=&%#_-.@".contains(c))
        {
            continue;
        }
        let part = input[start..]
            .split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '<' | '>' | '"' | '「' | '」' | '【' | '】' | '，' | '。' | '！' | '）'
                    )
            })
            .next()
            .unwrap_or_default()
            .trim_end_matches([')', ']', ',', '.', '!']);
        if let Some(scheme) = part.split_once("://").map(|(scheme, _)| scheme)
            && matches!(scheme, "http" | "https")
            && let Ok(url) = Url::parse(part)
            && let Ok(source) = parse_source_url(url)
        {
            if let Some(previous) = &found {
                ensure!(previous.url == source.url, "{SOURCE_ERROR}");
            } else {
                found = Some(source);
            }
        }
    }
    found.context(SOURCE_ERROR)
}

fn parse_source_url(mut url: Url) -> Result<Source> {
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none(),
        "{SOURCE_ERROR}"
    );
    let host = url.host_str().context(SOURCE_ERROR)?;
    let components: Vec<_> = url.path().trim_matches('/').split('/').collect();
    let (platform, short_link) = match (host, components.as_slice()) {
        ("youtube.com" | "www.youtube.com" | "m.youtube.com", ["clip", id]) if token(id) => {
            url = Url::parse(&format!("https://www.youtube.com/clip/{id}"))?;
            (Platform::Youtube, false)
        }
        ("youtube-nocookie.com" | "www.youtube-nocookie.com", ["embed", id]) => {
            url = Url::parse(&super::normalize_youtube_url(&format!(
                "https://www.youtube.com/embed/{id}"
            ))?)?;
            (Platform::Youtube, false)
        }
        (
            "youtu.be" | "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com",
            _,
        ) => {
            let normalized = super::normalize_youtube_url(url.as_str()).or_else(|error| {
                if host == "music.youtube.com" {
                    let mut alias = url.clone();
                    alias
                        .set_host(Some("www.youtube.com"))
                        .context(SOURCE_ERROR)?;
                    super::normalize_youtube_url(alias.as_str())
                } else {
                    Err(error)
                }
            })?;
            url = Url::parse(&normalized)?;
            (Platform::Youtube, false)
        }
        ("b23.tv", [id]) if token(id) => (Platform::Bilibili, true),
        ("bilibili.com" | "www.bilibili.com" | "m.bilibili.com", ["video", id])
            if bilibili_id(id) =>
        {
            let mut parts = url.query_pairs().filter(|(key, _)| key == "p");
            let part = parts.next().map(|(_, part)| part.parse::<u32>());
            ensure!(
                parts.next().is_none(),
                "Bilibili link has multiple part numbers"
            );
            let part = part
                .transpose()
                .context("Invalid Bilibili part number")?
                .unwrap_or(1);
            ensure!(part > 0, "Invalid Bilibili part number");
            url = Url::parse(&format!("https://www.bilibili.com/video/{id}?p={part}"))?;
            (Platform::Bilibili, false)
        }
        ("bilibili.com" | "www.bilibili.com", ["bangumi", "play", id])
            if id.strip_prefix("ep").is_some_and(digits) =>
        {
            (Platform::Bilibili, false)
        }
        (
            "x.com" | "www.x.com" | "mobile.x.com" | "twitter.com" | "www.twitter.com"
            | "mobile.twitter.com",
            parts,
        ) if twitter_status(parts) => (Platform::X, false),
        ("vm.tiktok.com" | "vt.tiktok.com", [id]) if token(id) => (Platform::Tiktok, true),
        ("tiktok.com" | "www.tiktok.com", ["t", id]) if token(id) => (Platform::Tiktok, true),
        ("tiktok.com" | "www.tiktok.com" | "m.tiktok.com", [user, "video", id])
            if user.strip_prefix('@').is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            }) && digits(id) =>
        {
            url.set_host(Some("www.tiktok.com")).context(SOURCE_ERROR)?;
            (Platform::Tiktok, false)
        }
        ("instagram.com" | "www.instagram.com", ["reel" | "reels" | "p" | "tv", id])
            if token(id) =>
        {
            (Platform::Instagram, false)
        }
        ("v.douyin.com", [id]) if token(id) => {
            url = Url::parse(&format!("https://v.douyin.com/{id}/"))?;
            (Platform::Douyin, true)
        }
        ("douyin.com" | "www.douyin.com" | "m.douyin.com", ["video", id])
        | ("iesdouyin.com" | "www.iesdouyin.com", ["share", "video", id])
            if digits(id) =>
        {
            url = Url::parse(&format!("https://www.douyin.com/video/{id}"))?;
            (Platform::Douyin, false)
        }
        (
            "douyin.com" | "www.douyin.com" | "m.douyin.com",
            ["jingxuan"] | ["jingxuan", "search"] | ["jingxuan", "search", _] | ["user", _],
        ) => {
            let mut ids = url.query_pairs().filter(|(key, _)| key == "modal_id");
            let id = ids.next().map(|(_, value)| value).context(SOURCE_ERROR)?;
            ensure!(digits(&id) && ids.next().is_none(), "{SOURCE_ERROR}");
            url = Url::parse(&format!("https://www.douyin.com/video/{id}"))?;
            (Platform::Douyin, false)
        }
        ("fb.watch", [id]) if token(id) => (Platform::Facebook, true),
        ("facebook.com" | "www.facebook.com" | "m.facebook.com", ["watch"])
            if url
                .query_pairs()
                .any(|(key, value)| key == "v" && digits(&value)) =>
        {
            (Platform::Facebook, false)
        }
        (
            "facebook.com" | "www.facebook.com" | "m.facebook.com",
            ["reel" | "videos", id] | [_, "videos", id],
        ) if digits(id) => (Platform::Facebook, false),
        ("xhslink.com" | "www.xhslink.com", [id] | ["a", id] | ["o", id]) if token(id) => {
            (Platform::Xiaohongshu, true)
        }
        (
            "xiaohongshu.com" | "www.xiaohongshu.com",
            ["explore", id] | ["discovery", "item", id],
        ) if id.len() == 24 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            let id = id.to_ascii_lowercase();
            url.set_host(Some("www.xiaohongshu.com"))
                .context(SOURCE_ERROR)?;
            url.set_path(&format!("/explore/{id}"));
            (Platform::Xiaohongshu, false)
        }
        ("pin.it", [id]) if token(id) => (Platform::Pinterest, true),
        ("pinterest.com" | "www.pinterest.com", ["pin", id]) if digits(id) => {
            (Platform::Pinterest, false)
        }
        ("redd.it" | "v.redd.it", [id]) if alphanumeric(id) => (Platform::Reddit, true),
        (host, ["r", community, "s", id])
            if reddit_host(host) && token(community) && alphanumeric(id) =>
        {
            (Platform::Reddit, true)
        }
        (host, ["comments", id, ..] | ["r" | "user", _, "comments", id, ..])
            if reddit_host(host) && alphanumeric(id) =>
        {
            (Platform::Reddit, false)
        }
        _ => bail!("{SOURCE_ERROR}"),
    };

    url.set_scheme("https")
        .map_err(|_| anyhow::anyhow!(SOURCE_ERROR))?;
    url.set_fragment(None);
    Ok(Source {
        platform,
        url,
        short_link,
    })
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn alphanumeric(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn bilibili_id(value: &str) -> bool {
    if let Some(id) = value.strip_prefix("BV") {
        alphanumeric(id)
    } else {
        value.strip_prefix("av").is_some_and(digits)
    }
}

fn twitter_status(parts: &[&str]) -> bool {
    let (id, suffix) = match parts {
        ["i", "web", "status", id, suffix @ ..]
        | [_, "status", id, suffix @ ..]
        | ["statuses", id, suffix @ ..] => (id, suffix),
        _ => return false,
    };
    digits(id)
        && matches!(suffix, [] | ["video", _])
        && suffix.last().is_none_or(|index| digits(index))
}

fn reddit_host(host: &str) -> bool {
    matches!(
        host,
        "reddit.com" | "www.reddit.com" | "old.reddit.com" | "np.reddit.com" | "m.reddit.com"
    )
}

async fn resolve_source(value: &str) -> Result<Source> {
    let mut source = parse_source(value)?;
    if !source.short_link {
        return Ok(source);
    }
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    let client = match CLIENT.get() {
        Some(client) => client,
        None => {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()
                .context("Initialize platform link resolver")?;
            CLIENT.get_or_init(|| client)
        }
    };
    for _ in 0..5 {
        // Validate the redirect before making any request to it.
        let response = client
            .get(source.url.clone())
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    DownloadIssue::new(
                        "timeout",
                        format!(
                            "Hết thời gian mở liên kết rút gọn {}.",
                            source.platform.title()
                        ),
                    )
                } else {
                    DownloadIssue::new(
                        "network",
                        format!(
                            "Không kết nối được với liên kết rút gọn {}.",
                            source.platform.title()
                        ),
                    )
                }
            })?;
        if response.status().as_u16() == 403 || response.status().as_u16() == 429 {
            return Err(classify_failure(
                source.platform,
                &format!("HTTP Error {}", response.status().as_u16()),
            )
            .into());
        }
        ensure!(
            response.status().is_redirection(),
            "Platform link did not redirect to a public video ({})",
            response.status()
        );
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .context("The platform redirect did not include a video URL")?
            .to_str()
            .context("The platform returned an invalid redirect")?;
        let destination = source
            .url
            .join(location)
            .context("Invalid platform redirect URL")?;
        let next = parse_source(destination.as_str())
            .context("Platform link redirected outside supported video URLs")?;
        ensure!(
            next.platform == source.platform,
            "Platform link redirected to a different platform"
        );
        source = next;
        if !source.short_link {
            return Ok(source);
        }
    }
    bail!("Platform link redirected too many times")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProbe {
    pub id: String,
    pub title: String,
    pub requested_url: String,
    pub url: String,
    platform: Platform,
    pub uploader: Option<String>,
    pub thumbnail_url: Option<String>,
    pub duration: Option<f64>,
    pub language: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub formats: Vec<DownloadFormat>,
    pub options: Vec<DownloadOption>,
    #[serde(skip)]
    public_douyin: Option<douyin_public::Clip>,
}

#[derive(Debug)]
pub struct DownloadIssue {
    pub code: &'static str,
    message: String,
}

impl DownloadIssue {
    fn new(code: &'static str, message: String) -> Self {
        Self { code, message }
    }
}

impl std::fmt::Display for DownloadIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DownloadIssue {}

fn classify_failure(platform: Platform, details: &str) -> DownloadIssue {
    let name = platform.title();
    let details = details.to_ascii_lowercase();
    let (code, message) = if details.contains("proxy") && details.contains("403") {
        (
            "proxy_denied",
            format!("Proxy của máy chủ chặn kết nối tới {name} (HTTP 403)."),
        )
    } else if details.contains("fresh cookies")
        || details.contains("sign in")
        || details.contains("login required")
        || details.contains("authentication required")
        || details.contains("invalid netscape")
    {
        (
            "session_required",
            format!(
                "{name} yêu cầu phiên hợp lệ. Cấu hình tệp cookie Netscape mới của phiên bạn được phép dùng qua {}.",
                platform.cookies_variable()
            ),
        )
    } else if details.contains("http error 429")
        || details.contains("http error 412")
        || details.contains("too many requests")
    {
        (
            "rate_limited",
            format!("{name} đang giới hạn yêu cầu. Hãy thử lại sau."),
        )
    } else if details.contains("http error 403")
        || details.contains("access denied")
        || details.contains("not available in your country")
    {
        (
            "platform_denied",
            format!(
                "{name} hoặc máy chủ tệp từ chối truy cập. Kiểm tra quyền xem video và thử phân tích lại liên kết."
            ),
        )
    } else if details.contains("private video")
        || details.contains("video unavailable")
        || details.contains("http error 404")
        || details.contains("has been removed")
    {
        (
            "video_unavailable",
            format!("Không tìm thấy video khả dụng trên {name}. Kiểm tra liên kết và quyền xem."),
        )
    } else if details.contains("requested format is not available") {
        (
            "format_unavailable",
            format!(
                "Định dạng đã chọn không còn khả dụng trên {name}. Hãy phân tích lại và chọn định dạng khác."
            ),
        )
    } else if details.contains("timed out")
        || details.contains("temporarily unavailable")
        || details.contains("name resolution")
        || details.contains("http error 5")
    {
        (
            "network",
            format!("Không tải được từ {name} do lỗi kết nối hoặc dịch vụ. Hãy thử lại sau."),
        )
    } else {
        (
            "extractor_failed",
            format!("Không đọc được video từ {name}. Kiểm tra liên kết và bản yt-dlp đang dùng."),
        )
    };
    DownloadIssue::new(code, message)
}

async fn run_downloader(
    mut command: Command,
    platform: Platform,
    limit: Duration,
) -> Result<Output> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| DownloadIssue::new("timeout", format!("Đã hết thời gian chờ tải từ {}.", platform.title())))?
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                DownloadIssue::new("missing_tool", "Chưa tìm thấy yt-dlp. Cài bản yt-dlp[default] hoặc cấu hình OPENCREATOR_YTDLP_PATH trên máy chủ.".into())
            } else {
                DownloadIssue::new("runtime_unavailable", "Máy chủ không khởi chạy được yt-dlp. Kiểm tra quyền chạy và cấu hình bộ tải.".into())
            }
        })?;
    if !output.status.success() {
        return Err(classify_failure(platform, &String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(output)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadFormat {
    id: String,
    ext: Option<String>,
    video_codec: Option<String>,
    audio_codec: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    bitrate_kbps: Option<f64>,
    bytes: Option<u64>,
    language: Option<String>,
    has_video: bool,
    has_audio: bool,
}

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DownloadOption {
    pub id: String,
    pub media_type: &'static str,
    pub container: String,
    pub audio_language: Option<String>,
    pub subtitle_language: Option<String>,
    pub subtitle_name: Option<String>,
    pub subtitle_source: Option<&'static str>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub bitrate_kbps: Option<f64>,
    pub estimated_bytes: Option<u64>,
    pub video_format_id: Option<String>,
    pub audio_format_id: Option<String>,
    pub playlist_index: Option<usize>,
}

#[derive(Deserialize, Default)]
struct RawProbe {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    formats: Option<Vec<RawFormat>>,
    uploader: Option<String>,
    channel: Option<String>,
    thumbnail: Option<String>,
    duration: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    language: Option<String>,
    subtitles: Option<BTreeMap<String, Vec<RawSubtitle>>>,
    automatic_captions: Option<BTreeMap<String, Vec<RawSubtitle>>>,
    entries: Option<Vec<Option<RawProbe>>>,
    playlist_index: Option<usize>,
}

#[derive(Deserialize)]
struct RawFormat {
    format_id: String,
    ext: Option<String>,
    vcodec: Option<String>,
    acodec: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    tbr: Option<f64>,
    abr: Option<f64>,
    filesize: Option<f64>,
    filesize_approx: Option<f64>,
    language: Option<String>,
    has_drm: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawSubtitle {
    ext: Option<String>,
    name: Option<String>,
    url: Option<String>,
    data: Option<String>,
}

fn media_codec(codec: &Option<String>) -> bool {
    codec
        .as_deref()
        .is_some_and(|value| !value.is_empty() && value != "none")
}

fn format_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 128
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        && token.as_bytes()[0].is_ascii_alphanumeric()
}

fn available_formats(formats: Vec<RawFormat>, language: Option<&str>) -> Vec<DownloadFormat> {
    formats
        .into_iter()
        .filter(|format| {
            format.has_drm.as_ref().and_then(serde_json::Value::as_bool) != Some(true)
                && format_token(&format.format_id)
        })
        .filter_map(|format| {
            let has_video = media_codec(&format.vcodec)
                || (format.vcodec.is_none()
                    && matches!(
                        format.ext.as_deref(),
                        Some("mp4" | "m4v" | "mov" | "webm" | "mkv")
                    ));
            let has_audio = media_codec(&format.acodec)
                || (format.acodec.is_none()
                    && matches!(
                        format.ext.as_deref(),
                        Some("m4a" | "mp3" | "opus" | "aac" | "flac")
                    ));
            if !has_video && !has_audio {
                return None;
            }
            Some(DownloadFormat {
                id: format.format_id,
                ext: format.ext,
                video_codec: format.vcodec,
                audio_codec: format.acodec,
                width: format.width,
                height: format.height,
                fps: format.fps,
                bitrate_kbps: format.tbr.or(format.abr),
                bytes: format
                    .filesize
                    .or(format.filesize_approx)
                    .map(|size| size as u64),
                language: format.language.or_else(|| language.map(str::to_owned)),
                has_video,
                has_audio,
            })
        })
        .collect()
}

fn safe_video_container(ext: Option<&str>) -> &'static str {
    match ext {
        Some("mp4" | "m4v" | "mov") => "mp4",
        Some("webm") => "webm",
        _ => "mkv",
    }
}

fn best_audio_sources(formats: &[DownloadFormat]) -> BTreeMap<&str, &DownloadFormat> {
    let pure_audio = formats
        .iter()
        .any(|format| format.has_audio && !format.has_video);
    let mut result: BTreeMap<&str, &DownloadFormat> = BTreeMap::new();
    for format in formats
        .iter()
        .filter(|format| format.has_audio && (!pure_audio || !format.has_video))
    {
        let language = format.language.as_deref().unwrap_or("und");
        let existing = result
            .get(language)
            .and_then(|format| format.bitrate_kbps)
            .unwrap_or(0.0);
        if !result.contains_key(language) || format.bitrate_kbps.unwrap_or(0.0) >= existing {
            result.insert(language, format);
        }
    }
    result
}

fn media_options(formats: &[DownloadFormat], playlist_index: Option<usize>) -> Vec<DownloadOption> {
    let prefix = playlist_index
        .map(|index| format!("item-{index}-"))
        .unwrap_or_default();
    let audio_sources = best_audio_sources(formats);
    let mut options = Vec::new();
    let mut seen = HashSet::new();
    for video in formats.iter().rev().filter(|format| format.has_video) {
        if !seen.insert(video.id.as_str()) {
            continue;
        }
        let audio_tracks: Vec<_> = if video.has_audio
            || audio_sources.is_empty()
            || !formats
                .iter()
                .any(|format| format.has_audio && !format.has_video)
        {
            vec![None]
        } else {
            audio_sources
                .values()
                .filter(|audio| !audio.has_video)
                .map(|&audio| Some(audio))
                .collect()
        };
        for audio in audio_tracks {
            let container = match (video.ext.as_deref(), audio) {
                (ext, None) => safe_video_container(ext),
                (Some("mp4" | "m4v" | "mov"), Some(audio))
                    if audio.ext.as_deref() == Some("m4a") =>
                {
                    "mp4"
                }
                (Some("webm"), Some(audio)) if audio.ext.as_deref() == Some("webm") => "webm",
                _ => "mkv",
            };
            let pair_id = audio
                .map(|format| format!(":{}", format.id))
                .unwrap_or_default();
            options.push(DownloadOption {
                id: format!("{prefix}video-{}{pair_id}", video.id),
                media_type: "video",
                container: container.to_owned(),
                audio_language: audio
                    .and_then(|track| track.language.clone())
                    .or_else(|| video.language.clone()),
                width: video.width,
                height: video.height,
                fps: video.fps,
                bitrate_kbps: video.bitrate_kbps,
                estimated_bytes: match audio {
                    Some(audio) => video
                        .bytes
                        .zip(audio.bytes)
                        .map(|(video, audio)| video.saturating_add(audio)),
                    None => video.bytes,
                },
                video_format_id: Some(video.id.clone()),
                audio_format_id: audio.map(|format| format.id.clone()),
                playlist_index,
                ..Default::default()
            });
        }
    }
    for audio in audio_sources.values() {
        for bitrate in [320, 192, 128] {
            options.push(DownloadOption {
                id: format!("{prefix}audio-{bitrate}-{}", audio.id),
                media_type: "audio",
                container: "mp3".to_owned(),
                audio_language: audio.language.clone(),
                bitrate_kbps: Some(f64::from(bitrate)),
                audio_format_id: Some(audio.id.clone()),
                playlist_index,
                ..Default::default()
            });
        }
    }
    options
}

fn subtitle_options(
    tracks: BTreeMap<String, Vec<RawSubtitle>>,
    kind: &'static str,
    playlist_index: Option<usize>,
) -> Vec<DownloadOption> {
    let prefix = playlist_index
        .map(|index| format!("item-{index}-"))
        .unwrap_or_default();
    tracks
        .into_iter()
        .filter_map(|(language, formats)| {
            if language == "live_chat" || !format_token(&language) {
                return None;
            }
            let track = formats.into_iter().find(|item| {
                matches!(
                    item.ext.as_deref(),
                    Some("srt" | "vtt" | "ttml" | "srv3" | "ass")
                ) && (item.data.is_some()
                    || item.url.as_deref().is_some_and(|url| {
                        url.starts_with("https://") || url.starts_with("http://")
                    }))
            })?;
            Some(DownloadOption {
                id: format!("{prefix}subtitle-{kind}-{language}"),
                media_type: "subtitle",
                container: "srt".to_owned(),
                subtitle_language: Some(language),
                subtitle_name: track.name,
                subtitle_source: Some(kind),
                playlist_index,
                ..Default::default()
            })
        })
        .collect()
}

fn probe_options(
    raw: &mut RawProbe,
    index: Option<usize>,
) -> (Vec<DownloadFormat>, Vec<DownloadOption>) {
    let formats = available_formats(
        raw.formats.take().unwrap_or_default(),
        raw.language.as_deref(),
    );
    let mut options = media_options(&formats, index);
    options.extend(subtitle_options(
        raw.subtitles.take().unwrap_or_default(),
        "manual",
        index,
    ));
    options.extend(subtitle_options(
        raw.automatic_captions.take().unwrap_or_default(),
        "automatic",
        index,
    ));
    (formats, options)
}

fn public_douyin_id<'a>(source: &'a Source, error: &anyhow::Error) -> Option<&'a str> {
    let issue = error.downcast_ref::<DownloadIssue>()?;
    if source.platform != Platform::Douyin
        || !matches!(
            issue.code,
            "session_required" | "missing_tool" | "extractor_failed"
        )
        || std::env::var_os(source.platform.cookies_variable()).is_some()
    {
        return None;
    }
    source
        .url
        .path()
        .strip_prefix("/video/")
        .filter(|id| digits(id))
}

async fn probe_public_douyin(
    source: &Source,
    requested_url: &str,
    id: &str,
) -> Result<DownloadProbe> {
    let clip = douyin_public::inspect(id).await?;
    let title = clip.title.clone().unwrap_or_else(|| format!("Douyin {id}"));
    let (width, height, duration) = (Some(clip.width), Some(clip.height), Some(clip.duration));
    Ok(DownloadProbe {
        id: id.to_owned(),
        title,
        requested_url: requested_url.trim().to_owned(),
        url: source.url.to_string(),
        platform: Platform::Douyin,
        uploader: None,
        thumbnail_url: None,
        duration,
        language: None,
        width,
        height,
        formats: Vec::new(),
        options: vec![DownloadOption {
            id: douyin_public::OPTION_ID.into(),
            media_type: "video",
            container: "mp4".into(),
            width,
            height,
            ..Default::default()
        }],
        public_douyin: Some(clip),
    })
}

async fn probe_source(source: &Source, requested_url: &str) -> Result<DownloadProbe> {
    let (mut command, _cookies) = yt_dlp(source)?;
    command.args([
        "--dump-single-json",
        "--simulate",
        "--write-subs",
        "--write-auto-subs",
    ]);
    command.args([
        "--playlist-end",
        if source.platform == Platform::X {
            "16"
        } else {
            "1"
        },
    ]);
    command.arg("--").arg(source.url.as_str());
    let output = match run_downloader(command, source.platform, PROBE_TIMEOUT).await {
        Ok(output) => output,
        Err(error) => {
            if let Some(id) = public_douyin_id(source, &error) {
                return probe_public_douyin(source, requested_url, id).await;
            }
            return Err(error);
        }
    };
    let mut raw: RawProbe =
        serde_json::from_slice(&output.stdout).context("yt-dlp returned an invalid format list")?;
    let (formats, options) = if let Some(entries) = raw.entries.take() {
        ensure!(
            source.platform == Platform::X || entries.len() == 1,
            "The link must identify one video"
        );
        let mut formats = Vec::new();
        let mut options = Vec::new();
        for (index, entry) in entries.into_iter().enumerate() {
            if let Some(mut entry) = entry {
                let position = entry.playlist_index.unwrap_or(index + 1);
                let (item_formats, item_options) = probe_options(&mut entry, Some(position));
                formats.extend(item_formats);
                options.extend(item_options);
                raw.thumbnail = raw.thumbnail.take().or(entry.thumbnail);
                raw.uploader = raw.uploader.take().or(entry.uploader);
            }
        }
        (formats, options)
    } else {
        probe_options(&mut raw, None)
    };
    ensure!(
        !options.is_empty(),
        "No downloadable video, audio or subtitles were found"
    );
    let thumbnail_url = raw
        .thumbnail
        .filter(|thumbnail| thumbnail.starts_with("https://"));
    Ok(DownloadProbe {
        platform: source.platform,
        requested_url: requested_url.trim().to_owned(),
        url: source.url.to_string(),
        id: raw.id,
        title: raw.title,
        uploader: raw.uploader.or(raw.channel),
        thumbnail_url,
        duration: raw.duration,
        language: raw.language,
        width: raw
            .width
            .or_else(|| formats.iter().filter_map(|format| format.width).max()),
        height: raw
            .height
            .or_else(|| formats.iter().filter_map(|format| format.height).max()),
        formats,
        options,
        public_douyin: None,
    })
}

pub async fn probe(url: &str) -> Result<DownloadProbe> {
    let source = resolve_source(url).await?;
    probe_source(&source, url).await
}

pub async fn download(url: &str, dir: &Path) -> Result<PathBuf> {
    let source = resolve_source(url).await?;
    download_media(&source, dir, None, None).await
}

pub async fn download_selected(url: &str, dir: &Path, option_id: &str) -> Result<PathBuf> {
    let source = resolve_source(url).await?;
    let probe = probe_source(&source, url).await?;
    download_choice(&source, dir, &probe, option_id).await
}

pub async fn download_from_probe(
    probe: &DownloadProbe,
    dir: &Path,
    option_id: &str,
) -> Result<PathBuf> {
    let source = parse_source(&probe.url)?;
    download_choice(&source, dir, probe, option_id).await
}

async fn download_choice(
    source: &Source,
    dir: &Path,
    probe: &DownloadProbe,
    option_id: &str,
) -> Result<PathBuf> {
    let option = probe
        .options
        .iter()
        .find(|option| option.id == option_id)
        .context("The selected option is no longer available. Analyze the video again")?;
    if let Some(clip) = &probe.public_douyin {
        return douyin_public::download(&probe.id, clip, dir).await;
    }
    if option.media_type == "subtitle" {
        download_caption(source, dir, option).await
    } else {
        download_media(source, dir, Some(option), None).await
    }
}

pub async fn download_with_captions(
    url: &str,
    dir: &Path,
    language: Option<&str>,
) -> Result<(PathBuf, Option<PathBuf>)> {
    let source = resolve_source(url).await?;
    let language_pattern = match language {
        Some(language) => {
            ensure!(
                format_token(language),
                "Invalid requested subtitle language"
            );
            format!("(?i)^{}(?:-[a-z0-9]+)*$", language.replace('.', r"\."))
        }
        None => r"(?i)^[a-z]+(?:-[a-z0-9]+)*-orig$".to_owned(),
    };
    let video = download_media(&source, dir, None, Some(&language_pattern)).await?;
    let output_dir = video
        .parent()
        .context("The download has no output directory")?;
    let mut entries = tokio::fs::read_dir(output_dir).await?;
    let mut best = None;
    while let Some(entry) = entries.next_entry().await? {
        let filename = entry.file_name();
        let Some(tag) = filename
            .to_str()
            .and_then(|name| name.strip_prefix("source."))
            .and_then(|name| name.strip_suffix(".srt"))
        else {
            continue;
        };
        if !format_token(tag) {
            continue;
        }
        let is_original = tag.ends_with("-orig");
        let priority = match language {
            Some(language) if tag.eq_ignore_ascii_case(language) => 1,
            Some(language)
                if tag
                    .get(..language.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(language))
                    && tag.as_bytes().get(language.len()) == Some(&b'-') =>
            {
                if is_original {
                    0
                } else {
                    2
                }
            }
            None if is_original => 0,
            _ => continue,
        };
        if let Ok(path) = validated_path(output_dir, entry.path()).await {
            let rank = (priority, tag.to_owned());
            if best.as_ref().is_none_or(|(previous, _)| rank < *previous) {
                best = Some((rank, path));
            }
        }
    }
    Ok((video, best.map(|(_, path)| path)))
}

pub async fn preferred_captions(
    url: &str,
    dir: &Path,
    language: Option<&str>,
) -> Result<Option<PathBuf>> {
    let source = resolve_source(url).await?;
    let probe = probe_source(&source, url).await?;
    let wanted = language.or(probe.language.as_deref());
    let captions = probe
        .options
        .iter()
        .filter(|option| option.media_type == "subtitle" && option.playlist_index.unwrap_or(1) == 1)
        .filter_map(|option| {
            let tag = option.subtitle_language.as_deref()?;
            let rank = match wanted {
                Some(wanted) if tag.eq_ignore_ascii_case(wanted) => 0,
                Some(wanted)
                    if tag
                        .split('-')
                        .next()
                        .zip(wanted.split('-').next())
                        .is_some_and(|(tag, wanted)| tag.eq_ignore_ascii_case(wanted)) =>
                {
                    1
                }
                None if tag.ends_with("-orig") => 0,
                None if option.subtitle_source == Some("manual") => 1,
                _ => return None,
            };
            Some(((rank, option.subtitle_source != Some("manual")), option))
        })
        .min_by_key(|(rank, _)| *rank);
    match captions {
        Some((_, option)) => download_caption(&source, dir, option).await.map(Some),
        None => Ok(None),
    }
}

fn yt_dlp(source: &Source) -> Result<(Command, Option<tempfile::NamedTempFile>)> {
    let program = std::env::var_os("OPENCREATOR_YTDLP_PATH").unwrap_or_else(|| "yt-dlp".into());
    let mut command = Command::new(program);
    command.args([
        "--ignore-config",
        "--no-plugin-dirs",
        "--compat-options",
        "no-certifi",
        "--encoding",
        "utf-8",
        "--no-playlist",
        "--no-progress",
        "--no-overwrites",
        "--js-runtimes",
        "node",
        "--socket-timeout",
        "20",
        "--retries",
        "2",
        "--fragment-retries",
        "2",
        "--extractor-retries",
        "1",
        "--abort-on-unavailable-fragments",
        "--use-extractors",
        source.platform.extractors(),
    ]);
    if let Some(deno) = std::env::var_os("OPENCREATOR_DENO_PATH") {
        let mut runtime = std::ffi::OsString::from("deno:");
        runtime.push(deno);
        command
            .args(["--no-js-runtimes", "--js-runtimes"])
            .arg(runtime);
    }
    if source.platform == Platform::Douyin
        && let Some(directory) = std::env::var_os("OPENCREATOR_DOUYIN_PLUGIN_DIR")
    {
        command.arg("--plugin-dirs").arg(directory);
    }
    let cookie_file =
        if let Some(cookie_path) = std::env::var_os(source.platform.cookies_variable()) {
            let invalid = || {
                DownloadIssue::new(
                    "cookie_file_invalid",
                    format!(
                        "Hãy kiểm tra tệp cookie Netscape đọc được, tối đa 2 MiB, tại {}.",
                        source.platform.cookies_variable()
                    ),
                )
            };
            let metadata = std::fs::metadata(&cookie_path).map_err(|_| invalid())?;
            if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_COOKIE_FILE {
                return Err(invalid().into());
            }
            let input = std::fs::File::open(cookie_path).map_err(|_| invalid())?;
            let mut copy = tempfile::NamedTempFile::new()
                .context("Create a private copy of the platform cookies")?;
            let bytes = std::io::copy(&mut input.take(MAX_COOKIE_FILE + 1), copy.as_file_mut())
                .map_err(|_| invalid())?;
            if bytes == 0 || bytes > MAX_COOKIE_FILE {
                return Err(invalid().into());
            }
            command.arg("--cookies").arg(copy.path());
            Some(copy)
        } else {
            None
        };
    Ok((command, cookie_file))
}

async fn download_media(
    source: &Source,
    dir: &Path,
    selection: Option<&DownloadOption>,
    caption_pattern: Option<&str>,
) -> Result<PathBuf> {
    if selection
        .and_then(|option| option.estimated_bytes)
        .is_some_and(|size| size > MAX_DOWNLOAD)
    {
        return Err(DownloadIssue::new(
            "file_too_large",
            "Định dạng đã chọn vượt giới hạn 1 GiB. Hãy chọn độ phân giải thấp hơn.".into(),
        )
        .into());
    }
    let dir = tokio::fs::canonicalize(dir)
        .await
        .context("Resolve the download directory")?;
    let (mut command, _cookies) = yt_dlp(source)?;
    let playlist_index = selection.and_then(|item| item.playlist_index).unwrap_or(1);
    if source.platform == Platform::Bilibili {
        command.args(["--http-chunk-size", "1M"]);
    }
    command
        .args(["--playlist-items", &playlist_index.to_string()])
        .args([
            "--no-simulate",
            "--concurrent-fragments",
            "4",
            "--max-filesize",
            "1G",
            "--match-filters",
            "!is_live",
            "--print",
            "after_move:filepath",
            "--output",
            "source.%(ext)s",
            "--paths",
        ])
        .arg(&dir);
    match selection {
        Some(audio) if audio.media_type == "audio" => {
            let format_id = audio
                .audio_format_id
                .as_deref()
                .context("Missing selected audio format")?;
            let quality = format!("{}K", audio.bitrate_kbps.unwrap_or(192.0));
            command.args([
                "--format",
                format_id,
                "--extract-audio",
                "--audio-format",
                "mp3",
                "--audio-quality",
                &quality,
            ]);
        }
        Some(video) => {
            let format_id = video
                .video_format_id
                .as_deref()
                .context("Missing selected video format")?;
            let selector = match &video.audio_format_id {
                Some(audio_id) => format!("{format_id}+{audio_id}"),
                None => format_id.to_owned(),
            };
            command.args([
                "--format",
                &selector,
                "--merge-output-format",
                &video.container,
                "--remux-video",
                &video.container,
            ]);
        }
        None => {
            if source.platform == Platform::Bilibili {
                // A video can advertise DASH streams that its CDN rejects. Pick a playable pair.
                command.arg("--check-formats");
            }
            command.args([
                "--format",
                DEFAULT_VIDEO_FORMAT,
                "--merge-output-format",
                "mp4/mkv",
            ]);
        }
    }
    if let Some(pattern) = caption_pattern {
        command.args(["--ignore-errors", "--write-subs", "--write-auto-subs"]);
        subtitle_args(&mut command, pattern);
    }
    command.arg("--").arg(source.url.as_str());
    let output = match run_downloader(command, source.platform, DOWNLOAD_TIMEOUT).await {
        Ok(output) => output,
        Err(error) => {
            if selection.is_none()
                && let Some(id) = public_douyin_id(source, &error)
            {
                let clip = douyin_public::inspect(id).await?;
                return douyin_public::download(id, &clip, &dir).await;
            }
            return Err(error);
        }
    };
    let stdout = std::str::from_utf8(&output.stdout).context("Read the download result")?;
    let mut reported = stdout.lines().filter(|line| !line.is_empty());
    let path = reported.next().ok_or_else(|| {
        DownloadIssue::new(
            "no_media",
            "Không có tệp hoàn tất. Hãy kiểm tra video đã phát xong và chọn định dạng dưới 1 GiB."
                .into(),
        )
    })?;
    ensure!(
        reported.next().is_none(),
        "yt-dlp reported more than one downloaded file"
    );
    let path = validated_path(&dir, dir.join(path)).await?;
    if tokio::fs::metadata(&path).await?.len() > MAX_DOWNLOAD {
        return Err(DownloadIssue::new(
            "file_too_large",
            "Tệp tải vượt giới hạn 1 GiB. Hãy chọn độ phân giải thấp hơn.".into(),
        )
        .into());
    }
    Ok(path)
}

async fn download_caption(source: &Source, dir: &Path, option: &DownloadOption) -> Result<PathBuf> {
    let dir = tokio::fs::canonicalize(dir)
        .await
        .context("Resolve the subtitle directory")?;
    let staging = tempfile::tempdir_in(&dir).context("Create a subtitle staging directory")?;
    let lang = option
        .subtitle_language
        .as_deref()
        .context("The subtitle language is missing")?;
    // The probe filters language tokens. Only "." has special meaning inside this regex.
    let regex = format!("^{}$", lang.replace('.', r"\."));
    let playlist_index = option.playlist_index.unwrap_or(1);
    let (mut command, _cookies) = yt_dlp(source)?;
    command.args([
        "--playlist-items",
        &playlist_index.to_string(),
        "--skip-download",
    ]);
    if option.subtitle_source == Some("automatic") {
        command.args(["--write-auto-subs", "--no-write-subs"]);
    } else {
        command.args(["--write-subs", "--no-write-auto-subs"]);
    }
    subtitle_args(&mut command, &regex);
    command
        .args(["--output", "source.%(ext)s", "--paths"])
        .arg(staging.path())
        .arg("--")
        .arg(source.url.as_str());
    run_downloader(command, source.platform, PROBE_TIMEOUT).await?;
    let mut entries = tokio::fs::read_dir(staging.path()).await?;
    let mut matching = None;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().is_some_and(|ext| ext == "srt") {
            ensure!(
                matching.is_none(),
                "yt-dlp returned multiple subtitle files"
            );
            matching = Some(entry.path());
        }
    }
    let path = validated_path(
        staging.path(),
        matching.context("The selected native subtitle track is no longer available")?,
    )
    .await?;
    let filename = path.file_name().context("The subtitle file has no name")?;
    let destination = dir.join(filename);
    tokio::fs::hard_link(path, &destination)
        .await
        .context("Publish the native subtitle file")?;
    Ok(destination)
}

fn subtitle_args(command: &mut Command, pattern: &str) {
    command.args([
        "--sub-langs",
        pattern,
        "--sub-format",
        "srt/vtt/ttml/srv3/ass",
        "--convert-subs",
        "srt",
    ]);
}

async fn validated_path(dir: &Path, path: PathBuf) -> Result<PathBuf> {
    let path = tokio::fs::canonicalize(path)
        .await
        .context("Locate the downloaded file")?;
    let dir = tokio::fs::canonicalize(dir)
        .await
        .context("Resolve the download directory")?;
    ensure!(
        path.parent() == Some(dir.as_path()),
        "yt-dlp reported a file outside its output directory"
    );
    let metadata = tokio::fs::metadata(&path)
        .await
        .context("Inspect the downloaded file")?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "yt-dlp returned an empty download"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_shared_video_links() {
        let inputs = [
            (
                "https://www.youtube-nocookie.com/embed/g-bepPPPNE8?rel=0",
                "https://www.youtube.com/watch?v=g-bepPPPNE8",
            ),
            (
                "https://www.youtube.com/clip/UgkxExample-ABC?si=tracking",
                "https://www.youtube.com/clip/UgkxExample-ABC",
            ),
            (
                "Xem thử https://youtu.be/g-bepPPPNE8?si=tracking",
                "https://www.youtube.com/watch?v=g-bepPPPNE8",
            ),
            (
                "https://m.bilibili.com/video/BV1bK411W797?p=2&share_source=copy_web",
                "https://www.bilibili.com/video/BV1bK411W797?p=2",
            ),
            (
                "复制打开抖音，https://v.douyin.com/Example_1/?foo=1 复制链接。",
                "https://v.douyin.com/Example_1/",
            ),
            (
                "https://www.iesdouyin.com/share/video/7711292373691219880/",
                "https://www.douyin.com/video/7711292373691219880",
            ),
            (
                "https://www.douyin.com/user/Example?modal_id=7711292373691219880",
                "https://www.douyin.com/video/7711292373691219880",
            ),
        ];
        for (input, canonical) in inputs {
            assert_eq!(normalize_video_url(input).unwrap(), canonical);
        }
    }

    #[test]
    fn rejects_collections_mixed_links_and_ambiguous_parts() {
        for input in [
            "https://www.youtube.com/playlist?list=example",
            "https://www.bilibili.com/video/BV1bK411W797?p=1&p=2",
            "https://www.douyin.com/user/Example",
            "https://www.douyin.com/user/Example?modal_id=1&modal_id=2",
            "Link https://www.douyin.com/video/1 và https://www.douyin.com/video/2",
            "Link https://example.com/?next=https://www.douyin.com/video/1",
            "https://v.douyin.com@127.0.0.1/Example",
        ] {
            assert!(normalize_video_url(input).is_err(), "{input}");
        }
    }

    #[test]
    fn distinguishes_network_block_from_platform_session_and_hides_diagnostics() {
        for (platform, diagnostic, code) in [
            (
                Platform::Youtube,
                "ProxyError: tunnel failed: 403 Forbidden",
                "proxy_denied",
            ),
            (
                Platform::Douyin,
                "ERROR: Fresh cookies (not necessarily logged in) are needed",
                "session_required",
            ),
            (
                Platform::Bilibili,
                "ERROR: HTTP Error 403: Forbidden",
                "platform_denied",
            ),
            (
                Platform::Bilibili,
                "ERROR: HTTP Error 412: Precondition Failed",
                "rate_limited",
            ),
        ] {
            let diagnostic = format!("{diagnostic} PRIVATE-FIXTURE");
            let issue = classify_failure(platform, &diagnostic);
            assert_eq!(issue.code, code);
            assert!(!issue.to_string().contains("PRIVATE-FIXTURE"));
        }
    }
}
