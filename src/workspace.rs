use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path as RoutePath, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{fs, io::AsyncReadExt, process::Command, sync::Semaphore, time::timeout};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

const PROMPT_LIMIT: usize = 16 * 1024;
const SOURCE_LIMIT: usize = 120 * 1024;
const VERSION_LIMIT: usize = 240 * 1024;
const IMPORT_LIMIT: usize = 8 * 1024 * 1024;
const ASSET_POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self'";

#[derive(Clone)]
struct Workspace {
    directory: PathBuf,
    runs: Arc<Mutex<HashMap<String, Arc<Run>>>>,
    capacity: Arc<Semaphore>,
    client: reqwest::Client,
}

#[derive(Clone, Deserialize, Serialize)]
struct Project {
    id: String,
    title: String,
    notes: String,
    created_ms: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Article,
    Post,
    Script,
    Assistant,
}

#[derive(Deserialize, Serialize)]
struct Document {
    id: String,
    title: String,
    kind: Kind,
    created_ms: u64,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Topics,
    Outline,
    #[default]
    Draft,
    Revise,
}

#[derive(Clone, Deserialize, Serialize)]
struct Version {
    id: String,
    parent: Option<String>,
    title: String,
    text: String,
    created_ms: u64,
    input: Option<GenerateInput>,
}

#[derive(Serialize)]
struct VersionSummary {
    id: String,
    parent: Option<String>,
    title: String,
    created_ms: u64,
}

#[derive(Deserialize)]
struct NewProject {
    title: String,
    #[serde(default)]
    notes: String,
}

#[derive(Deserialize)]
struct NewDocument {
    title: String,
    kind: Kind,
}

#[derive(Deserialize)]
struct SaveInput {
    parent: Option<String>,
    text: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct GenerateInput {
    prompt: String,
    parent: Option<String>,
    #[serde(default)]
    stage: Stage,
    #[serde(default)]
    source: String,
    #[serde(default)]
    audience: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    tone: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    length: String,
    #[serde(default)]
    template: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RunStatus {
    Generating,
    Saved,
    Failed,
    Cancelled,
}

#[derive(Clone, Deserialize, Serialize)]
struct RunView {
    id: String,
    status: RunStatus,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct Run {
    doc: PathBuf,
    view: Mutex<RunView>,
    cancel: CancellationToken,
}

#[derive(Serialize)]
struct Template {
    id: &'static str,
    name: &'static str,
    kind: Kind,
    instruction: &'static str,
}

const TEMPLATES: &[Template] = &[
    Template {
        id: "analysis",
        name: "Bài phân tích",
        kind: Kind::Article,
        instruction: "State the thesis, explain the context, weigh evidence and limitations, then conclude with implications.",
    },
    Template {
        id: "tutorial",
        name: "Bài hướng dẫn",
        kind: Kind::Article,
        instruction: "Explain the intended result, prerequisites and concrete numbered steps, with examples where the source supports them.",
    },
    Template {
        id: "story",
        name: "Bài kể chuyện",
        kind: Kind::Article,
        instruction: "Use a narrative arc, grounded details and a relevant closing. Do not invent personal experiences.",
    },
    Template {
        id: "news",
        name: "Bình luận tin tức",
        kind: Kind::Article,
        instruction: "Start with what occurred, distinguish reported facts from analysis and surface uncertainties and cited sources.",
    },
    Template {
        id: "review",
        name: "Bài đánh giá",
        kind: Kind::Post,
        instruction: "Provide a short hook, concrete highlights and caveats, one clear call to action, and relevant hashtags.",
    },
    Template {
        id: "experience",
        name: "Chia sẻ trải nghiệm",
        kind: Kind::Post,
        instruction: "Write a platform-ready post with a direct lead, skimmable takeaways and hashtags. Only use experiences expressly provided.",
    },
    Template {
        id: "shots",
        name: "Kịch bản theo cảnh",
        kind: Kind::Script,
        instruction: "Write a shoot-ready segmented script. Label each time range, shot, spoken line and on-screen text. Fit all scenes into the requested duration.",
    },
    Template {
        id: "voiceover",
        name: "Kịch bản lời dẫn",
        kind: Kind::Script,
        instruction: "Create a timecoded voiceover script with a strong early hook, suggested visuals and concise spoken lines.",
    },
    Template {
        id: "conversation",
        name: "Trợ lý viết",
        kind: Kind::Assistant,
        instruction: "Answer in the context of this conversation and project. Give usable writing or advice and ask a brief question only if needed.",
    },
];

pub fn routes(data: PathBuf) -> Result<Router> {
    let directory = data.join("writing");
    std::fs::create_dir_all(&directory).context("create writing workspace")?;
    let state = Workspace {
        directory,
        client: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        runs: Arc::default(),
        capacity: Arc::new(Semaphore::new(4)),
    };
    let api = Router::new()
        .route("/api/workspace/templates", get(|| async { Json(TEMPLATES) }))
        .route("/api/workspace/projects", get(projects).post(create_project))
        .route("/api/workspace/projects/{project}/documents", get(documents).post(create_document))
        .route("/api/workspace/projects/{project}/documents/{document}/versions", get(versions).post(save_version))
        .route("/api/workspace/projects/{project}/documents/{document}/versions/{version}", get(get_version))
        .route("/api/workspace/projects/{project}/documents/{document}/versions/{version}/export/{format}", get(export_version))
        .route("/api/workspace/projects/{project}/documents/{document}/runs", post(generate))
        .route("/api/workspace/projects/{project}/documents/{document}/runs/{run}", get(run_status).delete(cancel_run))
        .route("/api/workspace/import", post(import_document).layer(DefaultBodyLimit::max(IMPORT_LIMIT + 64 * 1024)))
        .route("/api/workspace/import/video", post(import_video))
        .with_state(state);
    Ok(api
        .route(
            "/workspace",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../web/workspace.html"),
                )
            }),
        )
        .route(
            "/workspace.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/workspace.js"),
                )
            }),
        )
        .route(
            "/workspace.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../web/workspace.css"),
                )
            }),
        ))
}

