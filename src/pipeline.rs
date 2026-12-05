use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncReadExt;

use crate::{media, provider::Provider, subtitle};

pub const SAMPLE: &str = "https://www.youtube.com/watch?v=g-bepPPPNE8";
pub const CAPTIONS_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Queued,
    Downloading,
    Extracting,
    Transcribing,
    Translating,
    Subtitles,
    Muxing,
    Done,
    Failed,
    Cancelled,
}

impl Stage {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

pub enum Input {
    Youtube(String),
    Local { path: PathBuf, publish: bool },
    CaptionsOnly,
}

pub struct Request {
    pub input: Input,
    pub captions: Option<PathBuf>,
    pub source: Option<String>,
    pub target: Option<String>,
    pub embed: bool,
    pub download_only: bool,
}

impl Request {
    pub fn uses_provider(&self) -> bool {
        !self.download_only && (self.captions.is_none() || self.target.is_some())
    }

    pub fn validate(&self) -> Result<()> {
        if let Input::Youtube(url) = &self.input {
            media::normalize_youtube_url(url)?;
        }
        if self.download_only {
            ensure!(
                matches!(self.input, Input::Youtube(_)),
                "download requires a YouTube URL"
            );
            return Ok(());
        }
        if matches!(self.input, Input::CaptionsOnly) {
            ensure!(self.captions.is_some(), "provide an SRT or WebVTT file");
            ensure!(!self.embed, "embedding subtitles requires a video");
        }
        if let Some(source) = &self.source {
            ensure!(
                source.len() == 2 && source.bytes().all(|byte| byte.is_ascii_lowercase()),
                "source language must be a two-letter lowercase ISO 639-1 code"
            );
        }
        if let Some(target) = &self.target {
            ensure!(
                target.chars().count() <= 64 && !target.chars().any(char::is_control),
                "target language must be at most 64 characters"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Artifact {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Timings {
    #[serde(skip_serializing_if = "Option::is_none")]
    downloading: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extracting: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcribing: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    translating: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitles: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    muxing: Option<u64>,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub artifacts: Vec<Artifact>,
    pub timings_ms: Timings,
}

pub fn video_extension(path: &Path) -> Option<&'static str> {
    const SUPPORTED: &[&str] = &[
        "mp4", "mkv", "webm", "mov", "avi", "m4v", "mpeg", "mpg", "ts", "flv", "ogv",
    ];
    let extension = path.extension()?.to_str()?;
    SUPPORTED
        .iter()
        .copied()
        .find(|item| extension.eq_ignore_ascii_case(item))
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

pub async fn run(
    request: Request,
    provider: Option<&Provider>,
    working: &Path,
    notify: impl Fn(Stage),
) -> Result<Outcome> {
    request.validate()?;
    let started = Instant::now();
    let mut timings = Timings::default();
    let mut artifacts = Vec::new();
    let output = working.join("outputs");
    fs::create_dir(&output).await?;

    let (video, publish_video) = match request.input {
        Input::Youtube(url) => {
            notify(Stage::Downloading);
            let started = Instant::now();
            let download_dir = working.join("download");
            fs::create_dir(&download_dir).await?;
            let video = media::download(&url, &download_dir).await?;
            timings.downloading = Some(elapsed(started));
            (Some(video), true)
        }
        Input::Local { path, publish } => (Some(path), publish),
        Input::CaptionsOnly => (None, false),
    };

    if !request.download_only {
        let source = match request.captions {
            Some(path) => {
                let file = fs::File::open(&path).await.context("open subtitle file")?;
                let mut data = String::new();
                file.take((CAPTIONS_LIMIT + 1) as u64)
                    .read_to_string(&mut data)
                    .await
                    .context("read subtitles as UTF-8")?;
                ensure!(data.len() <= CAPTIONS_LIMIT, "subtitle file exceeds 2 MiB");
                subtitle::parse(&data).context("parse subtitle file")?
            }
            None => {
                let provider = provider.context("speech recognition is not configured")?;
                notify(Stage::Extracting);
                let started = Instant::now();
                let audio = working.join("audio.mp3");
                media::extract_audio(
                    video
                        .as_deref()
                        .context("audio extraction requires a video")?,
                    &audio,
                )
                .await?;
                timings.extracting = Some(elapsed(started));

                notify(Stage::Transcribing);
                let started = Instant::now();
                let cues = provider
                    .transcribe(&audio, request.source.as_deref())
                    .await?;
                timings.transcribing = Some(elapsed(started));
                cues
            }
        };
        let translated = if let Some(target) = request.target {
            notify(Stage::Translating);
            let started = Instant::now();
            let cues = provider
                .context("translation is not configured")?
                .translate(&source, &target)
                .await?;
            timings.translating = Some(elapsed(started));
            Some(cues)
        } else {
            None
        };

        notify(Stage::Subtitles);
        let started = Instant::now();
        write_captions(&output, "source", &source, &mut artifacts).await?;
        if let Some(translated) = translated {
            write_captions(&output, "translated", &translated, &mut artifacts).await?;
        }
        timings.subtitles = Some(elapsed(started));

        if request.embed {
            notify(Stage::Muxing);
            let started = Instant::now();
            let srt = artifacts
                .iter()
                .find(|item| item.name == "translated.srt")
                .map_or("source.srt", |item| item.name.as_str());
            let name = "subtitled.mkv";
            media::embed(
                video.as_deref().context("embedding requires a video")?,
                &output.join(srt),
                &output.join(name),
            )
            .await?;
            artifacts.push(artifact(name.into()));
            timings.muxing = Some(elapsed(started));
        }
    }

    if publish_video {
        let video = video.context("publishing requires a video")?;
        let Some(extension) = video_extension(&video) else {
            bail!("downloader returned an unsupported video format");
        };
        let name = format!("video.{extension}");
        fs::rename(video, output.join(&name))
            .await
            .context("publish original video")?;
        artifacts.push(artifact(name));
    }
    timings.total = elapsed(started);
    Ok(Outcome {
        artifacts,
        timings_ms: timings,
    })
}

fn artifact(name: String) -> Artifact {
    Artifact {
        url: name.clone(),
        name,
    }
}

async fn write_captions(
    output: &Path,
    stem: &str,
    cues: &[subtitle::Cue],
    artifacts: &mut Vec<Artifact>,
) -> Result<()> {
    for (extension, data) in [
        ("srt", subtitle::render_srt(cues)?),
        ("vtt", subtitle::render_vtt(cues)?),
    ] {
        let name = format!("{stem}.{extension}");
        fs::write(output.join(&name), data)
            .await
            .context("write subtitles")?;
        artifacts.push(artifact(name));
    }
    Ok(())
}
