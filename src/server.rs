use std::{
    cmp::Reverse,
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path as RoutePath, State, multipart::Field},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpListener,
    sync::Semaphore,
};
use tokio_util::{io::ReaderStream, sync::CancellationToken};
use uuid::Uuid;

use crate::{
    background_cache::{BackgroundCache, DIRECTORY_MARKER, DIRECTORY_PREFIX},
    clips, dubbing, media,
    pipeline::{self, Artifact, CaptionSource, CueTracks, Input, Request, Stage, Timings},
    provider::Provider,
    render::Layout,
    settings, waveform, workspace,
};

const VIDEO_LIMIT: usize = 1024 * 1024 * 1024;
const FIELD_LIMIT: usize = 4096;
const PROBE_TTL: Duration = Duration::from_secs(120);
const PROBE_LIMIT: usize = 32;
const WORKFLOW_LIMIT: usize = VIDEO_LIMIT + pipeline::CAPTIONS_LIMIT + 64 * 1024;

#[derive(Clone)]
struct App {
    data: PathBuf,
    provider: Arc<Mutex<VersionedProvider>>,
    jobs: Arc<Mutex<HashMap<Uuid, Arc<Job>>>>,
    probes: Arc<Mutex<HashMap<String, CachedProbe>>>,
    capacity: Arc<Semaphore>,
    background_cache: Arc<BackgroundCache>,
    shutting_down: CancellationToken,
}

struct VersionedProvider {
    revision: u64,
    value: Provider,
}

struct CachedProbe {
    created: Instant,
    data: Arc<media::DownloadProbe>,
}

struct Job {
    status: Mutex<JobStatus>,
    cancel: CancellationToken,
}

#[derive(Clone, Deserialize, Serialize)]
struct JobStatus {
    id: String,
    stage: Stage,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timings_ms: Option<Timings>,
    artifacts: Vec<Artifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
}

impl Job {
    fn snapshot(&self) -> JobStatus {
        self.status.lock().unwrap().clone()
    }

    fn stage(&self, stage: Stage) {
        self.status.lock().unwrap().stage = stage;
    }
}

impl App {
    fn active_job(&self, id: Uuid) -> Option<Arc<Job>> {
        self.jobs.lock().unwrap().get(&id).cloned()
    }

