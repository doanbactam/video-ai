use std::{
    path::{Path, absolute},
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tempfile::Builder;
use tokio::{fs, process::Command};

use crate::subtitle::{self, AssStyle, Cue};

const DEMUXERS: &str = "mov,matroska,webm,avi,mpegts,mpeg,flv,ogg";
const SUBTITLE_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum Preset {
    UltraFast,
    VeryFast,
    #[default]
    Fast,
    Medium,
    Slow,
}

impl Preset {
    fn ffmpeg(self) -> &'static str {
        match self {
            Self::UltraFast => "ultrafast",
            Self::VeryFast => "veryfast",
            Self::Fast => "fast",
            Self::Medium => "medium",
            Self::Slow => "slow",
        }
    }
}

pub struct Options<'a> {
    pub layout: Layout,
    pub title: Option<&'a str>,
    pub audio: Option<&'a Path>,
    pub preset: Preset,
    pub crf: u8,
    pub font: Option<&'a str>,
    pub font_size: Option<u32>,
}

impl<'a> Options<'a> {
    pub fn new(layout: Layout) -> Self {
        Self {
            layout,
            title: None,
            audio: None,
            preset: Preset::VeryFast,
            crf: 22,
            font: None,
            font_size: None,
        }
    }
}

pub enum Captions<'a> {
    Cues(&'a [Cue]),
    Ass(&'a Path),
}

pub async fn render(
    input: &Path,
    captions: Captions<'_>,
    output: &Path,
    work: &Path,
    options: Options<'_>,
) -> Result<()> {
    ensure!(options.crf <= 51, "CRF must be in the range 0–51");
    ensure!(
        output
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("mp4")),
        "render output must have an MP4 extension"
    );
    if let Some(title) = options.title {
        ensure!(
            title.chars().count() <= 150 && !title.chars().any(char::is_control),
            "title must contain at most 150 printable characters"
        );
    }
    let output = absolute(output)?;
    let input = absolute(input)?;
    let work = Builder::new().prefix("render-").tempdir_in(work)?;
    let staged = Builder::new()
        .prefix(".render-")
        .tempfile_in(output.parent().context("invalid render output path")?)?
        .into_temp_path();

    let portrait_conversion =
        matches!(options.layout, Layout::Vertical) && !video_is_portrait(&input).await?;
    let mut style = match options.layout {
        Layout::Horizontal if options.font.is_none() && options.font_size.is_none() => {
            AssStyle::upstream_horizontal()
        }
        Layout::Horizontal => AssStyle::landscape(),
        Layout::Vertical if options.font.is_none() && options.font_size.is_none() => AssStyle {
            font_size: 12,
            outline_px: 2.2,
            shadow_px: 1.2,
            margin_v: 101,
            ..AssStyle::upstream_horizontal()
        },
        Layout::Vertical => AssStyle::portrait(),
    };
    if let Some(font) = options.font {
        style.font_name = font.to_owned();
    }
    if let Some(size) = options.font_size {
        style.font_size = size;
    }
    let ass = match captions {
        Captions::Cues(cues) => subtitle::render_ass(cues, &style)?,
        Captions::Ass(path) => {
            ensure!(
                fs::metadata(path).await?.len() <= SUBTITLE_LIMIT,
                "ASS file exceeds 8 MiB"
            );
            fs::read_to_string(path)
                .await
                .context("read ASS subtitles")?
        }
    };
    fs::write(work.path().join("subtitles.ass"), ass).await?;

    let mut filters = Vec::new();
    if portrait_conversion {
        filters.push("scale=720:1030:force_original_aspect_ratio=decrease:force_divisible_by=2,pad=720:1280:(ow-iw)/2:250:color=black,setsar=1,fps=30");
    }
    if matches!(options.layout, Layout::Vertical)
        && let Some(title) = options.title.filter(|value| !value.is_empty())
    {
        fs::write(work.path().join("title.txt"), title).await?;
        filters.push("drawtext=textfile=title.txt:expansion=none:font=DejaVu Sans:fontsize=44:fontcolor=yellow:x=max(16\\,(w-tw)/2):y=120");
    }
    filters.push("ass=filename=subtitles.ass");
    let mut command = Command::new("ffmpeg");
    command
        .current_dir(work.path())
        .args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            DEMUXERS,
            "-i",
        ])
        .arg(input);
    if let Some(audio) = options.audio {
        command
            .args([
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                "mp3,wav,aac,mov,ogg,flac",
                "-i",
            ])
            .arg(absolute(audio)?)
            .args(["-map", "0:v:0", "-map", "1:a:0", "-af", "apad", "-shortest"]);
    } else {
        command.args(["-map", "0:v:0", "-map", "0:a:0?"]);
    }
    command
        .arg("-vf")
        .arg(filters.join(","))
        .args([
            "-c:v",
            "libx264",
            "-preset",
            options.preset.ffmpeg(),
            "-crf",
        ])
        .arg(options.crf.to_string())
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ])
        .arg(&staged);
    check(command, "render video with FFmpeg").await?;
    staged
        .persist_noclobber(&output)
        .context("publish rendered MP4")?;
    Ok(())
}

async fn video_is_portrait(input: &Path) -> Result<bool> {
    #[derive(Deserialize)]
    struct Probe {
        streams: Vec<Dimensions>,
    }
    #[derive(Deserialize)]
    struct Dimensions {
        width: u32,
        height: u32,
    }

    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            DEMUXERS,
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "json",
        ])
        .arg(input);
    let probe: Probe =
        serde_json::from_slice(&check(command, "read video dimensions with ffprobe").await?)?;
    let stream = probe.streams.first().context("input has no video stream")?;
    Ok(stream.height > stream.width)
}

async fn check(mut command: Command, operation: &str) -> Result<Vec<u8>> {
    let result = command
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| operation.to_owned())?;
    ensure!(
        result.status.success(),
        "{operation}: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}
