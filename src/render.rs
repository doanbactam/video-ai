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

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
}

impl Segment {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.start_ms < self.end_ms && self.end_ms <= i64::MAX as u64 / 1000,
            "invalid video segment"
        );
        Ok(())
    }

    pub fn overlap(self, cue: &Cue) -> Option<(u64, u64)> {
        let start = cue.start_ms.max(self.start_ms);
        let end = cue.end_ms.min(self.end_ms);
        (start < end).then_some((start, end))
    }

    pub fn rebase(self, cues: &[Cue]) -> Vec<Cue> {
        cues.iter()
            .filter_map(|cue| {
                let (start, end) = self.overlap(cue)?;
                Some(Cue {
                    start_ms: start - self.start_ms,
                    end_ms: end - self.start_ms,
                    text: cue.text.clone(),
                })
            })
            .collect()
    }

    pub fn within_video(mut self, duration_ms: u64) -> Result<Self> {
        ensure!(
            self.start_ms < duration_ms,
            "the selected segment starts at or after the end of the video"
        );
        self.end_ms = self.end_ms.min(duration_ms);
        Ok(self)
    }
}

pub(crate) fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

pub fn validate_cut_bottom(percent: u8) -> Result<()> {
    ensure!(
        (1..=30).contains(&percent),
        "bottom crop must be between 1 and 30 percent"
    );
    Ok(())
}

fn subtitle_gradient() -> Vec<u8> {
    let mut image =
        b"P7\nWIDTH 2\nHEIGHT 256\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".to_vec();
    for row in 0..=255 {
        let alpha = (196.0 * (f64::from(row) / 255.0).powf(1.55)).round() as u8;
        image.extend_from_slice(&[10, 15, 20, alpha, 10, 15, 20, alpha]);
    }
    image
}

