use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::Client;
use serde::Serialize;
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
    process::Command,
};

use crate::{
    provider::{Endpoint, env_string, http_client, send},
    render::Segment,
    subtitle::Cue,
};

const SAMPLE_RATE: u32 = 24_000;
const BYTES_PER_MS: u64 = (SAMPLE_RATE as u64 / 1000) * 2;
const MAX_AUDIO_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

struct Speech {
    client: Client,
    endpoint: Endpoint,
    voice: String,
    speed: f32,
    instructions: Option<String>,
}

#[derive(Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    response_format: &'a str,
    speed: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
}

impl Speech {
    fn from_env(
        voice: Option<&str>,
        speed: Option<f32>,
        instructions: Option<&str>,
    ) -> Result<Self> {
        let voice = match voice.map(str::trim).filter(|voice| !voice.is_empty()) {
            Some(voice) => voice.to_owned(),
            None => env_string("TTS_VOICE")?.unwrap_or_else(|| "marin".to_owned()),
        };
        ensure!(
            voice.len() <= 256 && !voice.chars().any(char::is_control),
            "invalid speech voice ID"
        );
        let speed = match speed {
            Some(speed) => speed,
            None => env_string("TTS_SPEED")?
                .map(|value| value.parse::<f32>())
                .transpose()
                .context("TTS_SPEED must be numeric")?
                .unwrap_or(1.0),
        };
        ensure!(
            (0.25..=4.0).contains(&speed),
            "speech speed must be between 0.25 and 4.0"
        );
        let instructions = instructions
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let instructions = match instructions {
            Some(text) => Some(text),
            None => env_string("TTS_INSTRUCTIONS")?,
        };
        ensure!(
            instructions
                .as_ref()
                .is_none_or(|text| text.chars().count() <= 500),
            "speech instructions must be at most 500 characters"
        );
        Ok(Self {
            client: http_client()?,
            endpoint: Endpoint::from_env("TTS", ["audio", "speech"], "gpt-4o-mini-tts", 120, 4)?,
            voice,
            speed,
            instructions,
        })
    }

    async fn synthesize(&self, text: &str, format: &str, output: &Path) -> Result<()> {
        ensure!(!text.is_empty(), "speech text is empty");
        ensure!(
            text.chars().count() <= 4096,
            "speech text must be at most 4096 characters"
        );
        self.endpoint.ensure_auth("TTS_API_KEY")?;
        let request = self.endpoint.request(&self.client).json(&SpeechRequest {
            model: &self.endpoint.model,
            input: text,
            voice: &self.voice,
            response_format: format,
            speed: self.speed,
            instructions: self.instructions.as_deref(),
        });
        let response = send(request, "speech synthesis provider").await?;
        if let Some(length) = response.content_length() {
            ensure!(
                length <= MAX_AUDIO_RESPONSE_BYTES as u64,
                "speech synthesis response is too large"
            );
        }

        let mut file = File::create_new(output)
            .await
            .context("create speech audio")?;
        let mut chunks = response.bytes_stream();
        let mut length = 0;
        let mut header = Vec::with_capacity(12);
        while let Some(chunk) = chunks
            .try_next()
            .await
            .map_err(|_| anyhow::anyhow!("speech synthesis response was interrupted"))?
        {
            length += chunk.len();
            ensure!(
                length <= MAX_AUDIO_RESPONSE_BYTES,
                "speech synthesis response is too large"
            );
            if header.len() < 12 {
                let count = (12 - header.len()).min(chunk.len());
                header.extend_from_slice(&chunk[..count]);
            }
            file.write_all(&chunk).await.context("write speech audio")?;
        }
        ensure!(
            has_audio_header(&header, format),
            "speech synthesis provider returned invalid {format} audio"
        );
        file.flush().await.context("flush speech audio")?;
        Ok(())
    }
}

pub async fn speak(
    text: &str,
    voice: Option<&str>,
    speed: Option<f32>,
    instructions: Option<&str>,
    output: &Path,
) -> Result<()> {
    let format = match output.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("mp3") => "mp3",
        Some(ext) if ext.eq_ignore_ascii_case("wav") => "wav",
        _ => bail!("speech output must end with .mp3 or .wav"),
    };
    let speech = Speech::from_env(voice, speed, instructions)?;
    let staging = output_directory(output)?;
    let staged_path = staging.path().join("speech").with_extension(format);
    speech.synthesize(text.trim(), format, &staged_path).await?;
    publish_audio(staged_path, output)
}

