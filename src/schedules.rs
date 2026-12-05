use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::{fs, io::AsyncWriteExt, sync::Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    media,
    pipeline::{self, Input, Request},
};

const MINUTE_MS: u64 = 60_000;
const MAX_INTERVAL: u32 = 525_600;
const MAX_SCHEDULES: usize = 64;
const MAX_HISTORY: usize = 24;
const MAX_DATE_MS: u64 = 8_640_000_000_000_000;

pub type JobRunner = Arc<dyn Fn(Uuid, Request) -> BoxFuture<'static, Result<()>> + Send + Sync>;

pub async fn routes(data: PathBuf, shutdown: CancellationToken, run: JobRunner) -> Result<Router> {
    let data = fs::canonicalize(data)
        .await
        .context("open schedule data directory")?;
    let path = data.join("schedules.json");
    let mut schedules: Vec<Schedule> = match fs::read(&path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).context("read schedules.json")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).context("open schedules.json"),
    };
    let mut changed = false;
    for schedule in &mut schedules {
        for entry in &mut schedule.history {
            if entry.state == RunState::Running {
                recover_run(entry, &data).await;
                changed = true;
            }
        }
    }
    if changed {
        persist(&path, &schedules).await?;
    }
    let state = Scheduler {
        data,
        path,
        schedules: Arc::new(Mutex::new(schedules)),
        run,
    };
    tokio::spawn(background(state.clone(), shutdown));
    Ok(Router::new()
        .route(
            "/schedules",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_bytes!("../web/schedules.html"),
                )
            }),
        )
        .route(
            "/schedules.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/schedules.js"),
                )
            }),
        )
        .route(
            "/schedules.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_bytes!("../web/schedules.css"),
                )
            }),
        )
        .route("/api/schedules", get(list).post(create))
        .route("/api/schedules/{id}", get(read).put(update).delete(remove))
        .route("/api/schedules/{id}/pause", post(pause))
        .route("/api/schedules/{id}/run", post(run_now))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(state))
}

#[derive(Clone)]
struct Scheduler {
    data: PathBuf,
    path: PathBuf,
    schedules: Arc<Mutex<Vec<Schedule>>>,
    run: JobRunner,
}

#[derive(Clone, Deserialize, Serialize)]
struct Schedule {
    id: String,
    settings: Settings,
    created_ms: u64,
    next_run_ms: u64,
    paused: bool,
    history: Vec<Run>,
}

impl Schedule {
    fn running(&self) -> bool {
        self.history
            .iter()
            .any(|entry| entry.state == RunState::Running)
    }

