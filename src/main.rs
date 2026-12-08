mod agent;
mod background_cache;
mod claude;
mod clips;
mod dubbing;
mod extensions;
mod local_asr;
mod mcp;
mod media;
mod pipeline;
mod provider;
mod render;
mod review;
mod schedules;
mod server;
mod settings;
mod subtitle;
mod translate;
mod ui;
mod waveform;
#[cfg(windows)]
mod windows_studio;
mod workspace;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use tokio::fs;

use pipeline::{CaptionSource, Input, Request, SAMPLE};
use provider::Provider;
use render::{Layout, Preset};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create subtitles for a local video, audio or a supported platform link.
    Run {
        /// Local video, audio or supported platform link. Optional with an existing subtitle file.
        #[arg(long, value_name = "PATH_OR_URL")]
        input: Option<String>,
        /// Existing SRT or WebVTT, skipping speech recognition.
        #[arg(long, value_name = "FILE")]
        captions: Option<PathBuf>,
        /// Language code for the original audio. Automatic when omitted.
        #[arg(long, value_name = "CODE")]
        source: Option<String>,
        /// Language name or code. Omit to keep the original language.
        #[arg(long, value_name = "LANGUAGE")]
        target: Option<String>,
        /// Use the AI agent to prepare terminology, draft subtitles and review the translation.
        #[arg(long, requires = "target")]
        translation_agent: bool,
        /// Glossary file with one "source = translation" pair per line.
        #[arg(long, value_name = "FILE", requires = "translation_agent")]
        glossary: Option<PathBuf>,
        /// Add a selectable subtitle track to a Matroska copy of the video.
        #[arg(long)]
        embed: bool,
        /// Prefer platform captions, or always use speech recognition.
        #[arg(long, value_enum, default_value_t = CaptionSource::Auto)]
        caption_source: CaptionSource,
        /// Synthesize timestamp-aligned narration from the translated or source subtitles.
        #[arg(long)]
        dub: bool,
        /// Separate original vocals and mix the background with the dubbed speech.
        #[arg(long, requires = "dub")]
        keep_background: bool,
        /// Voice supported by the speech provider.
        #[arg(long)]
        voice: Option<String>,
        /// Burn captions into a horizontal or vertical H.264 video.
        #[arg(long, value_enum)]
        render: Option<Layout>,
        /// Title to display in vertical video.
        #[arg(long)]
        title: Option<String>,
        /// Select up to this many subtitle-guided highlights from the source video.
        #[arg(long)]
        clips: Option<usize>,
        #[arg(long, default_value_t = 90)]
        min_clip_seconds: u64,
        #[arg(long, default_value_t = 180)]
        max_clip_seconds: u64,
        /// Empty or absent output directory.
        #[arg(long, value_name = "DIRECTORY")]
        output: PathBuf,
    },
    /// Download a video, audio track or platform subtitle.
    Download {
        #[arg(long, default_value = SAMPLE)]
        input: String,
        /// Select an option ID from the inspect command.
        #[arg(long)]
        option: Option<String>,
        #[arg(long, value_name = "DIRECTORY")]
        output: PathBuf,
    },
    /// List available formats and platform subtitles.
    Inspect {
        #[arg(long)]
        input: String,
    },
    /// Burn subtitles from SRT, WebVTT or ASS into an MP4.
    Render {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        captions: PathBuf,
        #[arg(long, value_enum, default_value_t = Layout::Horizontal)]
        layout: Layout,
        #[arg(long)]
        audio: Option<PathBuf>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, value_enum, default_value_t = Preset::Fast)]
        preset: Preset,
        #[arg(long, default_value_t = 23)]
        crf: u8,
        #[arg(long)]
        font: Option<String>,
        #[arg(long)]
        font_size: Option<u32>,
        /// Crop 1–30 percent from the bottom to remove hard subtitles and fade the new subtitle backdrop.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=30))]
        cut_bottom_percent: Option<u8>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Synthesize narration from text or a timed subtitle file.
    Tts {
        #[arg(
            long,
            required_unless_present = "captions",
            conflicts_with = "captions"
        )]
        text: Option<String>,
        #[arg(long)]
        captions: Option<PathBuf>,
        #[arg(long)]
        voice: Option<String>,
        /// Playback rate factor for untimed narration.
        #[arg(long, conflicts_with = "captions")]
        speed: Option<f32>,
        /// Delivery, tone or emotion instructions for providers that support them.
        #[arg(long, conflicts_with = "captions")]
        instructions: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Expose the local OpenCreator service as an MCP server over stdio.
    Mcp {
        /// Address of the running OpenCreator service.
        #[arg(long, default_value = "127.0.0.1:3000")]
        server: SocketAddr,
        /// Directory from which the MCP client may upload video, audio or subtitle files.
        #[arg(long, value_name = "DIRECTORY")]
        input_dir: Option<PathBuf>,
    },
    /// Serve the local web app and job API.
    Serve {
        #[arg(long, default_value = "127.0.0.1:3000")]
        bind: SocketAddr,
        #[arg(long, default_value = "opencreator-data")]
        data: PathBuf,
        /// Maximum number of simultaneous jobs, including uploads.
        #[arg(long, default_value_t = 2)]
        jobs: usize,
        #[arg(long, hide = true)]
        shutdown_on_stdin: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(windows)]
    if std::env::args_os().len() == 1 {
        return windows_studio::launch().await;
    }
    match Cli::parse().command {
        Command::Mcp { server, input_dir } => mcp::serve(server, input_dir).await,
        Command::Run {
            input,
            captions,
            source,
            target,
            translation_agent,
            glossary,
            embed,
            caption_source,
            dub,
            keep_background,
            voice,
            render,
            title,
            clips,
            min_clip_seconds,
            max_clip_seconds,
            output,
        } => {
            let input = match input {
                Some(input) if input.starts_with("https://") || input.starts_with("http://") => {
                    Input::Remote(input)
                }
                Some(input) => {
                    let path = fs::canonicalize(&input).await.context("find input media")?;
                    ensure!(
                        fs::metadata(&path).await?.is_file(),
                        "input must be a video or audio file"
                    );
                    Input::Local {
                        path,
                        publish: false,
                    }
                }
                None => Input::CaptionsOnly,
            };
            let mut request = Request::new(input);
            request.captions = captions;
            request.source = optional_text(source);
            request.target = optional_text(target);
            request.translation_agent = translation_agent;
            if let Some(path) = glossary {
                ensure!(
                    fs::metadata(&path).await?.len() <= 4096,
                    "translation glossary exceeds 4096 bytes"
                );
                let text = fs::read_to_string(&path)
                    .await
                    .context("read translation glossary")?;
                request.glossary = provider::parse_glossary(&text)?;
            }
            request.embed = embed;
            request.caption_source = caption_source;
            request.dub = dub;
            request.keep_background = keep_background;
            request.voice = optional_text(voice);
            request.layout = render;
            request.title = optional_text(title);
            request.clips = clips.map(|count| clips::Options {
                count,
                min_seconds: min_clip_seconds,
                max_seconds: max_clip_seconds,
            });
            execute(request, output).await
        }
        Command::Download {
            input,
            option,
            output,
        } => {
            let mut request = Request::new(Input::Remote(input));
            request.download_only = true;
            request.download_option = option;
            execute(request, output).await
        }
        Command::Inspect { input } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&media::probe(&input).await?)?
            );
            Ok(())
        }
        Command::Render {
            input,
            captions,
            layout,
            audio,
            title,
            preset,
            crf,
            font,
            font_size,
            cut_bottom_percent,
            output,
        } => {
            let working = tempfile::tempdir_in(create_parent(&output).await?)?;
            let options = render::Options {
                layout,
                title: title.as_deref(),
                audio: audio.as_deref(),
                preset,
                crf,
                font: font.as_deref(),
                font_size,
                segment: None,
                cut_bottom_percent,
            };
            if captions
                .extension()
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case("ass"))
            {
                render::render(
                    &input,
                    render::Captions::Ass(&captions),
                    &output,
                    working.path(),
                    options,
                )
                .await
            } else {
                let cues = pipeline::read_captions(&captions).await?;
                render::render(
                    &input,
                    render::Captions::Cues(&cues),
                    &output,
                    working.path(),
                    options,
                )
                .await
            }
        }
        Command::Tts {
            text,
            captions,
            voice,
            speed,
            instructions,
            output,
        } => {
            let parent = create_parent(&output).await?;
            if let Some(captions) = captions {
                let working = tempfile::tempdir_in(parent)?;
                let cues = pipeline::read_captions(&captions).await?;
                dubbing::dub(&cues, voice.as_deref(), &output, working.path(), None).await
            } else {
                dubbing::speak(
                    text.as_deref().context("provide text or captions")?,
                    voice.as_deref(),
                    speed,
                    instructions.as_deref(),
                    &output,
                )
                .await
            }
        }
        Command::Serve {
            bind,
            data,
            jobs,
            shutdown_on_stdin,
        } => {
            if shutdown_on_stdin {
                server::serve_until(bind, data, jobs, |_| {}, async {
                    // The desktop launcher owns this pipe. EOF also covers a launcher crash.
                    let _ = tokio::io::copy(&mut tokio::io::stdin(), &mut tokio::io::sink()).await;
                })
                .await
            } else {
                server::serve(bind, data, jobs).await
            }
        }
    }
}