pub async fn dub(
    cues: &[Cue],
    voice: Option<&str>,
    output: &Path,
    working: &Path,
    segment: Option<Segment>,
) -> Result<()> {
    ensure!(
        output
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3")),
        "timed dubbing output must end with .mp3"
    );
    ensure!(!cues.is_empty(), "dubbing requires subtitle cues");
    let mut end_ms = 0;
    for (index, cue) in cues.iter().enumerate() {
        ensure!(
            cue.start_ms < cue.end_ms,
            "cue {} has an invalid time range",
            index + 1
        );
        end_ms = end_ms.max(cue.end_ms);
    }
    let end_ms = segment.map_or(end_ms, |segment| end_ms.max(segment.end_ms));
    end_ms
        .checked_mul(BYTES_PER_MS)
        .context("dubbing timeline is too long")?;
    let range = segment.unwrap_or(Segment {
        start_ms: 0,
        end_ms,
    });
    range.validate()?;
    let track_bytes = (range.end_ms - range.start_ms) * BYTES_PER_MS;

    let staging = output_directory(output)?;
    let speech = Speech::from_env(voice, None, None)?;
    let scratch = tempfile::Builder::new()
        .prefix(".dubbing-")
        .tempdir_in(working)
        .context("create dubbing workspace")?;
    let clip_dir = scratch.path();
    let track = clip_dir.join("timeline.pcm");
    let mut timeline = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&track)
        .await
        .context("create dubbing timeline")?;

    let concurrency = speech.endpoint.concurrency;
    let speech = &speech;
    let mut clips =
        stream::iter(0..cues.len())
            .map(|index| async move {
                let cue = &cues[index];
                let text = cue.text.trim();
                let Some((start, end)) = range.overlap(cue) else {
                    return Ok::<_, anyhow::Error>(None);
                };
                if !has_spoken_text(text) {
                    return Ok::<_, anyhow::Error>(None);
                }
                let clip = render_cue(speech, index, cue, text, clip_dir)
                    .await
                    .with_context(|| format!("dubbing cue {} failed", index + 1))?;
                let first = ((start - cue.start_ms) * BYTES_PER_MS).min(clip.len() as u64) as usize;
                let last = ((end - cue.start_ms) * BYTES_PER_MS).min(clip.len() as u64) as usize;
                Ok((first < last)
                    .then(|| ((start - range.start_ms) * BYTES_PER_MS, clip, first..last)))
            })
            .buffered(concurrency);

    let mut written_until = 0;
    while let Some(clip) = clips.try_next().await? {
        if let Some((start, mut pcm, region)) = clip {
            let samples = &mut pcm[region];
            mix_clip(&mut timeline, start, written_until, samples).await?;
            written_until = written_until.max(start + samples.len() as u64);
        }
    }

    timeline
        .set_len(track_bytes)
        .await
        .context("set dubbing timeline duration")?;
    timeline.flush().await.context("flush dubbing timeline")?;
    drop(timeline);

    let staged_path = staging.path().join("dubbed.mp3");
    let mut command = ffmpeg();
    command
        .args(["-f", "s16le", "-ar", "24000", "-ac", "1", "-i"])
        .arg(&track)
        .args(["-c:a", "libmp3lame", "-b:a", "96k"])
        .arg(&staged_path);
    run_ffmpeg(command, "encode the dubbing timeline").await?;
    publish_audio(staged_path, output)
}

async fn render_cue(
    speech: &Speech,
    index: usize,
    cue: &Cue,
    text: &str,
    dir: &Path,
) -> Result<Vec<u8>> {
    let wav = dir.join(format!("{index}.wav"));
    let raw = dir.join(format!("{index}.pcm"));
    speech.synthesize(text, "wav", &wav).await?;
    let wave = fs::read(&wav).await.context("read generated speech")?;
    let limit = (cue.end_ms - cue.start_ms) * BYTES_PER_MS;
    let mut pcm = if let Some(pcm) = native_wave_samples(&wave) {
        pcm.to_vec()
    } else {
        decode_wave(&wav, &raw, None).await?
    };
    drop(wave);

    if pcm.len() as u64 > limit {
        let speed = (pcm.len() as f64 / limit as f64) * 1.005;
        pcm = decode_wave(&wav, &raw, Some(&tempo_filters(speed))).await?;
        pcm.truncate(limit.try_into().unwrap_or(usize::MAX));
    }
    ensure!(
        !pcm.is_empty() && pcm.len().is_multiple_of(2),
        "speech waveform does not fit this cue"
    );
    fs::remove_file(&wav)
        .await
        .context("remove temporary speech WAV")?;
    if fs::try_exists(&raw).await? {
        fs::remove_file(&raw)
            .await
            .context("remove temporary speech PCM")?;
    }
    Ok(pcm)
}

