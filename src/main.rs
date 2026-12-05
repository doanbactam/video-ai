mod media;
mod pipeline;
mod provider;
mod server;
mod subtitle;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use tokio::fs;

use pipeline::{Input, Request, SAMPLE};
use provider::Provider;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create subtitles for a local video or YouTube URL.
    Run {
        /// Local video or YouTube URL. Optional with an existing subtitle file.
        #[arg(long, value_name = "PATH_OR_URL")]
        input: Option<String>,
        /// Existing SRT or WebVTT, skipping speech recognition.
        #[arg(long, value_name = "FILE")]
        captions: Option<PathBuf>,
        /// ISO 639-1 code for the original audio. Automatic when omitted.
        #[arg(long, value_name = "CODE")]
        source: Option<String>,
        /// Language name or code. Omit to keep the original language.
        #[arg(long, value_name = "LANGUAGE")]
        target: Option<String>,
        /// Add a selectable subtitle track to a Matroska copy of the video.
        #[arg(long)]
        embed: bool,
        /// Empty or absent output directory.
        #[arg(long, value_name = "DIRECTORY")]
        output: PathBuf,
    },
    /// Download a YouTube video without speech recognition or translation.
    Download {
        #[arg(long, default_value = SAMPLE)]
        input: String,
        #[arg(long, value_name = "DIRECTORY")]
        output: PathBuf,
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
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Run {
            input,
            captions,
            source,
            target,
            embed,
            output,
        } => {
            let input = match input {
                Some(input) if input.starts_with("https://") || input.starts_with("http://") => {
                    Input::Youtube(input)
                }
                Some(input) => {
                    let path = fs::canonicalize(&input).await.context("find input video")?;
                    ensure!(
                        fs::metadata(&path).await?.is_file(),
                        "input must be a video file"
                    );
                    Input::Local {
                        path,
                        publish: false,
                    }
                }
                None => Input::CaptionsOnly,
            };
            execute(
                Request {
                    input,
                    captions,
                    source: optional_text(source),
                    target: optional_text(target),
                    embed,
                    download_only: false,
                },
                output,
            )
            .await
        }
        Command::Download { input, output } => {
            execute(
                Request {
                    input: Input::Youtube(input),
                    captions: None,
                    source: None,
                    target: None,
                    embed: false,
                    download_only: true,
                },
                output,
            )
            .await
        }
        Command::Serve { bind, data, jobs } => server::serve(bind, data, jobs).await,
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
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .await
        .context("create output parent directory")?;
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