    fn slot(&self) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
        self.capacity.clone().try_acquire_owned().map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "all job slots are busy".into(),
            )
        })
    }

    fn provider(&self) -> anyhow::Result<Provider> {
        let revision = settings::revision();
        let mut provider = self.provider.lock().unwrap();
        if provider.revision != revision {
            *provider = VersionedProvider {
                revision,
                value: Provider::from_env()?,
            };
        }
        Ok(provider.value.clone())
    }

    async fn begin_job(
        &self,
        id: Uuid,
        parent: Option<Uuid>,
        work: &Path,
    ) -> anyhow::Result<Arc<Job>> {
        let status = JobStatus {
            id: id.to_string(),
            stage: Stage::Queued,
            error: None,
            timings_ms: None,
            artifacts: Vec::new(),
            parent_id: parent.as_ref().map(Uuid::to_string),
        };
        let mut pending = fs::File::create(work.join("pending.json")).await?;
        pending.write_all(&serde_json::to_vec(&status)?).await?;
        pending.sync_all().await.context("save pending job")?;
        let job = Arc::new(Job {
            status: Mutex::new(status),
            cancel: self.shutting_down.child_token(),
        });
        self.jobs.lock().unwrap().insert(id, job.clone());
        Ok(job)
    }

    async fn run_scheduled(self, id: Uuid, request: Request) -> anyhow::Result<()> {
        let working = tempfile::Builder::new()
            .prefix("scheduled-")
            .tempdir_in(&self.data)?;
        let job = self.begin_job(id, None, working.path()).await?;
        let permit = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => {
                self.finish_unsuccessful(id, &job, None).await;
                anyhow::bail!("scheduled job was cancelled while waiting");
            }
            permit = self.capacity.clone().acquire_owned() => permit?,
        };
        self.run_job(id, job, request, working, permit).await
    }

    async fn run_job(
        &self,
        id: Uuid,
        job: Arc<Job>,
        request: Request,
        working: tempfile::TempDir,
        _permit: tokio::sync::OwnedSemaphorePermit,
    ) -> anyhow::Result<()> {
        let result = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => None,
            result = async {
                let provider = request.uses_provider().then(|| self.provider()).transpose()?;
                pipeline::run(request, provider.as_ref(), working.path(), |stage| job.stage(stage)).await
            } => Some(result),
        };
        let result = match result {
            Some(Ok(outcome)) if !job.cancel.is_cancelled() => {
                let parent = job
                    .snapshot()
                    .parent_id
                    .as_deref()
                    .and_then(|value| Uuid::parse_str(value).ok());
                let status = completed(id, parent, outcome.artifacts, outcome.timings_ms);
                publish_status(working.path().join("outputs"), &self.data, id, &status)
                    .await
                    .map(|()| status)
            }
            Some(Err(error)) => Err(error),
            _ => {
                self.finish_unsuccessful(id, &job, None).await;
                anyhow::bail!("job was cancelled");
            }
        };

        match result {
            Ok(status) => {
                *job.status.lock().unwrap() = status;
                self.jobs.lock().unwrap().remove(&id);
                Ok(())
            }
            Err(error) => {
                self.finish_unsuccessful(id, &job, Some(format!("{error:#}")))
                    .await;
                Err(error)
            }
        }
    }

    async fn finish_unsuccessful(&self, id: Uuid, job: &Job, error: Option<String>) {
        let status = {
            let mut status = job.status.lock().unwrap();
            status.stage = if error.is_some() {
                Stage::Failed
            } else {
                Stage::Cancelled
            };
            status.error = error;
            status.clone()
        };
        let staging = tempfile::Builder::new()
            .prefix("terminal-")
            .tempdir_in(&self.data);
        match staging {
            Ok(staging) => {
                if let Err(error) =
                    publish_status(staging.path().to_path_buf(), &self.data, id, &status).await
                {
                    eprintln!("Could not save terminal job {id}: {error:#}");
                } else {
                    self.jobs.lock().unwrap().remove(&id);
                }
            }
            Err(error) => eprintln!("Could not stage terminal job {id}: {error}"),
        }
    }

    fn cached_probe(&self, url: &str) -> Option<Arc<media::DownloadProbe>> {
        self.probes
            .lock()
            .unwrap()
            .get(url)
            .filter(|probe| probe.created.elapsed() <= PROBE_TTL)
            .map(|probe| probe.data.clone())
    }

    fn save_probe(&self, url: String, data: Arc<media::DownloadProbe>) {
        let mut probes = self.probes.lock().unwrap();
        probes.retain(|_, entry| entry.created.elapsed() <= PROBE_TTL);
        if probes.len() >= PROBE_LIMIT
            && let Some(oldest) = probes
                .iter()
                .min_by_key(|(_, entry)| entry.created)
                .map(|(key, _)| key.clone())
        {
            probes.remove(&oldest);
        }
        probes.insert(
            url,
            CachedProbe {
                created: Instant::now(),
                data,
            },
        );
    }

    async fn job_status(&self, id: Uuid) -> Result<JobStatus, ApiError> {
        if let Some(job) = self.active_job(id) {
            return Ok(job.snapshot());
        }
        let status_file = self.data.join(id.to_string()).join("status.json");
        let data = match fs::read(status_file).await {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(ApiError::missing());
            }
            Err(error) => return Err(ApiError::internal(error)),
        };
        serde_json::from_slice(&data).map_err(ApiError::internal)
    }
}

pub async fn serve(bind: SocketAddr, data: PathBuf, concurrency: usize) -> anyhow::Result<()> {
    serve_with_ready(bind, data, concurrency, |_| {}).await
}

