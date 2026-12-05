use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf, absolute};
use std::process::Output;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tempfile::{Builder, TempPath};
use tokio::process::Command;
use url::Url;

use crate::render::{Segment, seconds};

#[path = "downloader.rs"]
mod downloader;
pub use downloader::{
    DownloadIssue, DownloadProbe, download, download_from_probe, download_selected,
    download_with_captions, normalize_video_url, preferred_captions, probe,
};

const VIDEO_DEMUXERS: &str = "mov,matroska,webm,avi,mpegts,mpeg,flv,ogg";
const AUDIO_INPUT_DEMUXERS: &str =
    "mov,matroska,webm,avi,mpegts,mpeg,flv,ogg,asf,mp3,wav,aac,flac,aiff";

pub fn audio_extension(path: &Path) -> Option<&'static str> {
    const EXTENSIONS: &[&str] = &[
        "wav", "mp3", "m4a", "aac", "flac", "opus", "ogg", "oga", "aif", "aiff", "wma", "weba",
    ];
    let extension = path.extension()?.to_str()?;
    EXTENSIONS
        .iter()
        .copied()
        .find(|candidate| extension.eq_ignore_ascii_case(candidate))
}

pub fn normalize_youtube_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw.trim()).context("Enter a valid YouTube video URL")?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none(),
        "Enter an HTTP or HTTPS YouTube video URL"
    );

    let path = url.path().trim_end_matches('/');
    let video_id = match url.host_str() {
        Some("youtu.be") => path.strip_prefix('/').map(Cow::Borrowed),
        Some("youtube.com" | "www.youtube.com" | "m.youtube.com") if path == "/watch" => url
            .query_pairs()
            .find(|(key, _)| key == "v")
            .map(|(_, value)| value),
        Some("youtube.com" | "www.youtube.com" | "m.youtube.com") => path
            .strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/live/"))
            .or_else(|| path.strip_prefix("/embed/"))
            .map(Cow::Borrowed),
        _ => None,
    }
    .context("Enter a YouTube link for a single video")?;

    ensure!(
        video_id.len() == 11
            && video_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "The YouTube video ID is invalid"
    );
    Ok(format!("https://www.youtube.com/watch?v={video_id}"))
}

pub async fn extract_audio(input: &Path, output: &Path) -> Result<()> {
    let output = absolute(output).context("Resolve the audio output path")?;
    let wav_output = audio_extension(&output) == Some("wav");
    let mut staged = stage_output(&output)?;
    if wav_output && audio_extension(input) == Some("wav") {
        let input = input.to_owned();
        let (file, copied) = tokio::task::spawn_blocking(move || {
            let copied = copy_normalized_wav(&input, &staged)?;
            Ok::<_, anyhow::Error>((staged, copied))
        })
        .await
        .context("Check for already normalized WAV audio")??;
        staged = file;
        if copied {
            return publish(staged, &output);
        }
    }
    let mut command = ffmpeg();
    local_input(&mut command, input, AUDIO_INPUT_DEMUXERS)?;
    command.args([
        "-map",
        "0:a:0",
        "-af",
        // Keep transcript timestamps aligned when the audio starts after the video.
        "aresample=async=1:first_pts=0",
        "-ac",
        "1",
        "-ar",
        "16000",
    ]);
    if wav_output {
        command.args(["-c:a", "pcm_s16le", "-f", "wav"]);
    } else {
        command.args(["-c:a", "libmp3lame", "-b:a", "48k", "-f", "mp3"]);
    }
    command.arg(&staged);
    run(command, "ffmpeg", "Extract speech audio").await?;
    publish(staged, &output)
}

fn copy_normalized_wav(input: &Path, staged: &Path) -> Result<bool> {
    let mut source = File::open(input).context("Open the source WAV file")?;
    let length = source.metadata()?.len();
    if !is_normalized_wav(&mut source, length)? {
        return Ok(false);
    }
    source.rewind()?;
    let mut destination = OpenOptions::new().write(true).truncate(true).open(staged)?;
    let copied =
        std::io::copy(&mut source, &mut destination).context("Copy normalized WAV audio")?;
    ensure!(
        copied == length,
        "The source WAV file changed while it was being copied"
    );
    Ok(true)
}

fn is_normalized_wav(source: &mut File, length: u64) -> std::io::Result<bool> {
    if !(46..=u64::from(u32::MAX) + 8).contains(&length) {
        return Ok(false);
    }
    let mut riff = [0; 12];
    source.read_exact(&mut riff)?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" || riff_length(&riff[4..8]) + 8 != length {
        return Ok(false);
    }

    let mut position = 12;
    let mut found_format = false;
    for _ in 0..32 {
        if position + 8 > length || position > 64 * 1024 {
            break;
        }
        let mut chunk = [0; 8];
        source.seek(SeekFrom::Start(position))?;
        source.read_exact(&mut chunk)?;
        let size = riff_length(&chunk[4..]);
        position += 8 + size + size % 2;
        if position > length {
            return Ok(false);
        }
        match &chunk[..4] {
            b"fmt " if !found_format && size == 16 => {
                let mut format = [0; 16];
                source.read_exact(&mut format)?;
                // PCM, mono, 16 kHz, 32 kB/s, 2 bytes per sample, 16 bits per sample.
                if format != *b"\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00" {
                    return Ok(false);
                }
                found_format = true;
            }
            b"data" => {
                return Ok(found_format
                    && size > 0
                    && size.is_multiple_of(2)
                    && position == length);
            }
            b"LIST" | b"JUNK" => {}
            _ => return Ok(false),
        }
    }
    Ok(false)
}