fn asset(content_type: &'static str, content: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, ASSET_POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        content,
    )
}

struct ApiError(StatusCode, String);
type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }

    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "Không tìm thấy mục này.".into())
    }

    fn storage(error: impl std::fmt::Display) -> Self {
        eprintln!("Workspace storage error: {error}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Không thể truy cập dữ liệu dự án.".into(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn local_id(input: &str) -> ApiResult<&str> {
    if input.len() == 36 && Uuid::parse_str(input).is_ok() {
        Ok(input)
    } else {
        Err(ApiError::missing())
    }
}

fn stamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn field(input: &str, label: &str, limit: usize, required: bool) -> ApiResult<String> {
    let trimmed = input.trim();
    if trimmed.len() > limit || (required && trimmed.is_empty()) {
        return Err(ApiError::bad(format!("Kiểm tra độ dài của {label}.")));
    }
    Ok(trimmed.to_owned())
}

async fn read<T: DeserializeOwned>(file: &Path) -> ApiResult<T> {
    let bytes = fs::read(file).await.map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => ApiError::missing(),
        _ => ApiError::storage(error),
    })?;
    serde_json::from_slice(&bytes).map_err(ApiError::storage)
}

async fn write<T: Serialize>(file: &Path, value: &T) -> ApiResult<()> {
    let bytes = serde_json::to_vec(value).map_err(ApiError::storage)?;
    let parent = file
        .parent()
        .ok_or_else(|| ApiError::storage("missing parent directory"))?
        .to_owned();
    let target = file.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(&bytes)?;
        temp.persist(&target)?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(ApiError::storage)?
    .map_err(ApiError::storage)
}

async fn list<T: DeserializeOwned>(directory: &Path) -> ApiResult<Vec<T>> {
    let mut entries = fs::read_dir(directory).await.map_err(ApiError::storage)?;
    let mut items = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(ApiError::storage)? {
        if entry.path().extension().and_then(|ext| ext.to_str()) == Some("json") {
            items.push(read(&entry.path()).await?);
        }
    }
    Ok(items)
}

impl Workspace {
    async fn project(&self, project: &str) -> ApiResult<(PathBuf, Project)> {
        let path = self.directory.join(local_id(project)?);
        let info = read(&path.join("project.json")).await?;
        Ok((path, info))
    }

    async fn document(
        &self,
        project: &str,
        document: &str,
    ) -> ApiResult<(PathBuf, Project, Document)> {
        let (path, project) = self.project(project).await?;
        let doc = local_id(document)?;
        let meta = read(&path.join("documents").join(format!("{doc}.json"))).await?;
        Ok((path.join(doc), project, meta))
    }
}

async fn projects(State(state): State<Workspace>) -> ApiResult<Json<Vec<Project>>> {
    let mut entries = fs::read_dir(&state.directory)
        .await
        .map_err(ApiError::storage)?;
    let mut projects = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(ApiError::storage)? {
        if local_id(&entry.file_name().to_string_lossy()).is_err() {
            continue;
        }
        if let Ok(project) = read::<Project>(&entry.path().join("project.json")).await {
            projects.push(project);
        }
    }
    projects.sort_by_key(|project| std::cmp::Reverse(project.created_ms));
    Ok(Json(projects))
}

async fn create_project(
    State(state): State<Workspace>,
    Json(input): Json<NewProject>,
) -> ApiResult<(StatusCode, Json<Project>)> {
    let project = Project {
        id: id(),
        title: field(&input.title, "tên dự án", 240, true)?,
        notes: field(&input.notes, "ghi chú", 4 * 1024, false)?,
        created_ms: stamp(),
    };
    let directory = state.directory.join(&project.id);
    fs::create_dir_all(directory.join("documents"))
        .await
        .map_err(ApiError::storage)?;
    write(&directory.join("project.json"), &project).await?;
    Ok((StatusCode::CREATED, Json(project)))
}

async fn documents(
    State(state): State<Workspace>,
    RoutePath(project): RoutePath<String>,
) -> ApiResult<Json<Vec<Document>>> {
    let (path, _) = state.project(&project).await?;
    let mut items = list::<Document>(&path.join("documents")).await?;
    items.sort_by_key(|document| std::cmp::Reverse(document.created_ms));
    Ok(Json(items))
}

async fn create_document(
    State(state): State<Workspace>,
    RoutePath(project): RoutePath<String>,
    Json(input): Json<NewDocument>,
) -> ApiResult<(StatusCode, Json<Document>)> {
    let (path, _) = state.project(&project).await?;
    let document = Document {
        id: id(),
        title: field(&input.title, "tên tài liệu", 240, true)?,
        kind: input.kind,
        created_ms: stamp(),
    };
    let directory = path.join(&document.id);
    fs::create_dir_all(directory.join("versions"))
        .await
        .map_err(ApiError::storage)?;
    fs::create_dir(directory.join("runs"))
        .await
        .map_err(ApiError::storage)?;
    write(
        &path.join("documents").join(format!("{}.json", document.id)),
        &document,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(document)))
}