pub(crate) async fn serve_with_ready(
    bind: SocketAddr,
    data: PathBuf,
    concurrency: usize,
    ready: impl FnOnce(SocketAddr),
) -> anyhow::Result<()> {
    serve_until(bind, data, concurrency, ready, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

pub(crate) async fn serve_until(
    bind: SocketAddr,
    data: PathBuf,
    concurrency: usize,
    ready: impl FnOnce(SocketAddr),
    stop: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    ensure!(
        (1..=64).contains(&concurrency),
        "jobs must be between 1 and 64"
    );
    fs::create_dir_all(&data)
        .await
        .context("create service data directory")?;
    let listener = TcpListener::bind(bind).await.context("bind web server")?;
    let actual_bind = listener.local_addr()?;
    let data = fs::canonicalize(data).await?;
    let data_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join(".service.lock"))
        .context("open service data lock")?;
    data_lock
        .try_lock()
        .context("service data directory is already in use")?;
    recover_interrupted_jobs(&data).await?;
    settings::initialize(&data)?;
    let app = App {
        background_cache: Arc::new(BackgroundCache::new(&data)?),
        data,
        provider: Arc::new(Mutex::new(VersionedProvider {
            revision: settings::revision(),
            value: Provider::from_env()?,
        })),
        jobs: Arc::new(Mutex::new(HashMap::new())),
        probes: Arc::new(Mutex::new(HashMap::new())),
        capacity: Arc::new(Semaphore::new(concurrency)),
        shutting_down: CancellationToken::new(),
    };
    let shutdown = app.shutting_down.clone();
    let capacity = app.capacity.clone();
    let workspace = workspace::routes(app.data.clone())?;
    let task_app = app.clone();
    let run: crate::schedules::JobRunner =
        Arc::new(move |id, request| Box::pin(task_app.clone().run_scheduled(id, request)));
    let schedules = crate::schedules::routes(app.data.clone(), shutdown.clone(), run).await?;
    let agent = crate::agent::routes(app.data.clone())?;
    let extensions = crate::extensions::routes(app.data.clone(), actual_bind)?;
    let router = Router::new()
        .route("/", get(|| async { crate::ui::studio("/") }))
        .route("/_studio/{tool}", get(crate::ui::panel))
        .route(
            "/studio.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/studio.js"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/app.js"),
                )
            }),
        )
        .route(
            "/styles.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_bytes!("../web/styles.css"),
                )
            }),
        )
        .route(
            "/languages.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/languages.js"),
                )
            }),
        )
        .route(
            "/media-controls.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/media-controls.js"),
                )
            }),
        )
        .route(
            "/editor.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/editor.js"),
                )
            }),
        )
        .route(
            "/editor.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_bytes!("../web/editor.css"),
                )
            }),
        )
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/api/jobs",
            get(job_history)
                .post(submit)
                .layer(DefaultBodyLimit::max(WORKFLOW_LIMIT)),
        )
        .route("/api/jobs/{id}", get(status).delete(cancel))
        .route("/api/jobs/{id}/artifacts/{name}", get(artifact))
        .route("/api/jobs/{id}/cues", get(cues))
        .route("/api/jobs/{id}/waveform", get(waveform))
        .route(
            "/api/jobs/{id}/exports",
            axum::routing::post(export_video).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/jobs/{id}/versions",
            axum::routing::post(save_version).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/downloads/probe",
            axum::routing::post(probe).layer(DefaultBodyLimit::max(FIELD_LIMIT)),
        )
        .route(
            "/api/tts",
            axum::routing::post(speak).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .with_state(app)
        .merge(workspace)
        .merge(schedules)
        .merge(agent)
        .merge(extensions)
        .merge(settings::routes(actual_bind));

    eprintln!("Listening on http://{actual_bind}");
    ready(actual_bind);
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            stop.await;
            shutdown.cancel();
        })
        .await?;
    // Detached jobs drop their work directories before the runtime exits.
    let _ = capacity.acquire_many(concurrency as u32).await;
    Ok(())
}

pub(crate) fn asset(content_type: &'static str, bytes: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'self'; media-src 'self' blob:; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes,
    ).into_response()
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn input(error: impl std::fmt::Display) -> Self {
        Self(StatusCode::BAD_REQUEST, error.to_string())
    }

    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "job or artifact not found".into())
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("Service error: {error}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not access job storage".into(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error": self.1}))).into_response()
    }
}

fn reject_cross_site(headers: &HeaderMap) -> Result<(), ApiError> {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|value| value == "cross-site")
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "cross-site requests are disabled".into(),
        ));
    }
    Ok(())
}

