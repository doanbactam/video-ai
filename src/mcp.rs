use std::{
    collections::HashSet,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Client, RequestBuilder,
    multipart::{Form, Part},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    fs,
    io::{self, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    media,
    pipeline::{self, CueTracks},
};

const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const DEFAULT_PAGE: usize = 40;
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

struct Service {
    base: String,
    client: Client,
    input_dir: Option<PathBuf>,
}

pub async fn serve(server: SocketAddr, input_dir: Option<PathBuf>) -> Result<()> {
    ensure!(
        server.ip().is_loopback() && server.port() != 0,
        "MCP requires a running OpenCreator server at an explicit loopback address"
    );
    let input_dir = if let Some(dir) = input_dir {
        let dir = fs::canonicalize(dir)
            .await
            .context("resolve MCP input directory")?;
        ensure!(
            fs::metadata(&dir).await?.is_dir(),
            "MCP input path must be a directory"
        );
        Some(dir)
    } else {
        None
    };
    let service = Service {
        base: format!("http://{server}"),
        client: Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build()?,
        input_dir,
    };
    let mut input = BufReader::new(io::stdin());
    let mut output = io::stdout();
    let mut frame = Vec::new();
    let mut initialized = false;
    loop {
        frame.clear();
        let size = (&mut input)
            .take((MAX_MESSAGE + 1) as u64)
            .read_until(b'\n', &mut frame)
            .await?;
        if size == 0 {
            break;
        }
        ensure!(size <= MAX_MESSAGE, "MCP request exceeds 8 MiB");
        let response = match serde_json::from_slice::<Value>(&frame) {
            Ok(message) => service.dispatch(message, &mut initialized).await,
            Err(_) => Some(rpc_error(Value::Null, -32700, "Parse error")),
        };
        if let Some(response) = response {
            let mut bytes = serde_json::to_vec(&response)?;
            bytes.push(b'\n');
            output.write_all(&bytes).await?;
            output.flush().await?;
        }
    }
    Ok(())
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}})
}