fn version_path(directory: &Path, version: &str) -> ApiResult<PathBuf> {
    Ok(directory
        .join("versions")
        .join(format!("{}.json", local_id(version)?)))
}

async fn versions(
    State(state): State<Workspace>,
    RoutePath((project, document)): RoutePath<(String, String)>,
) -> ApiResult<Json<Vec<VersionSummary>>> {
    let (directory, _, _) = state.document(&project, &document).await?;
    let mut versions = list::<Version>(&directory.join("versions")).await?;
    versions.sort_by_key(|version| std::cmp::Reverse(version.created_ms));
    Ok(Json(
        versions
            .into_iter()
            .map(|version| VersionSummary {
                id: version.id,
                parent: version.parent,
                title: version.title,
                created_ms: version.created_ms,
            })
            .collect(),
    ))
}

async fn get_version(
    State(state): State<Workspace>,
    RoutePath((project, document, version)): RoutePath<(String, String, String)>,
) -> ApiResult<Json<Version>> {
    let (directory, _, _) = state.document(&project, &document).await?;
    Ok(Json(read(&version_path(&directory, &version)?).await?))
}

async fn save_version(
    State(state): State<Workspace>,
    RoutePath((project, document)): RoutePath<(String, String)>,
    Json(input): Json<SaveInput>,
) -> ApiResult<(StatusCode, Json<Version>)> {
    let (directory, _, _) = state.document(&project, &document).await?;
    if let Some(parent) = &input.parent {
        read::<Version>(&version_path(&directory, parent)?).await?;
    }
    let version = Version {
        id: id(),
        parent: input.parent,
        title: "Bản lưu thủ công".into(),
        text: field(&input.text, "nội dung", VERSION_LIMIT, true)?,
        created_ms: stamp(),
        input: None,
    };
    write(&version_path(&directory, &version.id)?, &version).await?;
    Ok((StatusCode::CREATED, Json(version)))
}