async fn submit(
    State(app): State<App>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    reject_cross_site(&headers)?;
    let permit = app.slot()?;
    let working = tempfile::Builder::new()
        .prefix("work-")
        .tempdir_in(&app.data)
        .map_err(ApiError::internal)?;

    let mut video = None;
    let mut input_url = None;
    let mut captions = None;
    let mut source = None;
    let mut target = None;
    let mut translation_agent = None;
    let mut glossary = None;
    let mut embed = None;
    let mut download_only = None;
    let mut download_option = None;
    let mut native_captions = None;
    let mut dub = None;
    let mut keep_background = None;
    let mut voice = None;
    let mut layout = None;
    let mut title = None;
    let mut clip_count = None;
    let mut min_clip_seconds = None;
    let mut max_clip_seconds = None;
    while let Some(field) = multipart.next_field().await.map_err(ApiError::input)? {
        match field.name() {
            Some("video") if video.is_none() => {
                let name = field.file_name().unwrap_or_default();
                let extension = pipeline::video_extension(Path::new(name))
                    .or_else(|| media::audio_extension(Path::new(name)))
                    .ok_or_else(|| ApiError::input("unsupported video or audio extension"))?;
                let path = working.path().join(format!("upload.{extension}"));
                save_field(field, &path, VIDEO_LIMIT).await?;
                video = Some(path);
            }
            Some("captions") if captions.is_none() => {
                let path = working.path().join("upload.captions");
                save_field(field, &path, pipeline::CAPTIONS_LIMIT).await?;
                captions = Some(path);
            }
            Some("input_url") if input_url.is_none() => input_url = Some(read_field(field).await?),
            Some("source") if source.is_none() => source = Some(read_field(field).await?),
            Some("target") if target.is_none() => target = Some(read_field(field).await?),
            Some("translation_agent") if translation_agent.is_none() => {
                translation_agent = Some(read_flag(field).await?)
            }
            Some("glossary") if glossary.is_none() => glossary = Some(read_field(field).await?),
            Some("embed") if embed.is_none() => embed = Some(read_flag(field).await?),
            Some("download_only") if download_only.is_none() => {
                download_only = Some(read_flag(field).await?)
            }
            Some("download_option") if download_option.is_none() => {
                download_option = Some(read_field(field).await?)
            }
            Some("native_captions") if native_captions.is_none() => {
                native_captions = Some(read_flag(field).await?)
            }
            Some("dub") if dub.is_none() => dub = Some(read_flag(field).await?),
            Some("keep_background") if keep_background.is_none() => {
                keep_background = Some(read_flag(field).await?)
            }
            Some("voice") if voice.is_none() => voice = Some(read_field(field).await?),
            Some("title") if title.is_none() => title = Some(read_field(field).await?),
            Some("clips") if clip_count.is_none() => clip_count = Some(read_number(field).await?),
            Some("min_clip_seconds") if min_clip_seconds.is_none() => {
                min_clip_seconds = Some(read_number(field).await?)
            }
            Some("max_clip_seconds") if max_clip_seconds.is_none() => {
                max_clip_seconds = Some(read_number(field).await?)
            }
            Some("render") if layout.is_none() => {
                layout = Some(match read_field(field).await?.as_str() {
                    "horizontal" => Layout::Horizontal,
                    "vertical" => Layout::Vertical,
                    _ => {
                        return Err(ApiError::input(
                            "render layout must be horizontal or vertical",
                        ));
                    }
                });
            }
            _ => return Err(ApiError::input("unexpected or duplicate form field")),
        }
    }
    let input = match (video, input_url.filter(|url| !url.is_empty())) {
        (Some(path), None) => Input::Local {
            path,
            publish: true,
        },
        (None, Some(url)) => Input::Remote(url),
        (None, None) if captions.is_some() => Input::CaptionsOnly,
        _ => {
            return Err(ApiError::input(
                "provide a video or audio upload, a supported video link or a subtitle file",
            ));
        }
    };
    let mut request = Request::new(input);
    request.captions = captions;
    request.source = source.filter(|value| !value.is_empty());
    request.target = target.filter(|value| !value.is_empty());
    request.translation_agent = translation_agent.unwrap_or(false);
    request.glossary = crate::provider::parse_glossary(glossary.as_deref().unwrap_or_default())
        .map_err(ApiError::input)?;
    request.embed = embed.unwrap_or(false);
    request.download_only = download_only.unwrap_or(false);
    request.download_option = download_option.filter(|value| !value.is_empty());
    request.caption_source = if native_captions.unwrap_or(true) {
        CaptionSource::Auto
    } else {
        CaptionSource::Whisper
    };
    request.dub = dub.unwrap_or(false);
    request.keep_background = keep_background.unwrap_or(false);
    request.voice = voice.filter(|value| !value.is_empty());
    request.layout = layout;
    request.title = title.filter(|value| !value.is_empty());
    request.clips = clip_count.map(|count| clips::Options {
        count,
        min_seconds: min_clip_seconds.unwrap_or(90),
        max_seconds: max_clip_seconds.unwrap_or(180),
    });
    request.validate().map_err(ApiError::input)?;
    if request.download_option.is_some()
        && let Input::Remote(url) = &request.input
    {
        let normalized = media::normalize_video_url(url).map_err(ApiError::input)?;
        request.download_probe = app.cached_probe(&normalized);
    }

    let id = Uuid::new_v4();
    let job = app
        .begin_job(id, None, working.path())
        .await
        .map_err(ApiError::internal)?;
    let status = job.snapshot();
    tokio::spawn(async move {
        let _ = app.run_job(id, job, request, working, permit).await;
    });

    Ok((StatusCode::ACCEPTED, Json(status)))
}