impl Service {
    async fn dispatch(&self, message: Value, initialized: &mut bool) -> Option<Value> {
        let id = message.get("id").cloned();
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || !message.get("method").is_some_and(Value::is_string)
            || id
                .as_ref()
                .is_some_and(|value| !value.is_string() && !value.is_number())
        {
            return Some(rpc_error(Value::Null, -32600, "Invalid request"));
        }
        let id = id?;
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let result = match method {
            "initialize" => {
                let Some(requested) = params["protocolVersion"].as_str() else {
                    return Some(rpc_error(id, -32602, "protocolVersion is required"));
                };
                let version = PROTOCOLS
                    .iter()
                    .copied()
                    .find(|version| *version == requested)
                    .unwrap_or(PROTOCOLS[0]);
                *initialized = true;
                json!({
                    "protocolVersion":version,
                    "capabilities":{"tools":{}},
                    "serverInfo":{"name":"opencreator","version":env!("CARGO_PKG_VERSION")},
                    "instructions":"Start a job, poll with get_job, read subtitles with get_cues, save text edits as a new revision, then export that revision. Use returned URLs for results."
                })
            }
            "ping" => json!({}),
            _ if !*initialized => return Some(rpc_error(id, -32002, "Initialize first")),
            "tools/list" => json!({"tools":tools()}),
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Some(rpc_error(id, -32602, "Tool name is required"));
                };
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.call(name, arguments).await {
                    Ok(value) => json!({"content":[{"type":"text","text":value.to_string()}]}),
                    Err(error) => {
                        json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]})
                    }
                }
            }
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        match name {
            "start_job" => {
                let args: Start = parse(args)?;
                self.start(args).await
            }
            "inspect_video" => {
                let args: Inspect = parse(args)?;
                let url = media::normalize_video_url(&args.url)?;
                self.json(
                    self.client
                        .post(format!("{}/api/downloads/probe", self.base))
                        .json(&json!({ "url": url })),
                )
                .await
            }
            "get_job" => {
                let args: Job = parse(args)?;
                let mut result = self
                    .json(self.client.get(self.job_url(&args.job_id)?))
                    .await?;
                self.links(&mut result);
                Ok(result)
            }
            "get_cues" => {
                let args: Page = parse(args)?;
                ensure!((1..=100).contains(&args.limit), "limit must be 1–100");
                let tracks = self.tracks(&args.job_id).await?;
                let total = tracks.source.len();
                let end = args.offset.saturating_add(args.limit).min(total);
                let cues = (args.offset.min(total)..end)
                    .map(|index| {
                        let translated =
                            tracks.translated.as_ref().and_then(|cues| cues.get(index));
                        json!({"index":index,"source":tracks.source[index],"translated":translated})
                    })
                    .collect::<Vec<_>>();
                Ok(
                    json!({"job_id":args.job_id,"total":total,"next_offset":(end < total).then_some(end),"cues":cues}),
                )
            }
            "save_revision" => {
                let args: Revision = parse(args)?;
                ensure!(
                    !args.edits.is_empty() && args.edits.len() <= 1000,
                    "provide 1–1000 edits"
                );
                let mut tracks = self.tracks(&args.job_id).await?;
                let mut seen = HashSet::new();
                for edit in args.edits {
                    ensure!(
                        seen.insert(edit.index),
                        "duplicate cue index {}",
                        edit.index
                    );
                    ensure!(
                        edit.source.is_some() || edit.translated.is_some(),
                        "cue edit must provide text"
                    );
                    let cue = tracks
                        .source
                        .get_mut(edit.index)
                        .context("cue index out of range")?;
                    if let Some(value) = edit.source {
                        cue.text = cue_text(value)?;
                    }
                    if let Some(value) = edit.translated {
                        let cue = tracks
                            .translated
                            .as_mut()
                            .and_then(|cues| cues.get_mut(edit.index))
                            .context("the job has no translated cue at this index")?;
                        cue.text = cue_text(value)?;
                    }
                }
                let url = format!("{}/versions", self.job_url(&args.job_id)?);
                let mut result = self.json(self.client.post(url).json(&tracks)).await?;
                self.links(&mut result);
                Ok(result)
            }
            "export_video" => {
                let args: Export = parse(args)?;
                let url = format!("{}/exports", self.job_url(&args.job_id)?);
                let payload = json!({
                    "mode":args.mode, "track":args.track, "title":args.title,
                    "segment":args.segment, "dub":args.dub, "keep_background":args.keep_background,
                    "cut_bottom_percent":args.cut_bottom_percent,
                });
                let mut result = self.json(self.client.post(url).json(&payload)).await?;
                self.links(&mut result);
                Ok(result)
            }
            _ => bail!("unknown OpenCreator tool"),
        }
    }

    async fn start(&self, args: Start) -> Result<Value> {
        ensure!(
            args.url.is_none() || args.media_path.is_none(),
            "provide one URL or local media file"
        );
        ensure!(
            args.url.is_some() || args.media_path.is_some() || args.caption_path.is_some(),
            "provide an input"
        );
        ensure!(
            !args.download_only || (args.url.is_some() && args.caption_path.is_none()),
            "download_only requires a URL without a caption file"
        );
        ensure!(
            args.download_option.is_none() || args.download_only,
            "download_option requires download_only"
        );
        let mut form = Form::new();
        if let Some(url) = args.url {
            form = form.text("input_url", media::normalize_video_url(&url)?);
        }
        if let Some(path) = args.media_path {
            form = form.part("video", self.part(&path, false).await?);
        }
        if let Some(path) = args.caption_path {
            form = form.part("captions", self.part(&path, true).await?);
        }
        if let Some(source) = args.source {
            form = form.text("source", source);
        }
        if let Some(target) = args.target {
            form = form.text("target", target);
        }
        if args.translation_agent {
            form = form.text("translation_agent", "true");
        }
        if let Some(glossary) = args.glossary {
            form = form.text("glossary", glossary);
        }
        form = form.text("download_only", args.download_only.to_string());
        if let Some(option) = args.download_option {
            form = form.text("download_option", option);
        }
        let mut result = self
            .json(
                self.client
                    .post(format!("{}/api/jobs", self.base))
                    .multipart(form),
            )
            .await?;
        self.links(&mut result);
        Ok(result)
    }

    async fn part(&self, relative: &Path, captions: bool) -> Result<Part> {
        let root = self
            .input_dir
            .as_ref()
            .context("local uploads require --input-dir")?;
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
            "input must be a relative path within --input-dir"
        );
        let path = fs::canonicalize(root.join(relative))
            .await
            .context("input file unavailable")?;
        ensure!(path.starts_with(root), "input must be within --input-dir");
        let metadata = fs::metadata(&path).await?;
        let limit = if captions {
            pipeline::CAPTIONS_LIMIT as u64
        } else {
            1024 * 1024 * 1024
        };
        ensure!(
            metadata.is_file() && (1..=limit).contains(&metadata.len()),
            "unsupported input file size"
        );
        if captions {
            ensure!(
                path.extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case("srt")
                        || suffix.eq_ignore_ascii_case("vtt")),
                "caption file must be SRT or WebVTT"
            );
        } else {
            ensure!(
                pipeline::video_extension(&path).is_some()
                    || media::audio_extension(&path).is_some(),
                "unsupported media extension"
            );
        }
        let file = fs::File::open(&path).await?;
        let name = path
            .file_name()
            .context("input file needs a name")?
            .to_string_lossy()
            .into_owned();
        Ok(Part::stream_with_length(
            reqwest::Body::wrap_stream(ReaderStream::new(file.take(metadata.len()))),
            metadata.len(),
        )
        .file_name(name))
    }

    fn job_url(&self, id: &str) -> Result<String> {
        let id = Uuid::parse_str(id).context("invalid job ID")?;
        Ok(format!("{}/api/jobs/{id}", self.base))
    }

    async fn tracks(&self, id: &str) -> Result<CueTracks> {
        let url = format!("{}/cues", self.job_url(id)?);
        parse(self.json(self.client.get(url)).await?)
    }

    async fn json(&self, request: RequestBuilder) -> Result<Value> {
        let mut response = request
            .send()
            .await
            .context("cannot contact the local OpenCreator service")?;
        let status = response.status();
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= MAX_MESSAGE,
                "OpenCreator response exceeded 8 MiB"
            );
            data.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
        if !status.is_success() {
            let details = value["error"].as_str().unwrap_or("request failed");
            bail!(
                "OpenCreator HTTP {status}: {}",
                details.chars().take(800).collect::<String>()
            );
        }
        ensure!(
            value.is_object(),
            "OpenCreator returned an invalid JSON result"
        );
        Ok(value)
    }

    fn links(&self, result: &mut Value) {
        if let Some(id) = result["id"].as_str() {
            result["job_url"] = json!(format!("{}/?job={id}", self.base));
        }
        if let Some(artifacts) = result["artifacts"].as_array_mut() {
            for artifact in artifacts {
                if let Some(path) = artifact["url"]
                    .as_str()
                    .filter(|path| path.starts_with("/api/jobs/"))
                {
                    artifact["download_url"] = json!(format!("{}{path}", self.base));
                }
            }
        }
    }
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T> {
    Ok(serde_json::from_value(value)?)
}

