use std::{
    borrow::Cow,
    collections::HashSet,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Client, RequestBuilder,
    multipart::{Form, Part},
};
use rmcp::{
    ErrorData, Json, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ProgressNotificationParam,
        ProtocolVersion, ServerCapabilities, ServerConfig,
    },
    schemars::{self, JsonSchema},
    service::{RequestContext, ServerInitializeError},
    tool, tool_handler, tool_router,
    transport::async_rw::AsyncRwTransport,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use tokio::{
    fs,
    io::{self, AsyncReadExt},
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    media,
    pipeline::{self, CueTracks},
    provider::{self, GlossaryTerm},
    review,
};

const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const MAX_WAIT_SECONDS: u16 = 300;
const POLL: Duration = Duration::from_millis(250);
// 2025-03-26 is left out because it requires JSON-RPC batches, which rmcp rejects.
const PROTOCOLS: &[ProtocolVersion] = &[
    ProtocolVersion::V_2024_11_05,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2026_07_28,
];
const INSTRUCTIONS: &str = "Three calls cover a subtitle job. 1) start_job with wait_s returns the finished status and how many cues look suspicious. 2) get_cues with only=\"flagged\" lists those cues as compact rows. 3) save_revision with edits, export and wait_s saves the corrections and exports the video in one call. When a status has terminal=false, call get_job with wait_s. Download results from the artifact download_url values.";