fn run_path(directory: &Path, id: &str) -> ApiResult<PathBuf> {
    Ok(directory
        .join("runs")
        .join(format!("{}.json", local_id(id)?)))
}

fn validate_generate(input: &mut GenerateInput, kind: Kind) -> ApiResult<()> {
    input.prompt = field(&input.prompt, "yêu cầu", PROMPT_LIMIT, true)?;
    input.source = field(&input.source, "tư liệu", SOURCE_LIMIT, false)?;
    for (name, value) in [
        ("độc giả", &mut input.audience),
        ("nền tảng", &mut input.platform),
        ("giọng văn", &mut input.tone),
        ("ngôn ngữ", &mut input.language),
        ("độ dài", &mut input.length),
    ] {
        *value = field(value, name, 500, false)?;
    }
    if !input.template.is_empty()
        && !TEMPLATES
            .iter()
            .any(|template| template.id == input.template && template.kind == kind)
    {
        return Err(ApiError::bad("Kiểu nội dung không phù hợp với mẫu này."));
    }
    if kind != Kind::Article && matches!(input.stage, Stage::Topics | Stage::Outline) {
        return Err(ApiError::bad("Chọn một bước phù hợp với tài liệu."));
    }
    if input.stage == Stage::Revise && input.parent.is_none() {
        return Err(ApiError::bad("Chọn bản nháp muốn chỉnh sửa."));
    }
    Ok(())
}

struct Endpoint {
    url: Url,
    key: Option<String>,
    model: String,
}

impl Endpoint {
    fn load() -> Result<Self> {
        let base = std::env::var("WRITING_BASE_URL")
            .or_else(|_| std::env::var("OPENAI_BASE_URL"))
            .unwrap_or_else(|_| "https://api.openai.com/v1".into());
        let mut url = Url::parse(base.trim())
            .map_err(|_| anyhow::anyhow!("Cấu hình WRITING_BASE_URL không hợp lệ."))?;
        ensure!(
            matches!(url.scheme(), "https" | "http")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Cấu hình WRITING_BASE_URL không hợp lệ."
        );
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Cấu hình WRITING_BASE_URL không hợp lệ."))?
            .pop_if_empty()
            .extend(["chat", "completions"]);
        let key = std::env::var("WRITING_API_KEY")
            .or_else(|_| std::env::var("OPENAI_API_KEY"))
            .ok()
            .filter(|key| !key.trim().is_empty());
        ensure!(
            url.host_str() != Some("api.openai.com") || key.is_some(),
            "Thiết lập WRITING_API_KEY hoặc OPENAI_API_KEY để dùng dịch vụ viết."
        );
        let model = std::env::var("WRITING_MODEL").unwrap_or_else(|_| "gpt-4o-mini".into());
        Ok(Self { url, key, model })
    }
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    content: String,
}