fn completed(
    id: Uuid,
    parent_id: Option<Uuid>,
    mut artifacts: Vec<Artifact>,
    timings: Timings,
) -> JobStatus {
    for item in &mut artifacts {
        item.url = format!("/api/jobs/{id}/artifacts/{}", item.name);
    }
    JobStatus {
        id: id.to_string(),
        stage: Stage::Done,
        error: None,
        timings_ms: Some(timings),
        artifacts,
        parent_id: parent_id.map(|id| id.to_string()),
    }
}

#[derive(Deserialize)]
struct ProbeRequest {
    url: String,
}

async fn probe(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<ProbeRequest>,
) -> Result<Response, ApiError> {
    reject_cross_site(&headers)?;
    let key = media::normalize_video_url(&request.url).map_err(ApiError::input)?;
    if let Some(probe) = app.cached_probe(&key) {
        return Ok(Json(probe.as_ref()).into_response());
    }
    let _permit = app.slot()?;
    let probe = match media::probe(&key).await {
        Ok(probe) => Arc::new(probe),
        Err(error) => {
            if let Some(issue) = error.downcast_ref::<media::DownloadIssue>() {
                let status = match issue.code {
                    "session_required" | "platform_denied" => StatusCode::FORBIDDEN,
                    "rate_limited" => StatusCode::TOO_MANY_REQUESTS,
                    "video_unavailable" => StatusCode::NOT_FOUND,
                    "timeout" => StatusCode::GATEWAY_TIMEOUT,
                    "missing_tool"
                    | "runtime_unavailable"
                    | "cookie_file_invalid"
                    | "browser_dependency" => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::BAD_GATEWAY,
                };
                return Ok((
                    status,
                    Json(serde_json::json!({
                        "code": issue.code, "error": issue.to_string()
                    })),
                )
                    .into_response());
            }
            return Err(ApiError::input(error));
        }
    };
    app.save_probe(key, probe.clone());
    Ok(Json(probe.as_ref()).into_response())
}

#[derive(Deserialize)]
struct SpeakRequest {
    text: String,
    voice: Option<String>,
    speed: Option<f32>,
    instructions: Option<String>,
}

async fn speak(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<SpeakRequest>,
) -> Result<impl IntoResponse, ApiError> {
    reject_cross_site(&headers)?;
    let _permit = app.slot()?;
    let started = Instant::now();
    let working = tempfile::tempdir_in(&app.data).map_err(ApiError::internal)?;
    let output = working.path().join("outputs");
    fs::create_dir(&output).await.map_err(ApiError::internal)?;
    dubbing::speak(
        &request.text,
        request.voice.as_deref(),
        request.speed,
        request.instructions.as_deref(),
        &output.join("narration.mp3"),
    )
    .await
    .map_err(ApiError::input)?;
    let id = Uuid::new_v4();
    let status = completed(
        id,
        None,
        vec![pipeline::artifact("narration.mp3")],
        Timings::finished(started),
    );
    publish_job(working.path(), &app.data, id, &status)
        .await
        .map_err(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(status)))
}

async fn cues(
    State(app): State<App>,
    RoutePath(id): RoutePath<String>,
) -> Result<Json<CueTracks>, ApiError> {
    let id = parse_id(&id)?;
    let status = app.job_status(id).await?;
    if !status
        .artifacts
        .iter()
        .any(|item| item.name == "source.srt")
    {
        return Err(ApiError::missing());
    }
    let dir = app.data.join(id.to_string());
    let source = pipeline::read_captions(&dir.join("source.srt"))
        .await
        .map_err(ApiError::internal)?;
    let translated = if status
        .artifacts
        .iter()
        .any(|item| item.name == "translated.srt")
    {
        Some(
            pipeline::read_captions(&dir.join("translated.srt"))
                .await
                .map_err(ApiError::internal)?,
        )
    } else {
        None
    };
    Ok(Json(CueTracks { source, translated }))
}

