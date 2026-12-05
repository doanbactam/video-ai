use std::{
    path::{Path, absolute},
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const DEMUXERS: &str = "mov,matroska,webm,avi,mpegts,mpeg,flv,ogg,mp3,wav,aac,flac,aiff,asf";
const SAMPLE_RATE: u64 = 8_000;
const SAMPLES_PER_MS: u64 = SAMPLE_RATE / 1_000;
const MAX_BINS: usize = 1_024;

#[derive(Debug, Serialize)]
pub struct Waveform {
    pub duration_ms: u64,
    pub peaks: Vec<f32>,
}

pub async fn analyze(path: &Path) -> Result<Waveform> {
    let path = absolute(path).context("resolve waveform media path")?;
    ensure!(
        fs::metadata(&path)
            .await
            .context("open waveform media")?
            .is_file(),
        "waveform media must be a file"
    );
    let probe = probe_media(&path).await?;
    let duration_ms = probe.duration_ms();
    if probe.streams.is_empty() {
        return Ok(Waveform {
            duration_ms: duration_ms.unwrap_or(0),
            peaks: Vec::new(),
        });
    }

    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            DEMUXERS,
            "-threads",
            "1",
            "-i",
        ])
        .arg(&path)
        .args([
            "-map",
            "0:a:0",
            "-af",
            "aresample=8000:async=1:first_pts=0",
            "-ac",
            "1",
        ]);
    if let Some(duration_ms) = duration_ms {
        command.args([
            "-t",
            &format!("{}.{:03}", duration_ms / 1_000, duration_ms % 1_000),
        ]);
    }
    let mut child = command
        .args(["-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("start FFmpeg for waveform")?;
    let stdout = child.stdout.take().context("open FFmpeg audio output")?;
    let stderr = child.stderr.take().context("open FFmpeg error output")?;
    let (bins, error, status) = tokio::try_join!(read_pcm(stdout), read_stderr(stderr), async {
        child.wait().await.context("wait for waveform FFmpeg")
    },)?;
    ensure!(status.success(), "decode waveform audio: {}", error.trim());
    Ok(bins.finish(duration_ms))
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<serde_json::Value>,
    format: ProbeFormat,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}

impl Probe {
    fn duration_ms(&self) -> Option<u64> {
        let milliseconds = self.format.duration.as_deref()?.parse::<f64>().ok()? * 1_000.0;
        // FFmpeg's -t option stores duration in signed microseconds.
        (milliseconds.is_finite()
            && milliseconds >= 1.0
            && milliseconds < (i64::MAX / 1_000) as f64)
            .then(|| milliseconds.round() as u64)
    }
}

async fn probe_media(path: &Path) -> Result<Probe> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            DEMUXERS,
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=index:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("start ffprobe for waveform")?;
    ensure!(
        output.status.success(),
        "probe waveform media: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("read waveform stream information")
}

#[derive(Debug)]
struct Bins {
    peaks: Vec<u16>,
    samples_per_bin: u64,
    pending_samples: u64,
    pending_peak: u16,
    total_samples: u64,
}

impl Bins {
    fn new() -> Self {
        Self {
            peaks: Vec::with_capacity(MAX_BINS),
            samples_per_bin: SAMPLE_RATE / 10,
            pending_samples: 0,
            pending_peak: 0,
            total_samples: 0,
        }
    }

    fn capacity(&mut self) -> u64 {
        // Pairwise maxima preserve transient peaks when the timeline grows.
        if self.peaks.len() == MAX_BINS {
            for pair in 0..MAX_BINS / 2 {
                self.peaks[pair] = self.peaks[pair * 2].max(self.peaks[pair * 2 + 1]);
            }
            self.peaks.truncate(MAX_BINS / 2);
            self.samples_per_bin *= 2;
        }
        self.samples_per_bin - self.pending_samples
    }

    fn add(&mut self, samples: u64, peak: u16) {
        self.total_samples += samples;
        self.pending_samples += samples;
        self.pending_peak = self.pending_peak.max(peak);
        if self.pending_samples == self.samples_per_bin {
            self.peaks.push(self.pending_peak);
            self.pending_samples = 0;
            self.pending_peak = 0;
        }
    }

    fn append_pcm(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let samples = self.capacity().min((bytes.len() / 2) as u64);
            let (current_bin, remaining) = bytes.split_at(samples as usize * 2);
            let peak = current_bin
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&sample| i16::from_le_bytes(sample).unsigned_abs())
                .max()
                .unwrap_or(0);
            self.add(samples, peak);
            bytes = remaining;
        }
    }

    fn finish(mut self, media_duration_ms: Option<u64>) -> Waveform {
        let duration_ms =
            media_duration_ms.unwrap_or_else(|| self.total_samples.div_ceil(SAMPLES_PER_MS));
        let mut missing = duration_ms
            .saturating_mul(SAMPLES_PER_MS)
            .saturating_sub(self.total_samples);
        while missing > 0 {
            let samples = self.capacity().min(missing);
            self.add(samples, 0);
            missing -= samples;
        }
        if self.pending_samples > 0 {
            self.peaks.push(self.pending_peak);
        }
        Waveform {
            duration_ms,
            peaks: self
                .peaks
                .into_iter()
                .map(|peak| f32::from(peak) / 32768.0)
                .collect(),
        }
    }
}

async fn read_pcm(mut stdout: impl AsyncRead + Unpin) -> Result<Bins> {
    let mut buffer = [0; 16 * 1024];
    let mut carry = 0;
    let mut bins = Bins::new();
    loop {
        let read = stdout
            .read(&mut buffer[carry..])
            .await
            .context("read FFmpeg PCM")?;
        if read == 0 {
            break;
        }
        let available = read + carry;
        carry = available % 2;
        bins.append_pcm(&buffer[..available - carry]);
        if carry > 0 {
            buffer[0] = buffer[available - 1];
        }
    }
    ensure!(carry == 0, "FFmpeg returned an incomplete PCM sample");
    Ok(bins)
}

async fn read_stderr(mut stderr: impl AsyncRead + Unpin) -> Result<String> {
    const ERROR_LIMIT: usize = 8 * 1024;
    let mut message = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        let count = stderr
            .read(&mut buffer)
            .await
            .context("read FFmpeg error")?;
        if count == 0 {
            break;
        }
        let available = (ERROR_LIMIT - message.len()).min(count);
        message.extend_from_slice(&buffer[..available]);
    }
    Ok(String::from_utf8_lossy(&message).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amplitude_includes_the_negative_pcm_limit() {
        let mut bins = Bins::new();
        bins.append_pcm(&i16::MIN.to_le_bytes());
        let result = bins.finish(Some(350));
        assert_eq!(result.duration_ms, 350);
        assert_eq!(result.peaks, vec![1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn long_silence_keeps_bins_bounded_and_preserves_a_transient() {
        let mut bins = Bins::new();
        bins.append_pcm(&i16::MIN.to_le_bytes());
        let result = bins.finish(Some(7200 * 1000));
        assert_eq!(result.duration_ms, 7_200_000);
        assert!(result.peaks.len() <= MAX_BINS);
        assert_eq!(result.peaks[0], 1.0);
        assert!(result.peaks[1..].iter().all(|peak| *peak == 0.0));
    }
}