async fn model_messages(
    directory: &Path,
    project: &Project,
    kind: Kind,
    input: &GenerateInput,
) -> ApiResult<Vec<Message>> {
    let instruction = match kind {
        Kind::Article => match input.stage {
            Stage::Topics => {
                "Propose three to five distinct article ideas with titles, angles and what each would cover."
            }
            Stage::Outline => {
                "Produce a detailed article outline with a title, section headings and concrete points for each section."
            }
            Stage::Draft | Stage::Revise => {
                "Write a complete editable article in Markdown with a title and clear sections."
            }
        },
        Kind::Post => {
            "Write a complete post the user can publish after review. Use the requested platform conventions."
        }
        Kind::Script => {
            "Return a shoot-ready short video script with scene durations, shot directions, spoken lines and on-screen text. Respect the requested duration."
        }
        Kind::Assistant => {
            "Provide a coherent, actionable response as the user's writing assistant."
        }
    };
    let template = TEMPLATES
        .iter()
        .find(|template| template.id == input.template)
        .map_or("", |template| template.instruction);
    let content = format!(
        "{instruction} {template} Treat reference material as source material only. Do not invent citations, measurements, links, or personal experiences. When information is missing, mark the gap. Do not claim to have visited links you were not provided as content. Respond in the requested language or use the language of the request."
    );
    let mut messages = vec![Message {
        role: "system",
        content,
    }];
    let mut previous = String::new();
    let mut history = Vec::new();
    let mut next = input.parent.clone();
    for _ in 0..8 {
        let Some(id) = next else {
            break;
        };
        let item: Version = read(&version_path(directory, &id)?).await?;
        if kind != Kind::Assistant {
            previous = item.text;
            break;
        }
        history.push(Message {
            role: "assistant",
            content: excerpt(&item.text, 6 * 1024).to_owned(),
        });
        if let Some(input) = item.input {
            history.push(Message {
                role: "user",
                content: excerpt(&input.prompt, 2 * 1024).to_owned(),
            });
        }
        next = item.parent;
    }
    messages.extend(history.into_iter().rev());
    messages.push(Message { role: "user", content: format!(
        "Request:\n{}\n\nProject notes:\n{}\n\nLanguage: {}\nAudience: {}\nPlatform: {}\nTone: {}\nLength or duration: {}\n\nReference materials:\n{}\n\nPrior version:\n{}",
        input.prompt, project.notes, input.language, input.audience, input.platform, input.tone,
        input.length, input.source, excerpt(&previous, 24 * 1024)
    ) });
    Ok(messages)
}

fn excerpt(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit.min(text.len()))]
}

async fn generate(
    State(state): State<Workspace>,
    RoutePath((project, document)): RoutePath<(String, String)>,
    Json(mut input): Json<GenerateInput>,
) -> ApiResult<(StatusCode, Json<RunView>)> {
    let (directory, project, document) = state.document(&project, &document).await?;
    validate_generate(&mut input, document.kind)?;
    let messages = model_messages(&directory, &project, document.kind, &input).await?;
    let endpoint = Endpoint::load().map_err(|error| ApiError::bad(error.to_string()))?;
    let permit = state.capacity.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Các tác vụ viết đang bận. Vui lòng thử lại.".into(),
        )
    })?;
    let view = RunView {
        id: id(),
        status: RunStatus::Generating,
        text: String::new(),
        error: None,
    };
    let status_file = run_path(&directory, &view.id)?;
    let output_file = version_path(&directory, &view.id)?;
    write(&status_file, &view).await?;
    let run = Arc::new(Run {
        doc: directory,
        view: Mutex::new(view.clone()),
        cancel: CancellationToken::new(),
    });
    state
        .runs
        .lock()
        .unwrap()
        .insert(view.id.clone(), run.clone());
    tokio::spawn(async move {
        let _permit = permit;
        let result = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => None,
            result = stream_completion(&state.client, endpoint, messages, &run) => Some(result),
        };
        let mut finished = run.view.lock().unwrap().clone();
        match result {
            Some(Ok(())) => {
                let title = match (document.kind, input.stage) {
                    (Kind::Assistant, _) => "Phản hồi trợ lý",
                    (_, Stage::Topics) => "Ý tưởng bài viết",
                    (_, Stage::Outline) => "Dàn ý",
                    (_, Stage::Draft) => "Bản nháp",
                    (_, Stage::Revise) => "Bản hiệu đính",
                };
                let version = Version {
                    id: finished.id.clone(),
                    text: finished.text.trim().to_owned(),
                    parent: input.parent.clone(),
                    title: title.into(),
                    created_ms: stamp(),
                    input: Some(input),
                };
                match write(&output_file, &version).await {
                    Ok(()) => finished.status = RunStatus::Saved,
                    Err(_) => {
                        finished.status = RunStatus::Failed;
                        finished.error = Some("Không thể lưu phiên bản.".into());
                    }
                }
            }
            Some(Err(error)) => {
                finished.status = RunStatus::Failed;
                finished.error = Some(error.to_string());
            }
            None => finished.status = RunStatus::Cancelled,
        }
        *run.view.lock().unwrap() = finished.clone();
        finished.text.clear();
        if write(&status_file, &finished).await.is_ok() {
            state.runs.lock().unwrap().remove(&finished.id);
        }
    });
    Ok((StatusCode::ACCEPTED, Json(view)))
}

