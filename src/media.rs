use std::borrow::Cow;
use std::path::{Path, PathBuf, absolute};
use std::process::Output;

use anyhow::{Context, Result, bail, ensure};
use tempfile::{Builder, TempPath};
use tokio::process::Command;
use url::Url;

const YOUTUBE_FORMAT: &str = "bv[height<=1080][vcodec^=avc1]+ba[ext=m4a]/b[height<=1080][vcodec^=avc1][acodec^=mp4a]/bv[height<=1080]+ba/b[height<=1080]";
const VIDEO_DEMUXERS: &str = "mov,matroska,webm,avi,mpegts,mpeg,flv,ogg";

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

pub async fn download(url: &str, dir: &Path) -> Result<PathBuf> {
    let url = normalize_youtube_url(url)?;
    let dir = tokio::fs::canonicalize(dir)
        .await
        .context("Resolve the download directory")?;
    let mut command = Command::new("yt-dlp");
    command
        .args([
            "--ignore-config",
            "--no-playlist",
            "--no-progress",
            "--no-simulate",
            "--no-overwrites",
            "--js-runtimes",
            "node",
            "--socket-timeout",
            "30",
            "--concurrent-fragments",
            "4",
            "--format",
            YOUTUBE_FORMAT,
            "--merge-output-format",
            "mp4/mkv",
            "--print",
            "after_move:filepath",
            "--output",
            "source.%(ext)s",
            "--paths",
        ])
        .arg(&dir)
        .arg("--")
        .arg(url);

    let output = run(command, "yt-dlp", "Download the YouTube video").await?;
    let stdout = std::str::from_utf8(&output.stdout).context("Read the download result")?;
    let path = stdout
        .lines()
        .last()
        .filter(|line| !line.is_empty())
        .context("yt-dlp did not report a downloaded video")?;
    let path = tokio::fs::canonicalize(dir.join(path))
        .await
        .context("Locate the downloaded video")?;
    ensure!(
        path.parent() == Some(dir.as_path()) && path.is_file(),
        "yt-dlp reported a file outside the download directory"
    );
    Ok(path)
}

pub async fn extract_audio(input: &Path, output: &Path) -> Result<()> {
    let output = absolute(output).context("Resolve the audio output path")?;
    let staged = stage_output(&output)?;
    let mut command = ffmpeg();
    video_input(&mut command, input)?;
    command
        .args([
            "-map",
            "0:a:0",
            "-af",
            // Keep transcript timestamps aligned when the audio starts after the video.
            "aresample=async=1:first_pts=0",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "48k",
            "-f",
            "mp3",
        ])
        .arg(&staged);
    run(command, "ffmpeg", "Extract MP3 audio").await?;
    publish(staged, &output)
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

pub async fn embed(input: &Path, srt: &Path, output: &Path) -> Result<()> {
    let output = absolute(output).context("Resolve the subtitled video output path")?;
    let is_mp4 = match output.extension().and_then(|extension| extension.to_str()) {
        Some("mp4") => true,
        Some("mkv") => false,
        _ => bail!("Subtitled video output must have an .mp4 or .mkv extension"),
    };
    let staged = stage_output(&output)?;
    let mut command = subtitle_command(input, srt)?;
    command.args(["-c:v", "copy", "-c:a", "copy"]);
    subtitle_output(&mut command, &staged, is_mp4);

    if let Err(copy_error) = run(command, "ffmpeg", "Remux the video with subtitles").await {
        if !is_mp4 {
            return Err(copy_error);
        }
        // Some uploaded codecs, such as Theora, cannot be written to MP4 unchanged.
        let mut command = subtitle_command(input, srt)?;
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

fn subtitle_command(input: &Path, srt: &Path) -> Result<Command> {
    let srt = absolute(srt).context("Resolve the subtitle path")?;
    let mut command = ffmpeg();
    video_input(&mut command, input)?;
    command
        .args(["-protocol_whitelist", "file", "-f", "srt", "-i"])
        .arg(srt)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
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

fn video_input(command: &mut Command, input: &Path) -> Result<()> {
    command
        .args([
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            VIDEO_DEMUXERS,
            "-i",
        ])
        .arg(absolute(input).context("Resolve the video input path")?);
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
