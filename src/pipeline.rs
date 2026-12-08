use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tokio::{fs, io::AsyncReadExt};

use crate::{
    background_cache::BackgroundCache,
    clips, dubbing, media,
    provider::Provider,
    render::{self, Layout},
    subtitle::{self, Cue},
};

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
    Dubbing,
    Separating,
    Mixing,
    Muxing,
    Rendering,
    Clipping,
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
    Remote(String),
    Local { path: PathBuf, publish: bool },
    CaptionsOnly,
}

#[derive(Clone, Copy, Default, ValueEnum)]
pub enum CaptionSource {
    #[default]
    Auto,
    Whisper,
    Platform,
}

pub struct Request {
    pub input: Input,
    pub captions: Option<PathBuf>,
    pub source: Option<String>,
    pub target: Option<String>,
    pub translation_agent: bool,
    pub glossary: Vec<crate::provider::GlossaryTerm>,
    pub embed: bool,
    pub download_only: bool,
    pub download_option: Option<String>,
    pub download_probe: Option<Arc<media::DownloadProbe>>,
    pub caption_source: CaptionSource,
    pub dub: bool,
    pub keep_background: bool,
    pub voice: Option<String>,
    pub layout: Option<Layout>,
    pub title: Option<String>,
    pub clips: Option<clips::Options>,
    pub segment: Option<render::Segment>,
    pub cut_bottom_percent: Option<u8>,
    pub background_cache: Option<Arc<BackgroundCache>>,
}

impl Timings {
    pub fn finished(start: Instant) -> Self {
        Self {
            total: elapsed(start),
            ..Self::default()
        }
    }
}

impl Request {
    pub fn new(input: Input) -> Self {
        Self {
            input,
            captions: None,
            source: None,
            target: None,
            translation_agent: false,
            glossary: Vec::new(),
            embed: false,
            download_only: false,
            download_option: None,
            download_probe: None,
            caption_source: CaptionSource::Auto,
            dub: false,
            keep_background: false,
            voice: None,
            layout: None,
            title: None,
            clips: None,
            segment: None,
            cut_bottom_percent: None,
            background_cache: None,
        }
    }