fn riff_length(bytes: &[u8]) -> u64 {
    u64::from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub async fn split_audio(input: &Path, dir: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let input = absolute(input).context("Resolve the audio input path")?;
    let mut command = ffmpeg();
    command
        .current_dir(dir)
        .args(["-protocol_whitelist", "file", "-f", "mp3", "-i"])
        .arg(input)
        .args([
            "-map",
            "0:a:0",
            "-c:a",
            "copy",
            "-f",
            "segment",
            "-segment_format",
            "mp3",
            "-segment_time",
            "600",
            "-reset_timestamps",
            "1",
            "-segment_list_type",
            "csv",
            "-segment_list",
            "segments.csv",
            "chunk-%05d.mp3",
        ]);
    run(command, "ffmpeg", "Split the MP3 audio").await?;

    let index = tokio::fs::read_to_string(dir.join("segments.csv"))
        .await
        .context("Read the audio segment list")?;
    let mut segments = Vec::new();
    for (i, line) in index.lines().enumerate() {
        let (name, timestamps) = line.split_once(',').context("Invalid audio segment list")?;
        ensure!(
            name == format!("chunk-{i:05}.mp3"),
            "Unexpected audio segment name"
        );
        let (start, _) = timestamps
            .split_once(',')
            .context("Missing audio segment offset")?;
        let start: f64 = start.parse().context("Invalid audio segment offset")?;
        ensure!(
            start.is_finite() && start >= 0.0,
            "Invalid audio segment offset"
        );
        let path = dir.join(name);
        ensure!(path.is_file(), "A listed audio segment is missing");
        segments.push((path, (start * 1000.0).round() as u64));
    }
    ensure!(
        !segments.is_empty(),
        "FFmpeg did not produce any audio segments"
    );
    Ok(segments)
}

pub async fn separate_background(
    input: &Path,
    work: &Path,
    segment: Option<Segment>,
) -> Result<Option<PathBuf>> {
    if audio_stream(input, AUDIO_INPUT_DEMUXERS).await?.is_none() {
        return Ok(None);
    }
    let work = absolute(work)?.join("separation");
    tokio::fs::create_dir(&work).await?;
    let source = work.join("source.wav");
    let mut extract = ffmpeg();
    if let Some(segment) = segment {
        extract.args(["-ss", &seconds(segment.start_ms)]);
    }
    local_input(&mut extract, input, AUDIO_INPUT_DEMUXERS)?;
    if let Some(segment) = segment {
        extract.args(["-t", &seconds(segment.end_ms - segment.start_ms)]);
    }
    extract
        .args([
            "-map",
            "0:a:0",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ac",
            "2",
            "-ar",
            "44100",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&source);
    run(extract, "ffmpeg", "Prepare audio for vocal separation").await?;
    let Some(source_duration) = wave_duration(&source).await? else {
        // The video can continue after the original audio stream ends.
        return Ok(None);
    };

    let background = if let Some(worker) = std::env::var_os("OPENCREATOR_BACKGROUND_SEPARATOR") {
        let path = work.join("background.wav");
        let mut command = Command::new(worker);
        command.arg(&source).arg(&path);
        run(
            command,
            "background separator",
            "Separate original dialogue from background",
        )
        .await?;
        path
    } else {
        let out = work.join("stems");
        let mut command = Command::new("demucs");
        command
            .args([
                "-n",
                "htdemucs",
                "--two-stems",
                "vocals",
                "--shifts",
                "0",
                "--float32",
                "-o",
            ])
            .arg(&out)
            .arg(&source);
        run(
            command,
            "demucs",
            "Separate original dialogue from background",
        )
        .await?;
        out.join("htdemucs/source/no_vocals.wav")
    };
    let metadata = tokio::fs::metadata(&background)
        .await
        .context("separator produced no background stem")?;
    ensure!(
        metadata.is_file() && metadata.len() > 44,
        "empty background stem"
    );
    let duration = wave_duration(&background)
        .await?
        .context("background separator produced no playable WAV audio")?;
    ensure!(
        (duration - source_duration).abs() <= 0.001,
        "background separator returned {duration:.3}s of audio for a {source_duration:.3}s source"
    );
    Ok(Some(background))
}

#[derive(Deserialize)]
struct AudioStream {
    duration: Option<String>,
}

async fn audio_stream(input: &Path, demuxers: &str) -> Result<Option<AudioStream>> {
    #[derive(Deserialize)]
    struct Probe {
        streams: Vec<AudioStream>,
    }
    let mut command = Command::new("ffprobe");
    command.args([
        "-v",
        "error",
        "-select_streams",
        "a:0",
        "-show_entries",
        "stream=duration",
        "-of",
        "json",
    ]);
    local_input(&mut command, input, demuxers)?;
    let output = run(command, "ffprobe", "Read the audio stream").await?;
    let probe: Probe = serde_json::from_slice(&output.stdout)?;
    Ok(probe.streams.into_iter().next())
}

async fn wave_duration(path: &Path) -> Result<Option<f64>> {
    Ok(audio_stream(path, "wav")
        .await?
        .and_then(|stream| stream.duration?.parse::<f64>().ok())
        .filter(|duration| duration.is_finite() && *duration > 0.0))
}

pub async fn mix_dubbed_audio(background: &Path, voice: &Path, output: &Path) -> Result<()> {
    let output = absolute(output)?;
    let staged = stage_output(&output)?;
    let mut command = ffmpeg();
    local_input(&mut command, background, "wav")?;
    local_input(&mut command, voice, "mp3")?;
    command.args([
        "-filter_complex",
        "[0:a]aformat=sample_rates=44100:channel_layouts=stereo,volume=0.8[background];[1:a]aformat=sample_rates=44100:channel_layouts=stereo[voice];[background][voice]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.95:level=false:latency=true[mix]",
        "-map", "[mix]", "-c:a", "aac", "-b:a", "192k", "-f", "ipod",
    ]).arg(&staged);
    run(command, "ffmpeg", "Mix background and dubbed speech").await?;
    publish(staged, &output)
}

pub async fn embed(input: &Path, srt: &Path, output: &Path, audio: Option<&Path>) -> Result<()> {
    let output = absolute(output).context("Resolve the subtitled video output path")?;
    let is_mp4 = match output.extension().and_then(|extension| extension.to_str()) {
        Some("mp4") => true,
        Some("mkv") => false,
        _ => bail!("Subtitled video output must have an .mp4 or .mkv extension"),
    };
    let staged = stage_output(&output)?;
    let mut command = subtitle_command(input, srt, audio)?;
    command.args(["-c:v", "copy", "-c:a", "copy"]);
    subtitle_output(&mut command, &staged, is_mp4);

    if let Err(copy_error) = run(command, "ffmpeg", "Remux the video with subtitles").await {
        if !is_mp4 {
            return Err(copy_error);
        }
        // Some uploaded codecs, such as Theora, cannot be written to MP4 unchanged.
        let mut command = subtitle_command(input, srt, audio)?;
        command.args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "21",
            "-pix_fmt",
            "yuv420p",
            "-vf",
            "pad=ceil(iw/2)*2:ceil(ih/2)*2",
            "-c:a",
            "aac",
        ]);
        subtitle_output(&mut command, &staged, is_mp4);
        run(command, "ffmpeg", "Encode the video with subtitles")
            .await
            .with_context(|| format!("The stream-copy attempt also failed: {copy_error:#}"))?;
    }

    publish(staged, &output)
}