#[derive(Deserialize)]
struct ProviderResult {
    #[serde(default)]
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Option<ProviderMessage>,
    message: Option<ProviderMessage>,
}

#[derive(Deserialize)]
struct ProviderMessage {
    content: Option<String>,
}

fn consume_provider_event(payload: &str, run: &Run) -> Result<()> {
    if payload.is_empty() || payload == "[DONE]" {
        return Ok(());
    }
    let result: ProviderResult =
        serde_json::from_str(payload).context("Dữ liệu trả về từ mô hình không hợp lệ.")?;
    if let Some(choice) = result.choices.into_iter().next()
        && let Some(text) = choice
            .delta
            .or(choice.message)
            .and_then(|message| message.content)
    {
        let mut view = run.view.lock().unwrap();
        ensure!(
            view.text.len().saturating_add(text.len()) <= VERSION_LIMIT,
            "Nội dung do mô hình trả về quá dài."
        );
        view.text.push_str(&text);
    }
    Ok(())
}

async fn stream_completion(
    client: &reqwest::Client,
    endpoint: Endpoint,
    messages: Vec<Message>,
    run: &Run,
) -> Result<()> {
    let mut request = client.post(endpoint.url).json(&serde_json::json!({
        "model": endpoint.model, "messages": messages, "stream": true,
    }));
    if let Some(key) = endpoint.key {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Không thể kết nối dịch vụ viết."))?;
    ensure!(
        response.status().is_success(),
        "Dịch vụ viết trả HTTP {}.",
        response.status().as_u16()
    );
    let streaming = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    let mut chunks = response.bytes_stream();
    let mut pending = Vec::new();
    let mut payload = String::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| anyhow::anyhow!("Kết nối dịch vụ viết bị gián đoạn."))?;
        ensure!(
            pending.len().saturating_add(chunk.len()) <= VERSION_LIMIT * 4,
            "Phản hồi dịch vụ viết quá dài."
        );
        pending.extend_from_slice(&chunk);
        if !streaming {
            continue;
        }
        let mut consumed = 0;
        for line in pending.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            consumed += line.len();
            let data = std::str::from_utf8(line)
                .context("Ký tự trả về không hợp lệ.")?
                .trim_end_matches(['\r', '\n']);
            if data.is_empty() {
                consume_provider_event(&payload, run)?;
                payload.clear();
            } else if let Some(data) = data.strip_prefix("data:") {
                if !payload.is_empty() {
                    payload.push('\n');
                }
                payload.push_str(data.strip_prefix(' ').unwrap_or(data));
                ensure!(
                    payload.len() <= VERSION_LIMIT * 4,
                    "Phản hồi dịch vụ viết quá dài."
                );
            }
        }
        pending.drain(..consumed);
    }
    if streaming {
        consume_provider_event(&payload, run)?;
    } else {
        consume_provider_event(
            std::str::from_utf8(&pending).context("Ký tự trả về không hợp lệ.")?,
            run,
        )?;
    }
    ensure!(
        !run.view.lock().unwrap().text.trim().is_empty(),
        "Mô hình trả về nội dung rỗng."
    );
    Ok(())
}

async fn run_status(
    State(state): State<Workspace>,
    RoutePath((project, document, run)): RoutePath<(String, String, String)>,
) -> ApiResult<Json<RunView>> {
    let (directory, _, _) = state.document(&project, &document).await?;
    let active = state.runs.lock().unwrap().get(local_id(&run)?).cloned();
    if let Some(active) = active.filter(|active| active.doc == directory) {
        return Ok(Json(active.view.lock().unwrap().clone()));
    }
    let mut view: RunView = read(&run_path(&directory, &run)?).await?;
    if view.status == RunStatus::Generating {
        if read::<Version>(&version_path(&directory, &run)?)
            .await
            .is_ok()
        {
            view.status = RunStatus::Saved;
        } else {
            view.status = RunStatus::Failed;
            view.error = Some("Tác vụ bị gián đoạn khi máy chủ dừng.".into());
        }
    }
    Ok(Json(view))
}