    pub fn uses_provider(&self) -> bool {
        !self.download_only && (self.captions.is_none() || self.target.is_some())
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.translation_agent
                || (!self.download_only
                    && self
                        .target
                        .as_deref()
                        .is_some_and(|target| !target.trim().is_empty())),
            "AI translation review requires a target language"
        );
        ensure!(
            self.glossary.is_empty() || self.translation_agent,
            "glossary requires AI translation review"
        );
        if let Some(percent) = self.cut_bottom_percent {
            render::validate_cut_bottom(percent)?;
            ensure!(
                self.layout.is_some() && !self.download_only,
                "bottom crop requires an MP4 layout"
            );
        }
        if self.keep_background {
            ensure!(
                self.dub && !self.download_only && !matches!(self.input, Input::CaptionsOnly),
                "keeping the background requires dubbing and a source media file"
            );
        }
        if let Some(segment) = self.segment {
            segment.validate()?;
            ensure!(
                matches!(self.input, Input::Local { .. })
                    && self.captions.is_some()
                    && self.layout.is_some()
                    && !self.embed
                    && self.clips.is_none()
                    && self.target.is_none()
                    && !self.download_only,
                "segment export requires local video, existing subtitles and an MP4 layout"
            );
        }
        if let Input::Remote(url) = &self.input {
            media::normalize_video_url(url)?;
        }
        if self.download_only {
            ensure!(
                matches!(self.input, Input::Remote(_)),
                "download requires a supported video URL"
            );
            return Ok(());
        }
        if matches!(self.caption_source, CaptionSource::Platform) {
            ensure!(
                matches!(self.input, Input::Remote(_)) || self.captions.is_some(),
                "platform captions require a supported video link"
            );
        }
        ensure!(
            self.download_option.is_none(),
            "download format selection requires download-only mode"
        );
        if matches!(self.input, Input::CaptionsOnly) {
            ensure!(self.captions.is_some(), "provide an SRT or WebVTT file");
            ensure!(
                !self.embed && self.layout.is_none() && self.clips.is_none(),
                "embedding or rendering subtitles requires a video"
            );
        }
        if let Input::Local { path, .. } = &self.input
            && media::audio_extension(path).is_some()
        {
            ensure!(
                !self.embed && self.layout.is_none() && self.clips.is_none(),
                "embedding, rendering and clipping require a video source"
            );
        }
        if let Some(clips) = self.clips {
            clips.validate()?;
        }
        if let Some(source) = &self.source {
            ensure!(
                source.len() <= 12
                    && !source.is_empty()
                    && source
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                "source language must be a language code such as en, yue or zh"
            );
        }
        if let Some(target) = &self.target {
            ensure!(
                target.chars().count() <= 80 && !target.chars().any(char::is_control),
                "target language must be at most 80 characters"
            );
        }
        if let Some(voice) = &self.voice {
            ensure!(
                voice.chars().count() <= 100 && !voice.chars().any(char::is_control),
                "voice is too long"
            );
        }
        if let Some(title) = &self.title {
            ensure!(
                title.chars().count() <= 150 && !title.chars().any(char::is_control),
                "title is too long"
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
    native_captions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extracting: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcribing: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    translating: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitles: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dubbing: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    separating: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mixing: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    muxing: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rendering: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    clipping: Option<u64>,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub artifacts: Vec<Artifact>,
    pub timings_ms: Timings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation_usage: Option<crate::provider::TranslationUsage>,
}

#[derive(Deserialize, Serialize)]
pub struct CueTracks {
    pub source: Vec<Cue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translated: Option<Vec<Cue>>,
}

pub fn video_extension(path: &Path) -> Option<&'static str> {
    extension(
        path,
        &[
            "mp4", "mkv", "webm", "mov", "avi", "m4v", "mpeg", "mpg", "ts", "flv", "ogv",
        ],
    )
}

fn extension(path: &Path, supported: &[&'static str]) -> Option<&'static str> {
    let suffix = path.extension()?.to_str()?;
    supported
        .iter()
        .copied()
        .find(|item| suffix.eq_ignore_ascii_case(item))
}

fn download_name(path: &Path) -> Result<String> {
    if let Some(ext) = extension(path, &["srt", "vtt"]) {
        Ok(format!("captions.{ext}"))
    } else if let Some(ext) = media::audio_extension(path) {
        Ok(format!("audio.{ext}"))
    } else {
        Ok(format!(
            "video.{}",
            video_extension(path).context("unsupported downloaded media format")?
        ))
    }
}

pub fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

pub async fn run(
    mut request: Request,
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

    let (video, publish_video) = match &request.input {
        Input::Remote(url) => {
            notify(Stage::Downloading);
            let stage_start = Instant::now();
            let download_dir = working.join("download");
            fs::create_dir(&download_dir).await?;
            let (video, native_captions) = if let Some(option) = &request.download_option {
                let media = if let Some(probe) = &request.download_probe {
                    media::download_from_probe(probe, &download_dir, option).await?
                } else {
                    media::download_selected(url, &download_dir, option).await?
                };
                (media, None)
            } else if !request.download_only
                && request.captions.is_none()
                && !matches!(request.caption_source, CaptionSource::Whisper)
            {
                media::download_with_captions(url, &download_dir, request.source.as_deref()).await?
            } else {
                (media::download(url, &download_dir).await?, None)
            };
            timings.downloading = Some(elapsed(stage_start));
            if let Some(path) = native_captions
                && read_captions(&path).await.is_ok()
            {
                request.captions = Some(path);
            }
            if !request.download_only
                && request.captions.is_none()
                && matches!(request.caption_source, CaptionSource::Platform)
            {
                let stage_start = Instant::now();
                let captions_dir = working.join("native");
                fs::create_dir(&captions_dir).await?;
                request.captions = Some(
                    media::preferred_captions(url, &captions_dir, request.source.as_deref())
                        .await?
                        .context("this video has no matching platform subtitles")?,
                );
                timings.native_captions = Some(elapsed(stage_start));
            }
            (Some(video), true)
        }
        Input::Local { path, publish } => (Some(path.clone()), *publish),
        Input::CaptionsOnly => (None, false),
    };

    if !request.download_only {
        if let Some(segment) = request.segment {
            let path = video
                .as_deref()
                .context("segment export requires a video")?;
            request.segment = Some(segment.within_video(render::video_duration(path).await?)?);
        }
        let source = match request.captions {
            Some(path) => read_captions(&path).await?,
            None => {
                let provider = provider.context("speech recognition is not configured")?;
                let video = video
                    .as_deref()
                    .context("audio extraction requires a video")?;
                notify(Stage::Extracting);
                let stage_start = Instant::now();
                let audio = working.join(provider.audio_filename());
                media::extract_audio(video, &audio).await?;
                timings.extracting = Some(elapsed(stage_start));

                notify(Stage::Transcribing);
                let stage_start = Instant::now();
                let cues = provider
                    .transcribe(&audio, request.source.as_deref())
                    .await?;
                timings.transcribing = Some(elapsed(stage_start));
                cues
            }
        };
        let (source, segment_source) = if let Some(segment) = request.segment {
            let cues = segment.rebase(&source);
            ensure!(
                !cues.is_empty(),
                "the selected segment contains no subtitles"
            );
            (cues, request.dub.then_some(source))
        } else {
            (source, None)
        };
        let translated = if let Some(target) = request.target {
            notify(Stage::Translating);
            let stage_start = Instant::now();
            let cues = provider
                .context("translation is not configured")?
                .translate(
                    &source,
                    &target,
                    request.source.as_deref(),
                    request.translation_agent,
                    request.glossary,
                )
                .await?;
            timings.translating = Some(elapsed(stage_start));
            Some(cues)
        } else {
            None
        };
        let tracks = CueTracks { source, translated };
        let preferred = tracks.translated.as_deref().unwrap_or(&tracks.source);
        notify(Stage::Subtitles);
        let stage_start = Instant::now();
        write_tracks(&output, &tracks, &mut artifacts).await?;
        timings.subtitles = Some(elapsed(stage_start));

        let background = if request.keep_background {
            notify(Stage::Separating);
            let stage_start = Instant::now();
            let source = video
                .as_deref()
                .context("background separation requires source audio")?;
            let path = if let Some(cache) = &request.background_cache {
                cache.separate(source, working, request.segment).await?
            } else {
                media::separate_background(source, working, request.segment).await?
            };
            timings.separating = Some(elapsed(stage_start));
            path
        } else {
            None
        };

        let audio = if request.dub {
            notify(Stage::Dubbing);
            let stage_start = Instant::now();
            let path = output.join("dubbed.mp3");
            dubbing::dub(
                segment_source.as_deref().unwrap_or(preferred),
                request.voice.as_deref(),
                &path,
                working,
                request.segment,
            )
            .await?;
            artifacts.push(artifact("dubbed.mp3"));
            timings.dubbing = Some(elapsed(stage_start));
            if let Some(background) = background {
                notify(Stage::Mixing);
                let stage_start = Instant::now();
                let mixed = output.join("dubbed-mix.m4a");
                media::mix_dubbed_audio(&background, &path, &mixed).await?;
                artifacts.push(artifact("dubbed-mix.m4a"));
                timings.mixing = Some(elapsed(stage_start));
                Some(mixed)
            } else {
                Some(path)
            }
        } else {
            None
        };

        if request.embed {
            notify(Stage::Muxing);
            let stage_start = Instant::now();
            let srt = if tracks.translated.is_some() {
                "translated.srt"
            } else {
                "source.srt"
            };
            media::embed(
                video.as_deref().context("embedding requires a video")?,
                &output.join(srt),
                &output.join("subtitled.mkv"),
                audio.as_deref(),
            )
            .await?;
            artifacts.push(artifact("subtitled.mkv"));
            timings.muxing = Some(elapsed(stage_start));
        }

        if let Some(layout) = request.layout {
            notify(Stage::Rendering);
            let stage_start = Instant::now();
            let cues = match (layout, &tracks.translated, &audio) {
                (Layout::Horizontal, _, _) if request.cut_bottom_percent.is_some() => {
                    preferred.to_vec()
                }
                (Layout::Vertical, _, _) if request.cut_bottom_percent.is_some() => {
                    subtitle::short_form(preferred)?
                }
                (Layout::Vertical, Some(target), None) => {
                    subtitle::short_bilingual(&tracks.source, target)?
                }
                (Layout::Vertical, _, _) => subtitle::short_form(preferred)?,
                (Layout::Horizontal, Some(target), None) => {
                    subtitle::bilingual(&tracks.source, target)?
                }
                (Layout::Horizontal, _, _) => preferred.to_vec(),
            };
            let mut options = render::Options::new(layout);
            options.audio = audio.as_deref();
            options.title = request.title.as_deref();
            options.segment = request.segment;
            options.cut_bottom_percent = request.cut_bottom_percent;
            render::render(
                video.as_deref().context("render requires a video")?,
                render::Captions::Cues(&cues),
                &output.join("rendered.mp4"),
                working,
                options,
            )
            .await?;
            artifacts.push(artifact("rendered.mp4"));
            timings.rendering = Some(elapsed(stage_start));
        }
        if let Some(options) = request.clips {
            notify(Stage::Clipping);
            let stage_start = Instant::now();
            let files = clips::create(
                video.as_deref().context("clipping requires a video")?,
                &tracks.source,
                &output,
                options,
            )
            .await?;
            artifacts.extend(files.into_iter().map(artifact));
            timings.clipping = Some(elapsed(stage_start));
        }
    }

    if publish_video {
        let video = video.context("publishing requires a media file")?;
        let name = download_name(&video)?;
        fs::rename(video, output.join(&name))
            .await
            .context("publish original media")?;
        artifacts.push(artifact(name));
    }
    timings.total = elapsed(started);
    Ok(Outcome {
        artifacts,
        translation_usage: timings
            .translating
            .and(provider)
            .map(Provider::translation_usage),
        timings_ms: timings,
    })
}

pub async fn read_captions(path: &Path) -> Result<Vec<Cue>> {
    let file = fs::File::open(path).await.context("open subtitle file")?;
    let mut data = String::new();
    file.take((CAPTIONS_LIMIT + 1) as u64)
        .read_to_string(&mut data)
        .await
        .context("read subtitles as UTF-8")?;
    ensure!(data.len() <= CAPTIONS_LIMIT, "subtitle file exceeds 2 MiB");
    subtitle::parse(&data).context("parse subtitle file")
}

pub fn artifact(name: impl Into<String>) -> Artifact {
    let name = name.into();
    Artifact {
        url: name.clone(),
        name,
    }
}

pub async fn write_tracks(
    output: &Path,
    tracks: &CueTracks,
    artifacts: &mut Vec<Artifact>,
) -> Result<()> {
    write_captions(output, "source", &tracks.source, artifacts).await?;
    if let Some(translated) = &tracks.translated {
        write_captions(output, "translated", translated, artifacts).await?;
        let bilingual = subtitle::bilingual(&tracks.source, translated)?;
        write_captions(output, "bilingual", &bilingual, artifacts).await?;
        let portrait = subtitle::short_bilingual(&tracks.source, translated)?;
        write_captions(output, "portrait", &portrait, artifacts).await?;
    }
    Ok(())
}

async fn write_captions(
    output: &Path,
    stem: &str,
    cues: &[Cue],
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