fn subtitle_command(input: &Path, srt: &Path, audio: Option<&Path>) -> Result<Command> {
    let srt = absolute(srt).context("Resolve the subtitle path")?;
    let mut command = ffmpeg();
    local_input(&mut command, input, VIDEO_DEMUXERS)?;
    command
        .args(["-protocol_whitelist", "file", "-f", "srt", "-i"])
        .arg(srt);
    if let Some(audio) = audio {
        local_input(&mut command, audio, "mov,mp3")?;
    }
    command.args([
        "-map",
        "0:v:0",
        "-map",
        if audio.is_some() { "2:a:0" } else { "0:a?" },
        "-map",
        "1:s:0",
        "-disposition:s:0",
        "default",
    ]);
    Ok(command)
}

fn subtitle_output(command: &mut Command, output: &Path, is_mp4: bool) {
    if is_mp4 {
        command.args(["-c:s", "mov_text", "-movflags", "+faststart", "-f", "mp4"]);
    } else {
        command.args(["-c:s", "srt", "-f", "matroska"]);
    }
    command.arg(output);
}

fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    command.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    command
}

fn local_input(command: &mut Command, input: &Path, demuxers: &str) -> Result<()> {
    command
        .args([
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            demuxers,
            "-i",
        ])
        .arg(absolute(input).context("Resolve the media input path")?);
    Ok(())
}

fn stage_output(output: &Path) -> Result<TempPath> {
    let parent = output.parent().context("The output must be a file path")?;
    Ok(Builder::new()
        .prefix(".media-")
        .tempfile_in(parent)
        .context("Create a temporary media file")?
        .into_temp_path())
}

fn publish(staged: TempPath, output: &Path) -> Result<()> {
    staged
        .persist_noclobber(output)
        .context("Write the finished media file")?;
    Ok(())
}

async fn run(mut command: Command, program: &str, action: &str) -> Result<Output> {
    let output = command
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("{action}. Check that {program} is installed and on PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let details: String = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("No diagnostic from subprocess")
            .chars()
            .take(500)
            .collect();
        bail!("{action} failed ({program}, {}): {details}", output.status);
    }
    Ok(output)
}