fn optional_text(text: Option<String>) -> Option<String> {
    text.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

async fn execute(request: Request, output: PathBuf) -> Result<()> {
    request.validate()?;
    ensure!(
        output.file_name().is_some(),
        "output must name a result directory"
    );
    check_output(&output).await?;
    let parent = create_parent(&output).await?;
    let working = tempfile::Builder::new()
        .prefix(".opencreator-")
        .tempdir_in(parent)?;
    let provider = request
        .uses_provider()
        .then(Provider::from_env)
        .transpose()?;

    let run = pipeline::run(request, provider.as_ref(), working.path(), |stage| {
        eprintln!("{stage:?}")
    });
    let outcome = tokio::select! {
        result = run => result?,
        signal = tokio::signal::ctrl_c() => {
            signal.context("listen for interruption")?;
            anyhow::bail!("job interrupted");
        }
    };
    check_output(&output).await?;
    fs::rename(working.path().join("outputs"), &output)
        .await
        .context("publish output directory")?;
    println!("{}", serde_json::to_string(&outcome)?);
    Ok(())
}

async fn create_parent(output: &Path) -> Result<&Path> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .await
        .context("create output parent directory")?;
    Ok(parent)
}

async fn check_output(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) => {
            ensure!(metadata.is_dir(), "output must be a directory");
            ensure!(
                fs::read_dir(path).await?.next_entry().await?.is_none(),
                "output directory must be empty"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect output directory"),
    }
    Ok(())
}