async fn waveform(
    State(app): State<App>,
    RoutePath(id): RoutePath<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let status = app.job_status(id).await?;
    let video = status
        .artifacts
        .iter()
        .find(|item| item.name.starts_with("video.") || item.name.starts_with("audio."))
        .ok_or_else(ApiError::missing)?;
    let dir = app.data.join(id.to_string());
    let cache = dir.join("waveform-cache.json");
    let data = if let Ok(data) = fs::read(&cache).await {
        data
    } else {
        let _permit = app.slot()?;
        let waveform = waveform::analyze(&dir.join(&video.name))
            .await
            .map_err(ApiError::input)?;
        let data = serde_json::to_vec(&waveform).map_err(ApiError::internal)?;
        let temporary = tempfile::NamedTempFile::new_in(&dir).map_err(ApiError::internal)?;
        fs::write(temporary.path(), &data)
            .await
            .map_err(ApiError::internal)?;
        temporary.persist(&cache).map_err(ApiError::internal)?;
        data
    };
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "private, max-age=3600"),
        ],
        data,
    )
        .into_response())
}

async fn save_version(
    State(app): State<App>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    Json(tracks): Json<CueTracks>,
) -> Result<impl IntoResponse, ApiError> {
    reject_cross_site(&headers)?;
    let _permit = app.slot()?;
    let started = Instant::now();
    let parent = parse_id(&id)?;
    let original = app.job_status(parent).await?;
    if !original
        .artifacts
        .iter()
        .any(|item| item.name == "source.srt")
    {
        return Err(ApiError::missing());
    }
    let working = tempfile::tempdir_in(&app.data).map_err(ApiError::internal)?;
    let output = working.path().join("outputs");
    fs::create_dir(&output).await.map_err(ApiError::internal)?;
    let mut artifacts = Vec::new();
    pipeline::write_tracks(&output, &tracks, &mut artifacts)
        .await
        .map_err(ApiError::input)?;
    if let Some(video) = original
        .artifacts
        .iter()
        .find(|item| item.name.starts_with("video.") || item.name.starts_with("audio."))
    {
        let from = app.data.join(parent.to_string()).join(&video.name);
        fs::hard_link(from, output.join(&video.name))
            .await
            .map_err(ApiError::internal)?;
        artifacts.push(pipeline::artifact(video.name.clone()));
    }
    let id = Uuid::new_v4();
    let status = completed(id, Some(parent), artifacts, Timings::finished(started));
    publish_job(working.path(), &app.data, id, &status)
        .await
        .map_err(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(status)))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExportMode {
    Soft,
    Horizontal,
    Vertical,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExportTrack {
    Source,
    Translated,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportInput {
    mode: ExportMode,
    track: Option<ExportTrack>,
    title: Option<String>,
    segment: Option<crate::render::Segment>,
    cut_bottom_percent: Option<u8>,
    #[serde(default)]
    dub: bool,
    #[serde(default)]
    keep_background: bool,
}

async fn export_video(
    State(app): State<App>,
    RoutePath(parent): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<ExportInput>,
) -> Result<impl IntoResponse, ApiError> {
    reject_cross_site(&headers)?;
    let parent = parse_id(&parent)?;
    let original = app.job_status(parent).await?;
    let video = original
        .artifacts
        .iter()
        .find(|item| item.name.starts_with("video."))
        .ok_or_else(|| ApiError::input("this job has no source video"))?;
    let has_translated = original
        .artifacts
        .iter()
        .any(|item| item.name == "translated.srt");
    let track = match input.track {
        Some(ExportTrack::Source) => "source.srt",
        Some(ExportTrack::Translated) => "translated.srt",
        None if has_translated => "translated.srt",
        None => "source.srt",
    };
    if !original.artifacts.iter().any(|item| item.name == track) {
        return Err(ApiError::input(
            "the requested subtitle track is unavailable",
        ));
    }

    let directory = app.data.join(parent.to_string());
    let mut request = Request::new(Input::Local {
        path: directory.join(&video.name),
        publish: false,
    });
    request.captions = Some(directory.join(track));
    request.title = input.title;
    request.segment = input.segment;
    request.cut_bottom_percent = input.cut_bottom_percent;
    request.dub = input.dub || input.keep_background;
    request.keep_background = input.keep_background;
    if request.keep_background {
        request.background_cache = Some(Arc::clone(&app.background_cache));
    }
    match input.mode {
        ExportMode::Soft => request.embed = true,
        ExportMode::Horizontal => request.layout = Some(Layout::Horizontal),
        ExportMode::Vertical => request.layout = Some(Layout::Vertical),
    }
    request.validate().map_err(ApiError::input)?;
    let permit = app.slot()?;
    let working = tempfile::Builder::new()
        .prefix("export-")
        .tempdir_in(&app.data)
        .map_err(ApiError::internal)?;
    let id = Uuid::new_v4();
    let job = app
        .begin_job(id, Some(parent), working.path())
        .await
        .map_err(ApiError::internal)?;
    let status = job.snapshot();
    tokio::spawn(async move {
        let _ = app.run_job(id, job, request, working, permit).await;
    });
    Ok((StatusCode::ACCEPTED, Json(status)))
}

async fn publish_job(
    working: &Path,
    data: &Path,
    id: Uuid,
    status: &JobStatus,
) -> anyhow::Result<()> {
    publish_status(working.join("outputs"), data, id, status).await
}

async fn recover_interrupted_jobs(data: &Path) -> anyhow::Result<()> {
    let mut entries = fs::read_dir(data).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(DIRECTORY_PREFIX)
            && entry.file_type().await?.is_dir()
            && fs::try_exists(entry.path().join(DIRECTORY_MARKER)).await?
        {
            fs::remove_dir_all(entry.path())
                .await
                .context("remove expired background cache")?;
            continue;
        }
        if !["work-", "export-", "scheduled-"]
            .iter()
            .any(|prefix| name.to_string_lossy().starts_with(prefix))
            || !entry.file_type().await?.is_dir()
        {
            continue;
        }
        let work = entry.path();
        let pending = match fs::read(work.join("pending.json")).await {
            Ok(pending) => pending,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("read pending job"),
        };
        let Ok(mut status) = serde_json::from_slice::<JobStatus>(&pending) else {
            // The previous server may have stopped before handing out the job ID.
            continue;
        };
        let id = Uuid::parse_str(&status.id).context("invalid pending job ID")?;
        if !fs::try_exists(data.join(id.to_string()).join("status.json")).await? {
            status.stage = Stage::Failed;
            status.error = Some("the server stopped while this job was running".into());
            status.artifacts.clear();
            let staging = tempfile::Builder::new()
                .prefix("terminal-")
                .tempdir_in(data)?;
            publish_status(staging.path().to_path_buf(), data, id, &status).await?;
        }
        fs::remove_dir_all(work)
            .await
            .context("remove interrupted job workspace")?;
    }
    Ok(())
}

async fn publish_status(
    output: PathBuf,
    data: &Path,
    id: Uuid,
    status: &JobStatus,
) -> anyhow::Result<()> {
    fs::write(output.join("status.json"), serde_json::to_vec(status)?)
        .await
        .context("save job status")?;
    fs::rename(output, data.join(id.to_string()))
        .await
        .context("publish completed job")?;
    Ok(())
}

fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id).map_err(|_| ApiError::missing())
}