    fn push(&mut self, entry: Run) {
        self.history.insert(0, entry);
        if self.history.len() > MAX_HISTORY {
            // Keep the tracked job even when several automatic slots are skipped while it runs.
            if let Some(index) = self
                .history
                .iter()
                .rposition(|run| run.state != RunState::Running)
            {
                self.history.remove(index);
            }
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    name: String,
    every_minutes: u32,
    input: Source,
    mode: Mode,
    source_language: Option<String>,
    target_language: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Remote {
        url: String,
    },
    Artifact {
        job_id: String,
        video: Option<String>,
        captions: Option<String>,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Download,
    Captions,
    Translate,
}

#[derive(Clone, Deserialize, Serialize)]
struct Run {
    job_id: Option<String>,
    slot_ms: u64,
    started_ms: u64,
    finished_ms: Option<u64>,
    state: RunState,
    manual: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RunState {
    Running,
    Done,
    Failed,
    Cancelled,
    Skipped,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsInput {
    settings: Settings,
    first_run_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PauseInput {
    paused: bool,
}

struct ApiError(StatusCode, String);

type ApiResult<T> = std::result::Result<T, ApiError>;

impl ApiError {
    fn input(error: impl std::fmt::Display) -> Self {
        Self(StatusCode::BAD_REQUEST, error.to_string())
    }

    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "schedule not found".into())
    }

    fn running() -> Self {
        Self(
            StatusCode::CONFLICT,
            "this schedule already has an active run".into(),
        )
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("Schedule storage: {error}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not update schedules".into(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error": self.1}))).into_response()
    }
}

fn reject_cross_site(headers: &HeaderMap) -> ApiResult<()> {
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

fn asset(content_type: &'static str, body: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'",
            ),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn list(State(state): State<Scheduler>) -> Json<Vec<Schedule>> {
    Json(state.schedules.lock().await.clone())
}

async fn read(
    State(state): State<Scheduler>,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<Json<Schedule>> {
    state
        .schedules
        .lock()
        .await
        .iter()
        .find(|schedule| schedule.id == id)
        .cloned()
        .map(Json)
        .ok_or_else(ApiError::missing)
}

async fn create(
    State(state): State<Scheduler>,
    headers: HeaderMap,
    Json(input): Json<SettingsInput>,
) -> ApiResult<(StatusCode, Json<Schedule>)> {
    reject_cross_site(&headers)?;
    let input = input.validate(&state.data).await.map_err(ApiError::input)?;
    let now = now_ms();
    let schedule = Schedule {
        id: Uuid::new_v4().to_string(),
        created_ms: now,
        next_run_ms: input
            .first_run_ms
            .unwrap_or(now + interval_ms(&input.settings)),
        paused: false,
        history: Vec::new(),
        settings: input.settings,
    };
    state
        .change(|schedules| {
            if schedules.len() >= MAX_SCHEDULES {
                return Err(ApiError::input("schedule limit reached"));
            }
            schedules.insert(0, schedule.clone());
            Ok(())
        })
        .await?;
    Ok((StatusCode::CREATED, Json(schedule)))
}

async fn update(
    State(state): State<Scheduler>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<SettingsInput>,
) -> ApiResult<Json<Schedule>> {
    reject_cross_site(&headers)?;
    let input = input.validate(&state.data).await.map_err(ApiError::input)?;
    state
        .change(|schedules| {
            let schedule = find_schedule(schedules, &id)?;
            if schedule.running() {
                return Err(ApiError::running());
            }
            if let Some(first_run_ms) = input.first_run_ms {
                schedule.next_run_ms = first_run_ms;
            } else if schedule.settings.every_minutes != input.settings.every_minutes {
                schedule.next_run_ms = now_ms() + interval_ms(&input.settings);
            }
            schedule.settings = input.settings;
            Ok(Json(schedule.clone()))
        })
        .await
}

async fn remove(
    State(state): State<Scheduler>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    reject_cross_site(&headers)?;
    state
        .change(|schedules| {
            let index = schedules
                .iter()
                .position(|schedule| schedule.id == id)
                .ok_or_else(ApiError::missing)?;
            if schedules[index].running() {
                return Err(ApiError::running());
            }
            schedules.remove(index);
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

async fn pause(
    State(state): State<Scheduler>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<PauseInput>,
) -> ApiResult<Json<Schedule>> {
    reject_cross_site(&headers)?;
    state
        .change(|schedules| {
            let schedule = find_schedule(schedules, &id)?;
            if schedule.paused && !input.paused && schedule.next_run_ms <= now_ms() {
                schedule.next_run_ms = now_ms() + interval_ms(&schedule.settings);
            }
            schedule.paused = input.paused;
            Ok(Json(schedule.clone()))
        })
        .await
}

async fn run_now(
    State(state): State<Scheduler>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
) -> ApiResult<(StatusCode, Json<Run>)> {
    reject_cross_site(&headers)?;
    let run = state
        .claim(&id, true)
        .await?
        .ok_or_else(ApiError::running)?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

fn find_schedule<'a>(schedules: &'a mut [Schedule], id: &str) -> ApiResult<&'a mut Schedule> {
    schedules
        .iter_mut()
        .find(|schedule| schedule.id == id)
        .ok_or_else(ApiError::missing)
}

impl SettingsInput {
    async fn validate(mut self, data: &Path) -> Result<Self> {
        self.settings.name = self.settings.name.trim().to_owned();
        ensure!(
            !self.settings.name.is_empty()
                && self.settings.name.chars().count() <= 80
                && !self.settings.name.chars().any(char::is_control),
            "name must contain 1–80 printable characters"
        );
        ensure!(
            (1..=MAX_INTERVAL).contains(&self.settings.every_minutes),
            "interval must be between one minute and one year"
        );
        ensure!(
            self.first_run_ms
                .is_none_or(|time| time > 0 && time <= MAX_DATE_MS),
            "invalid UTC start time"
        );
        if let Source::Remote { url } = &mut self.settings.input {
            *url = media::normalize_video_url(url)?;
        }
        self.settings.source_language = trim_field(self.settings.source_language);
        self.settings.target_language = trim_field(self.settings.target_language);
        ensure!(
            self.settings.target_language.is_some() == (self.settings.mode == Mode::Translate),
            "a target language is required for translation"
        );
        self.settings.request(data).await?;
        Ok(self)
    }
}

fn trim_field(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

impl Settings {
    async fn request(&self, data: &Path) -> Result<Request> {
        let (input, captions) = match &self.input {
            Source::Remote { url } => (Input::Remote(media::normalize_video_url(url)?), None),
            Source::Artifact {
                job_id,
                video,
                captions,
            } => {
                ensure!(
                    video.is_some() || captions.is_some(),
                    "select a video or subtitle artifact"
                );
                let dir = job_folder(data, job_id).await?;
                let manifest: JobFile = serde_json::from_slice(
                    &fs::read(dir.join("status.json"))
                        .await
                        .context("open source job")?,
                )
                .context("read source job")?;
                ensure!(manifest.stage == "done", "source job must be completed");
                let input = if let Some(name) = video {
                    ensure!(
                        pipeline::video_extension(Path::new(name)).is_some()
                            || media::audio_extension(Path::new(name)).is_some(),
                        "invalid video artifact name"
                    );
                    Input::Local {
                        path: existing_artifact(&dir, &manifest, name).await?,
                        publish: false,
                    }
                } else {
                    Input::CaptionsOnly
                };
                let captions = if let Some(name) = captions {
                    ensure!(
                        Path::new(name)
                            .extension()
                            .and_then(|value| value.to_str())
                            .is_some_and(|extension| matches!(extension, "srt" | "vtt")),
                        "invalid subtitle artifact name"
                    );
                    Some(existing_artifact(&dir, &manifest, name).await?)
                } else {
                    None
                };
                (input, captions)
            }
        };
        let mut request = Request::new(input);
        request.captions = captions;
        request.download_only = self.mode == Mode::Download;
        request.source = self.source_language.clone();
        request.target = self.target_language.clone();
        request.validate()?;
        Ok(request)
    }
}

#[derive(Deserialize)]
struct JobFile {
    stage: String,
    #[serde(default)]
    artifacts: Vec<JobArtifact>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct JobArtifact {
    name: String,
}

async fn job_folder(data: &Path, raw_id: &str) -> Result<PathBuf> {
    let id = Uuid::parse_str(raw_id).context("invalid source job ID")?;
    let dir = fs::canonicalize(data.join(id.to_string()))
        .await
        .context("source job does not exist")?;
    ensure!(dir.parent() == Some(data), "invalid source job location");
    Ok(dir)
}

async fn existing_artifact(dir: &Path, manifest: &JobFile, name: &str) -> Result<PathBuf> {
    ensure!(
        Path::new(name).file_name().is_some_and(|file| file == name),
        "invalid source artifact name"
    );
    ensure!(
        manifest
            .artifacts
            .iter()
            .any(|artifact| artifact.name == name),
        "source artifact does not exist"
    );
    let path = dir.join(name);
    ensure!(
        fs::symlink_metadata(&path)
            .await
            .context("open source artifact")?
            .is_file(),
        "source artifact must be a file"
    );
    Ok(path)
}

impl Scheduler {
    async fn change<T>(
        &self,
        update: impl FnOnce(&mut Vec<Schedule>) -> ApiResult<T>,
    ) -> ApiResult<T> {
        let mut guard = self.schedules.lock().await;
        let mut next = guard.clone();
        let result = update(&mut next)?;
        persist(&self.path, &next)
            .await
            .map_err(ApiError::internal)?;
        *guard = next;
        Ok(result)
    }

    async fn claim(&self, id: &str, manual: bool) -> ApiResult<Option<Run>> {
        // Serialize claims. A manual request and the tick can race for the same slot.
        let mut guard = self.schedules.lock().await;
        let mut next = guard.clone();
        let schedule = find_schedule(&mut next, id)?;
        let now = now_ms();
        if !manual && (schedule.paused || schedule.next_run_ms > now) {
            return Ok(None);
        }
        let slot = if !schedule.paused && schedule.next_run_ms <= now {
            let interval = interval_ms(&schedule.settings);
            let (slot, next_run) = due_slot(schedule.next_run_ms, now, interval);
            schedule.next_run_ms = next_run;
            slot
        } else {
            now
        };
        if schedule.running() && manual {
            return Err(ApiError::running());
        }
        let job = (!schedule.running()).then(Uuid::new_v4);
        let entry = Run {
            job_id: job.map(|id| id.to_string()),
            slot_ms: slot,
            started_ms: now,
            finished_ms: job.is_none().then_some(now),
            state: if job.is_some() {
                RunState::Running
            } else {
                RunState::Skipped
            },
            manual,
            error: job.is_none().then(|| "previous run is still active".into()),
        };
        schedule.push(entry.clone());
        let settings = schedule.settings.clone();
        persist(&self.path, &next)
            .await
            .map_err(ApiError::internal)?;
        *guard = next;
        if let Some(job) = job {
            let state = self.clone();
            let id = id.to_owned();
            tokio::spawn(async move { state.execute(id, job, settings).await });
        }
        Ok(Some(entry))
    }

    async fn execute(&self, id: String, job: Uuid, settings: Settings) {
        let result = async { (self.run)(job, settings.request(&self.data).await?).await }.await;
        let job_id = job.to_string();
        let final_job = read_job(&self.data, &job_id).await;
        let update = self
            .change(|schedules| {
                let schedule = find_schedule(schedules, &id)?;
                let entry = schedule
                    .history
                    .iter_mut()
                    .find(|entry| entry.job_id.as_deref() == Some(job_id.as_str()))
                    .ok_or_else(ApiError::missing)?;
                entry.finished_ms = Some(now_ms());
                entry.state = match final_job.as_ref().map(|job| job.stage.as_str()) {
                    Some("cancelled") => RunState::Cancelled,
                    _ if result.is_ok() => RunState::Done,
                    _ => RunState::Failed,
                };
                entry.error = result.err().map(|error| short_error(&error.to_string()));
                Ok(())
            })
            .await;
        if let Err(error) = update {
            eprintln!("Could not finalize schedule run {job_id}: {}", error.1);
        }
    }
}

async fn background(state: Scheduler, shutdown: CancellationToken) {
    let mut timer = tokio::time::interval(Duration::from_secs(2));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = timer.tick() => {
                let now = now_ms();
                let due = state.schedules.lock().await.iter()
                    .filter(|schedule| !schedule.paused && schedule.next_run_ms <= now)
                    .map(|schedule| schedule.id.clone()).collect::<Vec<_>>();
                for id in due {
                    if shutdown.is_cancelled() { return; }
                    if let Err(error) = state.claim(&id, false).await
                        && error.0 != StatusCode::NOT_FOUND
                    {
                        eprintln!("Could not start schedule {id}: {}", error.1);
                    }
                }
            }
        }
    }
}

async fn recover_run(entry: &mut Run, data: &Path) {
    let job = match &entry.job_id {
        Some(id) => read_job(data, id).await,
        None => None,
    };
    entry.finished_ms = Some(now_ms());
    entry.state = match job.as_ref().map(|job| job.stage.as_str()) {
        Some("done") => RunState::Done,
        Some("cancelled") => RunState::Cancelled,
        _ => RunState::Failed,
    };
    entry.error = match job {
        Some(job) if matches!(job.stage.as_str(), "done" | "failed" | "cancelled") => {
            job.error.as_deref().map(short_error)
        }
        _ => Some("run interrupted by service restart".into()),
    };
}

async fn read_job(data: &Path, id: &str) -> Option<JobFile> {
    let dir = job_folder(data, id).await.ok()?;
    serde_json::from_slice(&fs::read(dir.join("status.json")).await.ok()?).ok()
}

async fn persist(path: &Path, schedules: &[Schedule]) -> Result<()> {
    let bytes = serde_json::to_vec(schedules).context("encode schedules")?;
    let staged = tempfile::Builder::new()
        .prefix("schedules-")
        .tempfile_in(path.parent().context("invalid schedule path")?)?;
    let (file, temporary) = staged.into_parts();
    let mut file = fs::File::from_std(file);
    file.write_all(&bytes).await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    temporary.persist(path).context("publish schedules")?;
    Ok(())
}

fn interval_ms(settings: &Settings) -> u64 {
    u64::from(settings.every_minutes.max(1)) * MINUTE_MS
}

fn due_slot(next: u64, now: u64, interval: u64) -> (u64, u64) {
    let latest = next + (now - next) / interval * interval;
    (latest, latest + interval)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn short_error(error: &str) -> String {
    error.chars().take(700).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_downtime_only_the_latest_due_slot_is_claimed() {
        assert_eq!(due_slot(60_000, 310_000, 60_000), (300_000, 360_000));
        assert_eq!(due_slot(60_000, 60_000, 60_000), (60_000, 120_000));
    }
}