async fn mix_clip(file: &mut File, start: u64, written_until: u64, pcm: &mut [u8]) -> Result<()> {
    file.seek(SeekFrom::Start(start))
        .await
        .context("seek to cue on the dubbing timeline")?;
    let overlap = written_until.saturating_sub(start).min(pcm.len() as u64) as usize;
    if overlap > 0 {
        let mut previous = vec![0; overlap];
        file.read_exact(&mut previous)
            .await
            .context("read overlapping dubbing samples")?;
        for (sample, prior) in pcm
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(previous.as_chunks::<2>().0)
        {
            let mixed = i16::from_le_bytes([sample[0], sample[1]])
                .saturating_add(i16::from_le_bytes([prior[0], prior[1]]));
            sample.copy_from_slice(&mixed.to_le_bytes());
        }
        file.seek(SeekFrom::Start(start))
            .await
            .context("seek to overlapping cue")?;
    }
    file.write_all(pcm)
        .await
        .context("mix cue into dubbing timeline")?;
    // A subsequent overlapping cue can read this data immediately.
    file.flush().await.context("flush mixed speech samples")?;
    Ok(())
}

fn output_directory(output: &Path) -> Result<tempfile::TempDir> {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    tempfile::Builder::new()
        .prefix(".speech-output-")
        .tempdir_in(parent)
        .context("stage generated speech beside its destination")
}

fn publish_audio(path: PathBuf, output: &Path) -> Result<()> {
    tempfile::TempPath::try_from_path(path)?
        .persist_noclobber(output)
        .context("publish speech audio")
}

fn has_spoken_text(text: &str) -> bool {
    if !text.chars().any(char::is_alphanumeric) {
        return false;
    }
    let is_sound_label = match (text.as_bytes().first(), text.as_bytes().last()) {
        (Some(b'('), Some(b')')) | (Some(b'['), Some(b']')) => matches!(
            text[1..text.len() - 1].trim().to_lowercase().as_str(),
            "music"
                | "applause"
                | "laughter"
                | "silence"
                | "noise"
                | "inaudible"
                | "nhạc"
                | "tiếng vỗ tay"
                | "tiếng cười"
                | "im lặng"
        ),
        _ => false,
    };
    !is_sound_label
}

fn has_audio_header(header: &[u8], format: &str) -> bool {
    if format == "wav" {
        return header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WAVE");
    }
    header.starts_with(b"ID3")
        || header
            .get(0..2)
            .is_some_and(|bytes| bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0)
}

fn native_wave_samples(wave: &[u8]) -> Option<&[u8]> {
    if !has_audio_header(wave, "wav") {
        return None;
    }
    let mut position = 12;
    let mut compatible = false;
    while let Some(prefix) = wave.get(position..position + 8) {
        let length = u32::from_le_bytes(prefix[4..8].try_into().ok()?) as usize;
        let start = position + 8;
        let end = start.checked_add(length)?;
        match &prefix[..4] {
            b"fmt " => {
                let format = wave.get(start..end)?;
                let code = u16::from_le_bytes(format.get(..2)?.try_into().ok()?);
                let channels = u16::from_le_bytes(format.get(2..4)?.try_into().ok()?);
                let rate = u32::from_le_bytes(format.get(4..8)?.try_into().ok()?);
                let bits = u16::from_le_bytes(format.get(14..16)?.try_into().ok()?);
                compatible = code == 1 && channels == 1 && rate == SAMPLE_RATE && bits == 16;
            }
            b"data" if compatible => {
                // Seekless WAV responses may advertise an unknown data length.
                let end = if length == u32::MAX as usize {
                    wave.len()
                } else {
                    end
                };
                let samples = wave.get(start..end)?;
                return (!samples.is_empty() && samples.len().is_multiple_of(2)).then_some(samples);
            }
            _ => {}
        }
        position = end.checked_add(length % 2)?;
    }
    None
}

fn tempo_filters(mut factor: f64) -> String {
    let mut filters = Vec::new();
    while factor > 2.0 {
        filters.push("atempo=2".into());
        factor /= 2.0;
    }
    filters.push(format!("atempo={factor:.8}"));
    filters.join(",")
}

async fn decode_wave(input: &Path, output: &Path, tempo: Option<&str>) -> Result<Vec<u8>> {
    let mut command = ffmpeg();
    command
        .args(["-f", "wav", "-i"])
        .arg(input)
        .args(["-map", "0:a:0"]);
    if let Some(filter) = tempo {
        command.args(["-filter:a", filter]);
    }
    command
        .args(["-f", "s16le", "-ac", "1", "-ar", "24000"])
        .arg(output);
    run_ffmpeg(command, "normalize speech audio").await?;
    fs::read(output).await.context("read normalized audio")
}

fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    command.kill_on_drop(true).args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-protocol_whitelist",
        "file",
    ]);
    command
}

async fn run_ffmpeg(mut command: Command, operation: &str) -> Result<()> {
    let result = command
        .output()
        .await
        .with_context(|| format!("cannot start FFmpeg to {operation}"))?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let details: String = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("no diagnostic from FFmpeg")
            .chars()
            .take(500)
            .collect();
        bail!(
            "FFmpeg could not {operation} ({}): {details}",
            result.status
        );
    }
    Ok(())
}