async fn read_field(mut field: Field<'_>) -> Result<String, ApiError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(ApiError::input)? {
        if bytes.len() + chunk.len() > FIELD_LIMIT {
            return Err(ApiError::input("form field exceeds 4 KiB"));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .map(|value| value.trim().to_owned())
        .map_err(ApiError::input)
}

async fn read_number<T: std::str::FromStr>(field: Field<'_>) -> Result<T, ApiError> {
    read_field(field)
        .await?
        .parse()
        .map_err(|_| ApiError::input("form field must be a number"))
}

async fn read_flag(field: Field<'_>) -> Result<bool, ApiError> {
    match read_field(field).await?.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ApiError::input("boolean field must be true or false")),
    }
}

async fn save_field(mut field: Field<'_>, path: &Path, limit: usize) -> Result<(), ApiError> {
    let mut file = fs::File::create(path).await.map_err(ApiError::internal)?;
    let mut total = 0;
    while let Some(chunk) = field.chunk().await.map_err(ApiError::input)? {
        total += chunk.len();
        if total > limit {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("file exceeds {limit} bytes"),
            ));
        }
        file.write_all(&chunk).await.map_err(ApiError::internal)?;
    }
    if total == 0 {
        return Err(ApiError::input("uploaded file is empty"));
    }
    file.flush().await.map_err(ApiError::internal)
}