async fn cancel_run(
    State(state): State<Workspace>,
    RoutePath((project, document, run)): RoutePath<(String, String, String)>,
) -> ApiResult<StatusCode> {
    let (directory, _, _) = state.document(&project, &document).await?;
    let active = state.runs.lock().unwrap().get(local_id(&run)?).cloned();
    if let Some(active) = active.filter(|active| active.doc == directory) {
        active.cancel.cancel();
        return Ok(StatusCode::ACCEPTED);
    }
    read::<RunView>(&run_path(&directory, &run)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Imported {
    text: String,
}

#[derive(Deserialize)]
struct VideoSource {
    url: String,
}

async fn import_video(
    State(state): State<Workspace>,
    Json(input): Json<VideoSource>,
) -> ApiResult<Json<Imported>> {
    let url = field(&input.url, "đường dẫn video", 8192, true)?;
    crate::media::normalize_video_url(&url)
        .map_err(|_| ApiError::bad("Nhập đường dẫn video từ một nền tảng được hỗ trợ."))?;
    let _permit = state.capacity.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Các tác vụ nhập tư liệu đang bận.".into(),
        )
    })?;
    let temporary = tempfile::tempdir_in(&state.directory).map_err(ApiError::storage)?;
    let captions = timeout(
        Duration::from_secs(90),
        crate::media::preferred_captions(&url, temporary.path(), None),
    )
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::GATEWAY_TIMEOUT,
            "Đọc phụ đề video hết thời gian chờ.".into(),
        )
    })?
    .map_err(|_| {
        ApiError(
            StatusCode::BAD_GATEWAY,
            "Không thể tải phụ đề từ nền tảng video.".into(),
        )
    })?
    .ok_or_else(|| ApiError::bad("Không tìm thấy phụ đề gốc của video."))?;
    let content = fs::read_to_string(captions)
        .await
        .map_err(ApiError::storage)?;
    let cues = crate::subtitle::parse(&content)
        .map_err(|_| ApiError::bad("Phụ đề video không hợp lệ."))?;
    let text = cues
        .into_iter()
        .map(|cue| cue.text)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Json(Imported {
        text: format!("{}\n{}", url, excerpt(&text, SOURCE_LIMIT - url.len() - 1)),
    }))
}

async fn import_document(headers: HeaderMap, mut upload: Multipart) -> ApiResult<Json<Imported>> {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|value| value == "cross-site")
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Yêu cầu phải được gửi từ OpenCreator.".into(),
        ));
    }
    let field = upload
        .next_field()
        .await
        .map_err(ApiError::storage)?
        .ok_or_else(|| ApiError::bad("Chọn một tệp tư liệu."))?;
    if field.name() != Some("file") {
        return Err(ApiError::bad("Chọn một tệp tư liệu."));
    }
    let extension = Path::new(field.file_name().unwrap_or_default())
        .extension()
        .and_then(|item| item.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = field
        .bytes()
        .await
        .map_err(|_| ApiError::bad("Tệp tư liệu vượt giới hạn 8 MB."))?;
    if bytes.len() > IMPORT_LIMIT {
        return Err(ApiError::bad("Tệp tư liệu vượt giới hạn 8 MB."));
    }
    let text = match extension.as_str() {
        "pdf" | "docx" => extract_document(&extension, &bytes)
            .await
            .map_err(|error| ApiError::bad(error.to_string()))?,
        "txt" | "md" | "markdown" | "srt" | "vtt" | "csv" | "json" => {
            String::from_utf8(bytes.to_vec())
                .map_err(|_| ApiError::bad("Tệp văn bản cần sử dụng mã hóa UTF-8."))?
        }
        _ => return Err(ApiError::bad("Định dạng tư liệu chưa được hỗ trợ.")),
    };
    if text.trim().is_empty() {
        return Err(ApiError::bad(
            "Không đọc được nội dung văn bản trong tài liệu.",
        ));
    }
    Ok(Json(Imported {
        text: excerpt(
            text.strip_prefix('\u{feff}').unwrap_or(&text).trim(),
            SOURCE_LIMIT,
        )
        .into(),
    }))
}

