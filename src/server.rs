use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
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
use tokio::{fs, io::AsyncWriteExt, net::TcpListener, sync::Semaphore};
use tokio_util::{io::ReaderStream, sync::CancellationToken};
use uuid::Uuid;

use crate::{
    pipeline::{self, Artifact, Input, Request, Stage, Timings},
    provider::Provider,
};

const VIDEO_LIMIT: usize = 1024 * 1024 * 1024;
const FIELD_LIMIT: usize = 4096;
const WORKFLOW_LIMIT: usize = VIDEO_LIMIT + pipeline::CAPTIONS_LIMIT + 64 * 1024;

#[derive(Clone)]
struct App {
    data: PathBuf,
    provider: Provider,
    jobs: Arc<Mutex<HashMap<Uuid, Arc<Job>>>>,
    capacity: Arc<Semaphore>,
    shutting_down: CancellationToken,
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
    ensure!(
        (1..=64).contains(&concurrency),
        "jobs must be between 1 and 64"
    );
    fs::create_dir_all(&data)
        .await
        .context("create service data directory")?;
    let app = App {
        data: fs::canonicalize(data).await?,
        provider: Provider::from_env()?,
        jobs: Arc::new(Mutex::new(HashMap::new())),
        capacity: Arc::new(Semaphore::new(concurrency)),
        shutting_down: CancellationToken::new(),
    };
    let shutdown = app.shutting_down.clone();
    let capacity = app.capacity.clone();
    let router = Router::new()
        .route(
            "/",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_bytes!("../web/index.html"),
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
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/api/jobs",
            axum::routing::post(submit).layer(DefaultBodyLimit::max(WORKFLOW_LIMIT)),
        )
        .route("/api/jobs/{id}", get(status).delete(cancel))
        .route("/api/jobs/{id}/artifacts/{name}", get(artifact))
        .with_state(app);

    let listener = TcpListener::bind(bind).await.context("bind web server")?;
    eprintln!("Listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown.cancel();
        })
        .await?;
    // Detached jobs drop their work directories before the runtime exits.
    let _ = capacity.acquire_many(concurrency as u32).await;
    Ok(())
}

fn asset(content_type: &'static str, bytes: &'static [u8]) -> Response {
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
    let permit = app.capacity.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "all job slots are busy".into(),
        )
    })?;
    let working = tempfile::Builder::new()
        .prefix("work-")
        .tempdir_in(&app.data)
        .map_err(ApiError::internal)?;

    let mut video = None;
    let mut input_url = None;
    let mut captions = None;
    let mut source = None;
    let mut target = None;
    let mut embed = None;
    let mut download_only = None;
    while let Some(field) = multipart.next_field().await.map_err(ApiError::input)? {
        match field.name() {
            Some("video") if video.is_none() => {
                let name = field.file_name().unwrap_or_default();
                let extension = pipeline::video_extension(Path::new(name))
                    .ok_or_else(|| ApiError::input("unsupported video extension"))?;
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
            Some("embed") if embed.is_none() => embed = Some(read_flag(field).await?),
            Some("download_only") if download_only.is_none() => {
                download_only = Some(read_flag(field).await?)
            }
            _ => return Err(ApiError::input("unexpected or duplicate form field")),
        }
    }
    let input = match (video, input_url.filter(|url| !url.is_empty())) {
        (Some(path), None) => Input::Local {
            path,
            publish: true,
        },
        (None, Some(url)) => Input::Youtube(url),
        (None, None) if captions.is_some() => Input::CaptionsOnly,
        _ => {
            return Err(ApiError::input(
                "provide a video upload, YouTube URL or subtitle file",
            ));
        }
    };
    let request = Request {
        input,
        captions,
        source: source.filter(|value| !value.is_empty()),
        target: target.filter(|value| !value.is_empty()),
        embed: embed.unwrap_or(false),
        download_only: download_only.unwrap_or(false),
    };
    request.validate().map_err(ApiError::input)?;

    let id = Uuid::new_v4();
    let status = JobStatus {
        id: id.to_string(),
        stage: Stage::Queued,
        error: None,
        timings_ms: None,
        artifacts: Vec::new(),
    };
    let job = Arc::new(Job {
        status: Mutex::new(status.clone()),
        cancel: app.shutting_down.child_token(),
    });
    app.jobs.lock().unwrap().insert(id, job.clone());
    tokio::spawn(async move {
        let _permit = permit;
        let result = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => None,
            result = pipeline::run(request, Some(&app.provider), working.path(), |stage| job.stage(stage)) => Some(result),
        };
        let result = match result {
            Some(Ok(mut outcome)) if !job.cancel.is_cancelled() => {
                for item in &mut outcome.artifacts {
                    item.url = format!("/api/jobs/{id}/artifacts/{}", item.name);
                }
                let status = JobStatus {
                    id: id.to_string(),
                    stage: Stage::Done,
                    error: None,
                    timings_ms: Some(outcome.timings_ms),
                    artifacts: outcome.artifacts,
                };
                Some(
                    publish_job(working.path(), &app.data, id, &status)
                        .await
                        .map(|()| status),
                )
            }
            Some(Err(error)) => Some(Err(error)),
            _ => None,
        };

        match result {
            Some(Ok(status)) => {
                *job.status.lock().unwrap() = status;
                app.jobs.lock().unwrap().remove(&id);
            }
            Some(Err(error)) => {
                let mut status = job.status.lock().unwrap();
                status.error = Some(format!("{error:#}"));
                status.stage = Stage::Failed;
            }
            None => job.stage(Stage::Cancelled),
        }
    });

    Ok((StatusCode::ACCEPTED, Json(status)))
}

async fn publish_job(
    working: &Path,
    data: &Path,
    id: Uuid,
    status: &JobStatus,
) -> anyhow::Result<()> {
    let output = working.join("outputs");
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
    let file = fs::File::open(app.data.join(id.to_string()).join(&name))
        .await
        .map_err(ApiError::internal)?;
    let metadata = file.metadata().await.map_err(ApiError::internal)?;
    let content_type = match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("srt") => "application/x-subrip",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    };
    let mut response = Response::new(Body::from_stream(ReaderStream::new(file)));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(metadata.len()));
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