fn cue_text(value: String) -> Result<String> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 16_384,
        "cue text must contain 1–16384 bytes"
    );
    Ok(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    url: Option<String>,
    media_path: Option<PathBuf>,
    caption_path: Option<PathBuf>,
    source: Option<String>,
    target: Option<String>,
    #[serde(default)]
    translation_agent: bool,
    glossary: Option<String>,
    #[serde(default)]
    download_only: bool,
    download_option: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    job_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    job_id: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_page")]
    limit: usize,
}

fn default_page() -> usize {
    DEFAULT_PAGE
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    job_id: String,
    edits: Vec<Edit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    index: usize,
    source: Option<String>,
    translated: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    job_id: String,
    mode: String,
    track: Option<String>,
    title: Option<String>,
    segment: Option<crate::render::Segment>,
    cut_bottom_percent: Option<u8>,
    #[serde(default)]
    dub: bool,
    #[serde(default)]
    keep_background: bool,
}

fn tools() -> Vec<Value> {
    let field = || json!({"type":"string"});
    let job =
        || json!({"job_id":{"type":"string","description":"OpenCreator job or saved revision ID"}});
    let tool = |name: &str,
                description: &str,
                properties: Value,
                required: &[&str],
                read_only: bool| {
        json!({
            "name":name, "description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "annotations":{"readOnlyHint":read_only,"destructiveHint":false,"idempotentHint":read_only,"openWorldHint":matches!(name, "start_job" | "inspect_video")}
        })
    };
    vec![
        tool(
            "start_job",
            "Queue a download, transcription, or translation. Enable translation_agent for terminology, contextual drafting and AI review. To download a specific format, pass download_only and an option ID from inspect_video. Poll get_job for results. A local path is relative to the configured input directory.",
            json!({"url":field(),"media_path":field(),"caption_path":field(),"source":field(),"target":field(),"translation_agent":{"type":"boolean"},"glossary":{"type":"string","description":"Optional, one source = translation pair per line, with translation_agent enabled."},"download_only":{"type":"boolean"},"download_option":field()}),
            &[],
            false,
        ),
        tool(
            "inspect_video",
            "List available download formats for a single supported video link or share text.",
            json!({"url":field()}),
            &["url"],
            true,
        ),
        tool(
            "get_job",
            "Read progress, terminal status, or artifact URLs for a job.",
            job(),
            &["job_id"],
            true,
        ),
        tool(
            "get_cues",
            "Read a page of source and translated subtitle cues, preserving their timing and zero-based index.",
            json!({"job_id":field(),"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100}}),
            &["job_id"],
            true,
        ),
        tool(
            "save_revision",
            "Apply text corrections by zero-based cue index and save a new revision with the original timings.",
            json!({"job_id":field(), "edits":{"type":"array","minItems":1,"maxItems":1000,"items":{"type":"object","properties":{"index":{"type":"integer","minimum":0},"source":field(),"translated":field()},"required":["index"],"additionalProperties":false}}}),
            &["job_id", "edits"],
            false,
        ),
        tool(
            "export_video",
            "Queue a video export from the selected job or revision. Soft produces a selectable MKV subtitle track. Horizontal and vertical burn subtitles into MP4 and can export a segment. For hard captions at the bottom, set cut_bottom_percent to crop the picture and add a subtitle gradient. Enable dub for dubbed dialogue or keep_background to mix with separated background audio. Poll the returned job ID.",
            json!({"job_id":field(),"mode":{"type":"string","enum":["soft","horizontal","vertical"]},"track":{"type":"string","enum":["source","translated"]},"title":field(),
                "segment":{"type":"object","properties":{"start_ms":{"type":"integer","minimum":0},"end_ms":{"type":"integer","minimum":1}},"required":["start_ms","end_ms"],"additionalProperties":false},
                "cut_bottom_percent":{"type":"integer","minimum":1,"maximum":30},
                "dub":{"type":"boolean"},"keep_background":{"type":"boolean"}}),
            &["job_id", "mode"],
            false,
        ),
    ]
}