pub struct Options<'a> {
    pub layout: Layout,
    pub title: Option<&'a str>,
    pub audio: Option<&'a Path>,
    pub preset: Preset,
    pub crf: u8,
    pub font: Option<&'a str>,
    pub font_size: Option<u32>,
    /// Source cut boundaries. Input cues use time relative to the start of this segment.
    pub segment: Option<Segment>,
    pub cut_bottom_percent: Option<u8>,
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
            segment: None,
            cut_bottom_percent: None,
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
    if let Some(segment) = options.segment {
        segment.validate()?;
    }
    if let Some(percent) = options.cut_bottom_percent {
        validate_cut_bottom(percent)?;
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
        Layout::Horizontal if options.cut_bottom_percent.is_some() => AssStyle {
            font_name: "Noto Sans Display".into(),
            font_size: 65,
            margin_v: 46,
            bold: true,
            ..AssStyle::landscape()
        },
        Layout::Vertical if options.cut_bottom_percent.is_some() => AssStyle {
            font_name: "Noto Sans Display".into(),
            bold: true,
            ..AssStyle::portrait()
        },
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

    let mut filters = Vec::<String>::new();
    if let Some(percent) = options.cut_bottom_percent {
        let keep = 100 - percent;
        // Narrow the picture symmetrically to retain its aspect ratio after cutting the bottom.
        filters.push(format!(
            "crop=w=trunc(iw*{keep}/200)*2:h=trunc(ih*{keep}/200)*2:x=(iw-ow)/2:y=0:keep_aspect=1"
        ));
    }
    if portrait_conversion {
        filters.push("scale=720:1030:force_original_aspect_ratio=decrease:force_divisible_by=2,pad=720:1280:(ow-iw)/2:250:color=black,setsar=1,fps=30".into());
    }
    if options.cut_bottom_percent.is_some() {
        fs::write(work.path().join("gradient.pam"), subtitle_gradient()).await?;
        let base = filters.join(",");
        filters = vec![format!(
            "{base}[base];movie=gradient.pam:format_name=pam_pipe[shade];[shade][base]scale2ref=w=iw:h=max(2\\,trunc(ih*0.12)*2)[gradient][picture];[picture][gradient]overlay=y=main_h-overlay_h:eof_action=repeat"
        )];
    }
    if matches!(options.layout, Layout::Vertical)
        && let Some(title) = options.title.filter(|value| !value.is_empty())
    {
        fs::write(work.path().join("title.txt"), title).await?;
        filters.push("drawtext=textfile=title.txt:expansion=none:font=DejaVu Sans:fontsize=44:fontcolor=yellow:x=max(16\\,(w-tw)/2):y=120".into());
    }
    filters.push("ass=filename=subtitles.ass".into());
    let mut command = Command::new("ffmpeg");
    command
        .current_dir(work.path())
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
    if let Some(segment) = options.segment {
        command.args(["-ss", &seconds(segment.start_ms)]);
    }
    command
        .args([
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
        command.args(["-map", "0:v:0", "-map", "0:a?"]);
    }
    if let Some(segment) = options.segment {
        command.args(["-t", &seconds(segment.end_ms - segment.start_ms)]);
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
    if options.segment.is_some() {
        video_is_portrait(&staged)
            .await
            .context("the selected segment produced no video")?;
    }
    staged
        .persist_noclobber(&output)
        .context("publish rendered MP4")?;
    Ok(())
}

pub async fn video_duration(input: &Path) -> Result<u64> {
    #[derive(Deserialize)]
    struct Probe {
        streams: Vec<Timing>,
        format: Timing,
    }
    #[derive(Deserialize)]
    struct Timing {
        start_time: Option<String>,
        duration: Option<String>,
        #[serde(default)]
        tags: Tags,
    }
    #[derive(Default, Deserialize)]
    struct Tags {
        #[serde(rename = "DURATION", alias = "duration")]
        duration: Option<String>,
    }
    fn seconds(value: Option<&str>) -> Option<f64> {
        value?.parse::<f64>().ok().filter(|value| value.is_finite())
    }
    let probe: Probe = serde_json::from_slice(
        &probe_video(
            input,
            "stream=start_time,duration:stream_tags=DURATION:format=start_time,duration",
        )
        .await?,
    )?;
    let stream = probe.streams.first().context("input has no video stream")?;
    let origin = seconds(probe.format.start_time.as_deref()).unwrap_or_default();
    let stream_end = seconds(stream.duration.as_deref())
        .filter(|duration| *duration > 0.0)
        .map(|duration| {
            duration + seconds(stream.start_time.as_deref()).unwrap_or(origin) - origin
        });
    let tagged_end = stream.tags.duration.as_deref().and_then(|time| {
        let (hours, rest) = time.split_once(':')?;
        let (minutes, rest) = rest.split_once(':')?;
        Some(
            seconds(Some(hours))? * 3600.0 + seconds(Some(minutes))? * 60.0 + seconds(Some(rest))?
                - origin,
        )
    });
    stream_end
        .or(tagged_end)
        .or_else(|| seconds(probe.format.duration.as_deref()))
        .map(|duration| (duration * 1000.0).round() as u64)
        .filter(|&duration| duration > 0)
        .context("cannot determine video duration")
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
        sample_aspect_ratio: Option<String>,
        #[serde(default)]
        side_data_list: Vec<DisplayMatrix>,
    }
    #[derive(Deserialize)]
    struct DisplayMatrix {
        rotation: Option<i32>,
    }
    let probe: Probe = serde_json::from_slice(
        &probe_video(
            input,
            "stream=width,height,sample_aspect_ratio:stream_side_data=rotation",
        )
        .await?,
    )?;
    let stream = probe.streams.first().context("input has no video stream")?;
    let (numerator, denominator) = stream
        .sample_aspect_ratio
        .as_deref()
        .and_then(|ratio| ratio.split_once(':'))
        .and_then(|(num, den)| Some((num.parse::<u64>().ok()?, den.parse::<u64>().ok()?)))
        .filter(|&(num, den)| {
            num > 0 && den > 0 && num <= u32::MAX.into() && den <= u32::MAX.into()
        })
        .unwrap_or((1, 1));
    let width = u64::from(stream.width) * numerator;
    let height = u64::from(stream.height) * denominator;
    let rotation = stream
        .side_data_list
        .iter()
        .find_map(|data| data.rotation)
        .unwrap_or(0);
    Ok(if rotation.rem_euclid(180) == 90 {
        width > height
    } else {
        height > width
    })
}

async fn probe_video(input: &Path, entries: &str) -> Result<Vec<u8>> {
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
            entries,
            "-of",
            "json",
        ])
        .arg(absolute(input)?);
    check(command, "read video stream with ffprobe").await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_clips_overlapping_cues_and_drops_outside_cues() {
        let segment = Segment {
            start_ms: 1_000,
            end_ms: 3_000,
        };
        let cue = |start_ms, end_ms, text: &str| Cue {
            start_ms,
            end_ms,
            text: text.into(),
        };
        let result = segment.rebase(&[
            cue(100, 1_000, "before"),
            cue(500, 1_500, "left"),
            cue(2_000, 5_000, "right"),
            cue(3_000, 4_000, "after"),
        ]);
        assert_eq!(
            result,
            vec![cue(0, 500, "left"), cue(1_000, 2_000, "right")]
        );
    }
}