#[derive(Serialize)]
struct HistoryEntry {
    id: String,
    updated_ms: u64,
    artifacts: Vec<String>,
    parent_id: Option<String>,
}

async fn job_history(State(app): State<App>) -> Result<Json<Vec<HistoryEntry>>, ApiError> {
    let mut directory = fs::read_dir(&app.data).await.map_err(ApiError::internal)?;
    let mut entries = Vec::new();
    while let Some(entry) = directory.next_entry().await.map_err(ApiError::internal)? {
        let Ok(id) = Uuid::parse_str(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        let Ok(metadata) = fs::metadata(entry.path().join("status.json")).await else {
            continue;
        };
        let updated = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        entries.push((updated, id));
    }
    entries.sort_unstable_by_key(|entry| Reverse(entry.0));
    let mut jobs = Vec::new();
    for (elapsed, id) in entries.into_iter().take(50) {
        if let Ok(status) = app.job_status(id).await {
            jobs.push(HistoryEntry {
                id: status.id,
                updated_ms: elapsed.map_or(0, |time| time.as_millis() as u64),
                artifacts: status.artifacts.into_iter().map(|item| item.name).collect(),
                parent_id: status.parent_id,
            });
        }
    }
    Ok(Json(jobs))
}

async fn status(
    State(app): State<App>,
    RoutePath(id): RoutePath<String>,
) -> Result<Response, ApiError> {
    let status = app.job_status(parse_id(&id)?).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(status)).into_response())
}

async fn cancel(
    State(app): State<App>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<JobStatus>, ApiError> {
    reject_cross_site(&headers)?;
    let id = parse_id(&id)?;
    if let Some(job) = app.active_job(id) {
        let status = job.snapshot();
        if !status.stage.terminal() {
            job.cancel.cancel();
        }
        return Ok(Json(status));
    }
    Ok(Json(app.job_status(id).await?))
}

async fn artifact(
    State(app): State<App>,
    RoutePath((id, name)): RoutePath<(String, String)>,
    request_headers: HeaderMap,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    if !app
        .job_status(id)
        .await?
        .artifacts
        .iter()
        .any(|item| item.name == name)
    {
        return Err(ApiError::missing());
    }
    let mut file = fs::File::open(app.data.join(id.to_string()).join(&name))
        .await
        .map_err(ApiError::internal)?;
    let metadata = file.metadata().await.map_err(ApiError::internal)?;
    let content_type = match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("srt") => "application/x-subrip",
        Some("json") => "application/json",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("opus" | "ogg" | "oga") => "audio/ogg",
        Some("weba") => "audio/webm",
        Some("aif" | "aiff") => "audio/aiff",
        Some("wma") => "audio/x-ms-wma",
        Some("wav") => "audio/wav",
        Some("flac") => "audio/flac",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    };
    let size = metadata.len();
    let range = if let Some(value) = request_headers.get(header::RANGE) {
        let parsed = value
            .to_str()
            .ok()
            .and_then(|value| parse_range(value, size));
        if parsed.is_none() {
            let content_range = format!("bytes */{size}");
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, content_range)],
            )
                .into_response());
        }
        parsed
    } else {
        None
    };
    let (offset, length) = range.map_or((0, size), |(start, end)| (start, end - start + 1));
    if offset != 0 {
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(ApiError::internal)?;
    }
    let mut response = Response::new(Body::from_stream(ReaderStream::new(file.take(length))));
    if range.is_some() {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    let headers = response.headers_mut();
    if let Some((start, end)) = range {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
                .map_err(ApiError::internal)?,
        );
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
            .map_err(|error| ApiError::internal(anyhow!(error)))?,
    );
    Ok(response)
}

fn parse_range(value: &str, size: u64) -> Option<(u64, u64)> {
    if size == 0 {
        return None;
    }
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let count: u64 = end.parse().ok()?;
        return (count > 0).then(|| (size.saturating_sub(count), size - 1));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().ok()?.min(size - 1)
    };
    (start <= end).then_some((start, end))
}