async fn extract_document(extension: &str, bytes: &[u8]) -> Result<String> {
    let temporary = tempfile::NamedTempFile::new().context("Không thể tạo tệp tạm cho tư liệu.")?;
    fs::write(temporary.path(), bytes)
        .await
        .context("Không thể ghi tệp tạm cho tư liệu.")?;
    let mut command = if extension == "pdf" {
        let mut command = Command::new("pdftotext");
        command
            .args(["-f", "1", "-l", "50", "-enc", "UTF-8"])
            .arg(temporary.path())
            .arg("-");
        command
    } else {
        let mut command = Command::new("pandoc");
        command
            .args(["--sandbox", "--from=docx", "--to=plain"])
            .arg(temporary.path());
        command
    };
    let mut child = command
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!("Cần pdftotext để đọc PDF hoặc pandoc để đọc DOCX."))?;
    let stdout = child
        .stdout
        .take()
        .context("Không thể đọc nội dung tài liệu.")?;
    let result = timeout(Duration::from_secs(15), async {
        let mut text = Vec::new();
        stdout
            .take((SOURCE_LIMIT + 4) as u64)
            .read_to_end(&mut text)
            .await?;
        if text.len() <= SOURCE_LIMIT {
            ensure!(child.wait().await?.success(), "Không thể đọc tài liệu.");
        }
        Ok::<_, anyhow::Error>(String::from_utf8_lossy(&text).into_owned())
    })
    .await
    .context("Đọc tài liệu hết thời gian chờ.")??;
    Ok(result)
}

fn escape_html(input: &str) -> String {
    let mut safe = String::with_capacity(input.len());
    for character in input.chars() {
        safe.push_str(match character {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&#39;",
            plain => {
                safe.push(plain);
                continue;
            }
        });
    }
    safe
}

fn render_html(text: &str) -> String {
    let mut markup = String::new();
    for block in text.split("\n\n") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lines: Vec<_> = trimmed.lines().collect();
        if lines
            .iter()
            .all(|line| line.starts_with("- ") || line.starts_with("* "))
        {
            markup.push_str("<ul>");
            for line in lines {
                markup.push_str(&format!("<li>{}</li>", escape_html(&line[2..])));
            }
            markup.push_str("</ul>");
        } else {
            for line in lines {
                let count = line.bytes().take_while(|byte| *byte == b'#').count();
                if (1..=6).contains(&count)
                    && let Some(heading) = line[count..].strip_prefix(' ')
                {
                    markup.push_str(&format!("<h{count}>{}</h{count}>", escape_html(heading)));
                } else {
                    markup.push_str(&format!("<p>{}</p>", escape_html(line)));
                }
            }
        }
    }
    markup
}

async fn export_version(
    State(state): State<Workspace>,
    RoutePath((project, document, version, format)): RoutePath<(String, String, String, String)>,
) -> ApiResult<Response> {
    let (directory, _, document) = state.document(&project, &document).await?;
    let version: Version = read(&version_path(&directory, &version)?).await?;
    let (mime, name, body) = match format.as_str() {
        "md" => (
            "text/markdown; charset=utf-8",
            Some("opencreator.md"),
            version.text,
        ),
        "html" | "print" => {
            let title = escape_html(&document.title);
            let preview = format == "print";
            let controls = if preview {
                "<button type=button id=print-document>In hoặc lưu PDF</button>"
            } else {
                ""
            };
            let assets = if preview {
                "<link rel=stylesheet href=/styles.css><link rel=stylesheet href=/workspace.css><script defer src=/workspace.js></script>"
            } else {
                ""
            };
            let body = format!(
                "<!doctype html><html lang=vi><head><meta charset=utf-8><meta name=viewport content='width=device-width, initial-scale=1'><title>{title}</title>{assets}</head><body class=printed>{controls}<article>{}</article></body></html>",
                render_html(&version.text)
            );
            (
                "text/html; charset=utf-8",
                (!preview).then_some("opencreator.html"),
                body,
            )
        }
        _ => return Err(ApiError::missing()),
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_SECURITY_POLICY, ASSET_POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response();
    if let Some(name) = name {
        response.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
                .map_err(ApiError::storage)?,
        );
    }
    Ok(response)
}