struct Service {
    base: String,
    client: Client,
    input_dir: Option<PathBuf>,
    tool_router: ToolRouter<Self>,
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
        tool_router: Service::tool_router(),
    };
    eprintln!("MCP on stdio, forwarding to {}", service.base);
    let transport =
        AsyncRwTransport::new_server(io::stdin(), io::stdout()).with_max_line_length(MAX_MESSAGE);
    match service.serve(transport).await {
        Ok(running) => {
            running.waiting().await?;
            Ok(())
        }
        Err(ServerInitializeError::ConnectionClosed(_)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn default_wait() -> u16 {
    45
}

fn default_poll_wait() -> u16 {
    30
}

fn default_page() -> usize {
    200
}

fn default_jobs() -> usize {
    10
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[schemars(inline)]
#[serde(rename_all = "snake_case")]
enum Layout {
    Horizontal,
    Vertical,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Start {
    /// Video link or share text from YouTube, Bilibili or Douyin. Use this or media_path.
    url: Option<String>,
    /// Video or audio file, relative to the configured input directory.
    media_path: Option<PathBuf>,
    /// SRT or WebVTT file, relative to the input directory. It replaces speech recognition, and on its own starts a subtitle-only job.
    caption_path: Option<PathBuf>,
    /// Language code of the original speech, such as en, zh or yue. Detected when omitted.
    source: Option<String>,
    /// Language name or code to translate into. Omit to keep the original language.
    target: Option<String>,
    /// Prepare terminology, draft with context and review the translation with the AI agent. Needs target.
    #[serde(default)]
    translation_agent: bool,
    /// Required renderings, one "source = translation" pair per line. Needs translation_agent.
    glossary: Option<String>,
    /// Only download the video. Needs url and no caption_path.
    #[serde(default)]
    download_only: bool,
    /// Format ID from inspect_video. Needs download_only.
    download_option: Option<String>,
    /// Set false to run speech recognition even when the platform offers captions.
    native_captions: Option<bool>,
    /// Add the subtitles to an MKV copy of the video as a selectable track.
    #[serde(default)]
    embed: bool,
    /// Burn the subtitles into a horizontal or vertical MP4.
    render: Option<Layout>,
    /// Title shown in a vertical render.
    title: Option<String>,
    /// Synthesize narration from the translated or source subtitles.
    #[serde(default)]
    dub: bool,
    /// Mix the narration with the separated background audio. Needs dub.
    #[serde(default)]
    keep_background: bool,
    /// Voice name of the configured speech provider.
    voice: Option<String>,
    /// Cut up to this many subtitle-guided highlight clips (1-20) from the video.
    clips: Option<usize>,
    /// Shortest highlight in seconds (15-180, default 90). Needs clips.
    min_clip_seconds: Option<u64>,
    /// Longest highlight in seconds (15-180, default 180). Needs clips.
    max_clip_seconds: Option<u64>,
    /// Seconds to wait for the job to finish before returning its current status (0-300).
    #[serde(default = "default_wait")]
    #[schemars(range(min = 0, max = 300))]
    wait_s: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Inspect {
    /// Video link or share text from YouTube, Bilibili or Douyin.
    url: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Poll {
    /// Job or revision ID returned by an earlier call.
    job_id: String,
    /// Seconds to wait for a terminal stage before returning the current status (0-300).
    #[serde(default = "default_poll_wait")]
    #[schemars(range(min = 0, max = 300))]
    wait_s: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Cancel {
    /// Job ID returned by start_job or export_video.
    job_id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
#[schemars(inline)]
#[serde(rename_all = "snake_case")]
enum Only {
    #[default]
    All,
    Flagged,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Page {
    /// Job or revision ID with subtitles.
    job_id: String,
    /// Zero-based cue index to start from.
    #[serde(default)]
    offset: usize,
    /// Maximum number of rows to return (1-500).
    #[serde(default = "default_page")]
    #[schemars(range(min = 1, max = 500))]
    limit: usize,
    /// all (default) returns every cue, flagged only cues with at least one flag.
    #[serde(default)]
    only: Only,
    /// Keep only cues whose source or translation contains this text, ignoring case.
    query: Option<String>,
    /// Required renderings, one "source = translation" pair per line. Cues that miss one get the term flag.
    glossary: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
struct Edit {
    /// Zero-based cue index from get_cues.
    index: usize,
    /// Replacement source text.
    source: Option<String>,
    /// Replacement translated text. A line break or ` ⏎ ` starts a new line.
    translated: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[schemars(inline)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Soft,
    Horizontal,
    Vertical,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[schemars(inline)]
#[serde(rename_all = "snake_case")]
enum Track {
    Source,
    Translated,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
struct Segment {
    start_ms: u64,
    end_ms: u64,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[schemars(inline)]
#[serde(deny_unknown_fields)]
struct ExportOptions {
    /// soft adds a selectable subtitle track to an MKV. horizontal and vertical burn the subtitles into an MP4.
    mode: Mode,
    /// Subtitle track to use. Defaults to translated when the job has one.
    track: Option<Track>,
    /// Title shown in a vertical render.
    title: Option<String>,
    /// Export only this time range. Needs an MP4 mode.
    segment: Option<Segment>,
    /// Crop this share of the picture height from the bottom to remove burned-in captions. Needs an MP4 mode.
    #[schemars(range(min = 1, max = 30))]
    cut_bottom_percent: Option<u8>,
    /// Replace the dialogue with narration synthesized from the subtitles.
    #[serde(default)]
    dub: bool,
    /// Dub and keep the separated background audio.
    #[serde(default)]
    keep_background: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Export {
    /// Job or revision ID with a video and subtitles.
    job_id: String,
    #[serde(flatten)]
    options: ExportOptions,
    /// Seconds to wait for the export to finish before returning its current status (0-300).
    #[serde(default = "default_wait")]
    #[schemars(range(min = 0, max = 300))]
    wait_s: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Revision {
    /// Job or revision ID to correct.
    job_id: String,
    /// Text replacements by cue index. Timings stay unchanged.
    #[schemars(length(min = 1, max = 1000))]
    edits: Vec<Edit>,
    /// Export the saved revision right away, with the same options as export_video.
    export: Option<ExportOptions>,
    /// Seconds to wait for that export to finish (0-300).
    #[serde(default = "default_wait")]
    #[schemars(range(min = 0, max = 300))]
    wait_s: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct History {
    /// Maximum number of jobs to list (1-50).
    #[serde(default = "default_jobs")]
    #[schemars(range(min = 1, max = 50))]
    limit: usize,
}

#[derive(Deserialize)]
struct RemoteJob {
    id: String,
    stage: String,
    error: Option<String>,
    #[serde(default)]
    artifacts: Vec<pipeline::Artifact>,
    parent_id: Option<String>,
}

#[derive(Deserialize)]
struct RemoteEntry {
    id: String,
    updated_ms: u64,
    artifacts: Vec<String>,
    parent_id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[schemars(inline)]
struct Artifact {
    name: String,
    download_url: String,
}

#[derive(Serialize, JsonSchema)]
#[schemars(inline)]
struct CueSummary {
    /// Number of subtitle cues.
    total: usize,
    /// Cues with at least one get_cues flag.
    flagged: usize,
}

#[derive(Serialize, JsonSchema)]
#[schemars(inline)]
struct JobStatus {
    id: String,
    /// queued, a working stage such as downloading, transcribing, translating or rendering, or a terminal stage: done, failed, cancelled.
    stage: String,
    /// False while the job is still running. Call get_job with wait_s to keep waiting.
    terminal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// The job or revision this one was derived from.
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    artifacts: Vec<Artifact>,
    /// Present once a finished job has subtitles.
    #[serde(skip_serializing_if = "Option::is_none")]
    cues: Option<CueSummary>,
}

#[derive(Serialize, JsonSchema)]
struct Saved {
    /// ID of the new revision. Use it as job_id for get_cues and export_video.
    revision_id: String,
    parent_id: String,
    /// Number of edits applied.
    applied: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    export: Option<JobStatus>,
}

fn text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn structured<T>(result: Result<T>) -> Result<Json<T>, String> {
    result.map(Json).map_err(text)
}

#[tool_router]
impl Service {
    #[tool(
        title = "Start a job",
        description = "Download, transcribe, translate, dub or render a video, or translate a subtitle file. Waits up to wait_s seconds and returns the job status. For a finished job, cues.flagged counts the translated cues that get_cues marks as suspicious. To download one exact format, pass download_only with a download_option from inspect_video.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn start_job(
        &self,
        Parameters(args): Parameters<Start>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<JobStatus>, String> {
        structured(self.start(args, &context).await)
    }

    #[tool(
        title = "Inspect a video link",
        description = "List the download formats of one supported video link or share text, as JSON.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn inspect_video(&self, Parameters(args): Parameters<Inspect>) -> Result<String, String> {
        self.inspect(&args.url).await.map_err(text)
    }

    #[tool(
        title = "Get job status",
        description = "Read a job's stage, error and artifact download URLs. Waits up to wait_s seconds for a terminal stage and reports each stage change as a progress notification. Cancelling the request only stops the wait.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_job(
        &self,
        Parameters(args): Parameters<Poll>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<JobStatus>, String> {
        structured(self.wait(&args.job_id, args.wait_s, &[], &context).await)
    }

    #[tool(
        title = "Read subtitle cues",
        description = "Read subtitle cues as compact text. The first line is `cues <first>-<last>/<total> next_offset=<n|none> flagged=<k>`. Each following row is tab-separated: index, start_ms, duration_ms, source, translated, flags. A line break inside cue text is shown as ` ⏎ `. Flags: empty, same (identical to the source), script (source-script letters left in the translation), fast (over 20 characters per second), long (over two 42-column lines), dup (repeats the previous translation), term (a glossary rendering is missing).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_cues(&self, Parameters(args): Parameters<Page>) -> Result<String, String> {
        self.cues(args).await.map_err(text)
    }

    #[tool(
        title = "Save subtitle corrections",
        description = "Apply text corrections by cue index and save them as a new revision with the original timings. Pass export to render that revision in the same call.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn save_revision(
        &self,
        Parameters(args): Parameters<Revision>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Saved>, String> {
        structured(self.revise(args, &context).await)
    }

    #[tool(
        title = "Export a video",
        description = "Export a video from a job or revision and wait up to wait_s seconds for it. Soft produces an MKV with a selectable subtitle track. Horizontal and vertical burn the subtitles into an MP4.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn export_video(
        &self,
        Parameters(args): Parameters<Export>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<JobStatus>, String> {
        structured(
            self.export(&args.job_id, &args.options, args.wait_s, &context)
                .await,
        )
    }

    #[tool(
        title = "Cancel a job",
        description = "Stop a queued or running job and discard its partial work. Finished jobs are left unchanged.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn cancel_job(
        &self,
        Parameters(args): Parameters<Cancel>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<JobStatus>, String> {
        structured(self.cancel(&args.job_id, &context).await)
    }

    #[tool(
        title = "List recent jobs",
        description = "List the most recently finished jobs and revisions, newest first. The first line is `jobs <shown>`. Each following row is tab-separated: id, age_s, parent_id or -, artifact names.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_jobs(&self, Parameters(args): Parameters<History>) -> Result<String, String> {
        self.history(args.limit).await.map_err(text)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Service {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("opencreator", env!("CARGO_PKG_VERSION"))
                    .with_title("OpenCreator"),
            )
            .with_instructions(INSTRUCTIONS)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(PROTOCOLS)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = self
            .tool_router
            .get(&request.name)
            .map_or(Cow::Borrowed("unknown tool"), |tool| tool.name.clone());
        let started = Instant::now();
        let result = self
            .tool_router
            .call(ToolCallContext::new(self, request, context))
            .await;
        let outcome = match &result {
            Ok(CallToolResponse::Complete(reply)) if reply.is_error == Some(true) => "tool error",
            Ok(_) => "ok",
            Err(_) => "protocol error",
        };
        eprintln!(
            "MCP {name}: {outcome} in {} ms",
            started.elapsed().as_millis()
        );
        result
    }
}

impl Service {
    async fn start(&self, args: Start, context: &RequestContext<RoleServer>) -> Result<JobStatus> {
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
        ensure!(
            args.clips.is_some()
                || (args.min_clip_seconds.is_none() && args.max_clip_seconds.is_none()),
            "clip durations require clips"
        );
        wait_limit(args.wait_s)?;
        let glossary = provider::parse_glossary(args.glossary.as_deref().unwrap_or_default())?;
        let mut form = Form::new().text("download_only", args.download_only.to_string());
        if let Some(url) = args.url {
            form = form.text("input_url", media::normalize_video_url(&url)?);
        }
        if let Some(path) = args.media_path {
            form = form.part("video", self.part(&path, false).await?);
        }
        if let Some(path) = args.caption_path {
            form = form.part("captions", self.part(&path, true).await?);
        }
        let layout = args.render.map(|layout| match layout {
            Layout::Horizontal => "horizontal".to_owned(),
            Layout::Vertical => "vertical".to_owned(),
        });
        for (name, value) in [
            ("source", args.source),
            ("target", args.target),
            ("glossary", args.glossary),
            ("download_option", args.download_option),
            ("render", layout),
            ("title", args.title),
            ("voice", args.voice),
            (
                "native_captions",
                args.native_captions.map(|on| on.to_string()),
            ),
            ("clips", args.clips.map(|count| count.to_string())),
            (
                "min_clip_seconds",
                args.min_clip_seconds.map(|seconds| seconds.to_string()),
            ),
            (
                "max_clip_seconds",
                args.max_clip_seconds.map(|seconds| seconds.to_string()),
            ),
        ] {
            if let Some(value) = value {
                form = form.text(name, value);
            }
        }
        for (name, enabled) in [
            ("translation_agent", args.translation_agent),
            ("embed", args.embed),
            ("dub", args.dub),
            ("keep_background", args.keep_background),
        ] {
            if enabled {
                form = form.text(name, "true");
            }
        }
        let request = self
            .client
            .post(format!("{}/api/jobs", self.base))
            .multipart(form);
        let queued: RemoteJob = self.json(request).await?;
        self.wait(&queued.id, args.wait_s, &glossary, context).await
    }

    async fn inspect(&self, url: &str) -> Result<String> {
        let url = media::normalize_video_url(url)?;
        let request = self
            .client
            .post(format!("{}/api/downloads/probe", self.base))
            .json(&json!({ "url": url }));
        let found: Map<String, Value> = self.json(request).await?;
        Ok(serde_json::to_string(&found)?)
    }

    /// Polls until the job is terminal, the wait runs out or the client cancels the request.
    async fn wait(
        &self,
        id: &str,
        wait_s: u16,
        glossary: &[GlossaryTerm],
        context: &RequestContext<RoleServer>,
    ) -> Result<JobStatus> {
        wait_limit(wait_s)?;
        let url = self.job_url(id)?;
        let deadline = Instant::now() + Duration::from_secs(wait_s.into());
        let token = context.meta.get_progress_token();
        let mut stage = String::new();
        let mut changes = 0.0;
        loop {
            let job: RemoteJob = self.json(self.client.get(&url)).await?;
            if job.stage != stage {
                stage.clone_from(&job.stage);
                if let Some(token) = &token {
                    changes += 1.0;
                    let progress = ProgressNotificationParam::new(token.clone(), changes)
                        .with_message(stage.as_str());
                    let _ = context.peer.notify_progress(progress).await;
                }
            }
            if terminal(&job.stage) || Instant::now() >= deadline {
                return self.status(job, glossary).await;
            }
            tokio::select! {
                _ = context.ct.cancelled() => {
                    eprintln!("MCP request cancelled: stopped waiting for job {id}, which keeps running");
                    return self.status(job, glossary).await;
                }
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }

    async fn status(&self, job: RemoteJob, glossary: &[GlossaryTerm]) -> Result<JobStatus> {
        let subtitled = job.artifacts.iter().any(|item| item.name == "source.srt");
        let cues = if job.stage == "done" && subtitled {
            let tracks = self.tracks(&job.id).await?;
            let flagged = flag(&tracks, glossary);
            Some(CueSummary {
                total: tracks.source.len(),
                flagged: flagged.iter().filter(|flags| !flags.is_empty()).count(),
            })
        } else {
            None
        };
        Ok(JobStatus {
            terminal: terminal(&job.stage),
            artifacts: job
                .artifacts
                .into_iter()
                .map(|item| Artifact {
                    download_url: format!("{}{}", self.base, item.url),
                    name: item.name,
                })
                .collect(),
            id: job.id,
            stage: job.stage,
            error: job.error,
            parent_id: job.parent_id,
            cues,
        })
    }

    async fn cues(&self, args: Page) -> Result<String> {
        ensure!((1..=500).contains(&args.limit), "limit must be 1–500");
        let glossary = provider::parse_glossary(args.glossary.as_deref().unwrap_or_default())?;
        let tracks = self.tracks(&args.job_id).await?;
        let flagged = flag(&tracks, &glossary);
        let query = args.query.map(|query| query.to_lowercase());
        let translated = |index: usize| {
            tracks
                .translated
                .as_ref()
                .and_then(|cues| cues.get(index))
                .map_or("", |cue| cue.text.as_str())
        };
        let mut matches = (args.offset..tracks.source.len()).filter(|&index| {
            (matches!(args.only, Only::All) || !flagged[index].is_empty())
                && query.as_ref().is_none_or(|query| {
                    tracks.source[index].text.to_lowercase().contains(query)
                        || translated(index).to_lowercase().contains(query)
                })
        });
        let page: Vec<usize> = matches.by_ref().take(args.limit).collect();
        let range = match (page.first(), page.last()) {
            (Some(first), Some(last)) => format!("{first}-{last}"),
            _ => "none".to_owned(),
        };
        let next = match (matches.next(), page.last()) {
            (Some(_), Some(last)) => (last + 1).to_string(),
            _ => "none".to_owned(),
        };
        let mut output = format!(
            "cues {range}/{} next_offset={next} flagged={}",
            tracks.source.len(),
            flagged.iter().filter(|flags| !flags.is_empty()).count()
        );
        for index in page {
            let cue = &tracks.source[index];
            output.push_str(&format!(
                "\n{index}\t{}\t{}\t{}\t{}\t{}",
                cue.start_ms,
                cue.end_ms.saturating_sub(cue.start_ms),
                cell(&cue.text),
                cell(translated(index)),
                flagged[index].join(",")
            ));
        }
        Ok(output)
    }

    async fn revise(&self, args: Revision, context: &RequestContext<RoleServer>) -> Result<Saved> {
        ensure!(
            !args.edits.is_empty() && args.edits.len() <= 1000,
            "provide 1–1000 edits"
        );
        wait_limit(args.wait_s)?;
        let applied = args.edits.len();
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
        let revision: RemoteJob = self.json(self.client.post(url).json(&tracks)).await?;
        let export = match &args.export {
            Some(options) => Some(
                self.export(&revision.id, options, args.wait_s, context)
                    .await
                    .with_context(|| {
                        format!("revision {} was saved, but its export failed", revision.id)
                    })?,
            ),
            None => None,
        };
        Ok(Saved {
            revision_id: revision.id,
            parent_id: args.job_id,
            applied,
            export,
        })
    }

    async fn export(
        &self,
        id: &str,
        options: &ExportOptions,
        wait_s: u16,
        context: &RequestContext<RoleServer>,
    ) -> Result<JobStatus> {
        wait_limit(wait_s)?;
        let url = format!("{}/exports", self.job_url(id)?);
        let queued: RemoteJob = self.json(self.client.post(url).json(options)).await?;
        self.wait(&queued.id, wait_s, &[], context).await
    }

    async fn cancel(&self, id: &str, context: &RequestContext<RoleServer>) -> Result<JobStatus> {
        let _: RemoteJob = self.json(self.client.delete(self.job_url(id)?)).await?;
        self.wait(id, 5, &[], context).await
    }

    async fn history(&self, limit: usize) -> Result<String> {
        ensure!((1..=50).contains(&limit), "limit must be 1–50");
        let request = self.client.get(format!("{}/api/jobs", self.base));
        let mut jobs: Vec<RemoteEntry> = self.json(request).await?;
        jobs.truncate(limit);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let mut output = format!("jobs {}", jobs.len());
        for job in jobs {
            output.push_str(&format!(
                "\n{}\t{}\t{}\t{}",
                job.id,
                now.saturating_sub(job.updated_ms) / 1000,
                job.parent_id.as_deref().unwrap_or("-"),
                job.artifacts.join(",")
            ));
        }
        Ok(output)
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
        self.json(self.client.get(url)).await
    }

    async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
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
        if !status.is_success() {
            let value: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
            let details = value["error"].as_str().unwrap_or("request failed");
            bail!(
                "OpenCreator HTTP {status}: {}",
                details.chars().take(800).collect::<String>()
            );
        }
        serde_json::from_slice(&data).context("OpenCreator returned an invalid JSON result")
    }
}

fn wait_limit(wait_s: u16) -> Result<()> {
    ensure!(wait_s <= MAX_WAIT_SECONDS, "wait_s must be 0–300");
    Ok(())
}

fn terminal(stage: &str) -> bool {
    matches!(stage, "done" | "failed" | "cancelled")
}

fn flag(tracks: &CueTracks, glossary: &[GlossaryTerm]) -> Vec<Vec<&'static str>> {
    let mut flagged = tracks
        .translated
        .as_ref()
        .map(|translated| review::flag_tracks(&tracks.source, translated, glossary))
        .unwrap_or_default();
    flagged.resize(tracks.source.len(), Vec::new());
    flagged
}

fn cell(text: &str) -> String {
    text.lines()
        .map(|line| line.replace('\t', " "))
        .collect::<Vec<_>>()
        .join(" ⏎ ")
}

/// Accepts the ` ⏎ ` line-break marker that get_cues prints, so rows can be sent back as edits.
fn cue_text(value: String) -> Result<String> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 16_384,
        "cue text must contain 1–16384 bytes"
    );
    Ok(value
        .split('⏎')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n"))
}
