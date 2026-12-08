use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::get,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Semaphore, watch},
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const PROFILE: &str = "opencreator-agent";
const TEXT_LIMIT: usize = 160 * 1024;
const MAX_FRAME: usize = 1024 * 1024;
const MAX_ACTIVITY: usize = 100;
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(5);
const RUN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self'";

#[derive(Clone)]
struct Agent {
    data: PathBuf,
    home: PathBuf,
    active: Arc<Mutex<HashMap<PathBuf, Arc<Running>>>>,
    capacity: Arc<Semaphore>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Project {
    id: String,
    title: String,
    created_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Thread {
    id: String,
    title: String,
    created_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct ThreadFile {
    thread: Thread,
    codex_id: Option<String>,
}

#[derive(Deserialize)]
struct Title {
    title: String,
}

#[derive(Deserialize)]
struct Attachment {
    name: String,
    text: String,
}

#[derive(Deserialize)]
struct Prompt {
    text: String,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    use_memory: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Starting,
    Running,
    Cancelling,
    Completed,
    Cancelled,
    Failed,
}

impl Status {
    fn final_state(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Activity {
    kind: String,
    label: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Run {
    id: String,
    prompt: String,
    created_ms: u64,
    status: Status,
    output: String,
    summary: String,
    activity: Vec<Activity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct Running {
    run: Mutex<Run>,
    version: watch::Sender<u64>,
    cancel: CancellationToken,
}

impl Running {
    fn update(&self, edit: impl FnOnce(&mut Run)) {
        edit(&mut self.run.lock().unwrap());
        self.version
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    fn snapshot(&self) -> Run {
        self.run.lock().unwrap().clone()
    }

    fn event(&self, kind: &str, label: &str) {
        self.update(|run| {
            if run.activity.len() == MAX_ACTIVITY {
                run.activity.remove(0);
            }
            run.activity.push(Activity {
                kind: kind.into(),
                label: label.into(),
            });
        });
    }
}

pub fn routes(data: PathBuf) -> Result<Router> {
    let directory = data.join("agent");
    // Keep the runner apart from the optional MCP configuration managed by the app.
    let home = directory.join("codex-runtime");
    std::fs::create_dir_all(&home).context("create private Codex home")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::create_dir_all(directory.join("projects")).context("create Agent projects")?;
    let state = Agent {
        data,
        home,
        active: Arc::default(),
        capacity: Arc::new(Semaphore::new(2)),
    };
    Ok(Router::new()
        .route("/agent", get(|| async { crate::ui::studio("/agent") }))
        .route(
            "/agent.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/agent.js"),
                )
            }),
        )
        .route(
            "/agent.css",
            get(|| async { asset("text/css; charset=utf-8", include_str!("../web/agent.css")) }),
        )
        .route("/api/agent/projects", get(projects).post(new_project))
        .route(
            "/api/agent/projects/{project}/files",
            get(files).post(attach),
        )
        .route(
            "/api/agent/projects/{project}/threads",
            get(threads).post(new_thread),
        )
        .route(
            "/api/agent/projects/{project}/threads/{thread}/runs",
            get(runs).post(start),
        )
        .route(
            "/api/agent/projects/{project}/threads/{thread}/runs/{run}",
            get(run_status).delete(cancel),
        )
        .route(
            "/api/agent/projects/{project}/threads/{thread}/runs/{run}/events",
            get(events),
        )
        .with_state(state))
}

fn asset(mime: &'static str, content: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        content,
    )
}

#[derive(Debug)]
struct AgentError(StatusCode, String);
type Api<T> = std::result::Result<T, AgentError>;

impl AgentError {
    fn input(text: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, text.into())
    }
    fn missing() -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "Không tìm thấy dự án, hội thoại hoặc tác vụ.".into(),
        )
    }
    fn storage(_: impl std::fmt::Display) -> Self {
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Không thể lưu hoặc đọc dữ liệu Agent.".into(),
        )
    }
}

impl IntoResponse for AgentError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn require_id(value: &str) -> Api<&str> {
    if value.len() == 36 && Uuid::parse_str(value).is_ok() {
        Ok(value)
    } else {
        Err(AgentError::missing())
    }
}

fn fresh_id() -> String {
    Uuid::new_v4().to_string()
}

fn stamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn text_field(value: &str, limit: usize, message: &str) -> Api<String> {
    let text = value.trim();
    if text.is_empty() || text.len() > limit {
        Err(AgentError::input(message))
    } else {
        Ok(text.into())
    }
}

fn storage_outcome(error: std::io::Error) -> AgentError {
    if error.kind() == ErrorKind::NotFound {
        AgentError::missing()
    } else {
        AgentError::storage(error)
    }
}

async fn read<T: DeserializeOwned>(file: &Path) -> Api<T> {
    serde_json::from_slice(&fs::read(file).await.map_err(storage_outcome)?)
        .map_err(AgentError::storage)
}

async fn write<T: Serialize>(file: &Path, value: &T) -> Api<()> {
    write_bytes(
        file,
        serde_json::to_vec(value).map_err(AgentError::storage)?,
        true,
    )
    .await
}

async fn write_bytes(file: &Path, value: Vec<u8>, replace: bool) -> Api<()> {
    let file = file.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(file.parent().context("missing parent")?)?;
        temp.write_all(&value)?;
        if replace {
            temp.persist(file)?;
        } else {
            temp.persist_noclobber(file)?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(AgentError::storage)?
    .map_err(|error| {
        if error
            .downcast_ref::<tempfile::PersistError>()
            .is_some_and(|error| error.error.kind() == ErrorKind::AlreadyExists)
        {
            AgentError(
                StatusCode::CONFLICT,
                "Tệp cùng tên đã có trong dự án.".into(),
            )
        } else {
            AgentError::storage(error)
        }
    })
}

async fn records<T: DeserializeOwned>(directory: &Path, filename: &str) -> Api<Vec<T>> {
    let mut entries = fs::read_dir(directory).await.map_err(storage_outcome)?;
    let mut output = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(AgentError::storage)? {
        if require_id(&entry.file_name().to_string_lossy()).is_ok() {
            match read(&entry.path().join(filename)).await {
                Ok(record) => output.push(record),
                Err(error) if error.0 == StatusCode::NOT_FOUND => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(output)
}

impl Agent {
    fn root(&self) -> PathBuf {
        self.data.join("agent/projects")
    }

    async fn project(&self, id: &str) -> Api<PathBuf> {
        let path = self.root().join(require_id(id)?);
        read::<Project>(&path.join("project.json")).await?;
        Ok(path)
    }

    async fn thread(&self, project: &str, thread: &str) -> Api<(PathBuf, ThreadFile)> {
        let path = self
            .project(project)
            .await?
            .join("threads")
            .join(require_id(thread)?);
        let record = read(&path.join("thread.json")).await?;
        Ok((path, record))
    }

    fn running(&self, path: &Path) -> Option<Arc<Running>> {
        self.active.lock().unwrap().get(path).cloned()
    }
}

async fn projects(State(agent): State<Agent>) -> Api<Json<Vec<Project>>> {
    let mut projects: Vec<Project> = records(&agent.root(), "project.json").await?;
    projects.sort_by_key(|project| std::cmp::Reverse(project.created_ms));
    Ok(Json(projects))
}

async fn new_project(
    State(agent): State<Agent>,
    Json(input): Json<Title>,
) -> Api<(StatusCode, Json<Project>)> {
    let project = Project {
        id: fresh_id(),
        title: text_field(&input.title, 240, "Nhập tên dự án hợp lệ.")?,
        created_ms: stamp(),
    };
    let path = agent.root().join(&project.id);
    fs::create_dir_all(path.join("threads"))
        .await
        .map_err(AgentError::storage)?;
    fs::create_dir(path.join("files"))
        .await
        .map_err(AgentError::storage)?;
    write(&path.join("project.json"), &project).await?;
    Ok((StatusCode::CREATED, Json(project)))
}

async fn threads(
    State(agent): State<Agent>,
    RoutePath(project): RoutePath<String>,
) -> Api<Json<Vec<Thread>>> {
    let path = agent.project(&project).await?;
    let mut list = records::<ThreadFile>(&path.join("threads"), "thread.json")
        .await?
        .into_iter()
        .map(|record| record.thread)
        .collect::<Vec<_>>();
    list.sort_by_key(|thread| std::cmp::Reverse(thread.created_ms));
    Ok(Json(list))
}

async fn new_thread(
    State(agent): State<Agent>,
    RoutePath(project): RoutePath<String>,
    Json(input): Json<Title>,
) -> Api<(StatusCode, Json<Thread>)> {
    let project_path = agent.project(&project).await?;
    let thread = Thread {
        id: fresh_id(),
        title: text_field(&input.title, 240, "Nhập tên hội thoại hợp lệ.")?,
        created_ms: stamp(),
    };
    let path = project_path.join("threads").join(&thread.id);
    fs::create_dir_all(path.join("runs"))
        .await
        .map_err(AgentError::storage)?;
    write(
        &path.join("thread.json"),
        &ThreadFile {
            thread: thread.clone(),
            codex_id: None,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(thread)))
}

fn attachment_name(name: &str) -> Api<&str> {
    let name = name.trim();
    let safe = !name.is_empty()
        && name.len() <= 160
        && !name.starts_with('.')
        && !name
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\' | ':'));
    let allowed = Path::new(name)
        .extension()
        .and_then(|part| part.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "txt"
                    | "md"
                    | "csv"
                    | "json"
                    | "srt"
                    | "vtt"
                    | "html"
                    | "rs"
                    | "py"
                    | "js"
                    | "ts"
                    | "go"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "css"
                    | "sql"
                    | "tsx"
                    | "jsx"
                    | "java"
                    | "c"
                    | "h"
                    | "cpp"
                    | "hpp"
                    | "swift"
                    | "kt"
                    | "sh"
                    | "log"
                    | "xml"
            )
        });
    if safe && allowed {
        Ok(name)
    } else {
        Err(AgentError::input(
            "Chọn một tệp văn bản UTF-8 có tên và phần mở rộng hợp lệ.",
        ))
    }
}

async fn files(
    State(agent): State<Agent>,
    RoutePath(project): RoutePath<String>,
) -> Api<Json<Vec<String>>> {
    let path = agent.project(&project).await?.join("files");
    let mut entries = fs::read_dir(path).await.map_err(storage_outcome)?;
    let mut names = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(AgentError::storage)? {
        if entry
            .file_type()
            .await
            .map_err(AgentError::storage)?
            .is_file()
        {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort_unstable();
    Ok(Json(names))
}

async fn attach(
    State(agent): State<Agent>,
    RoutePath(project): RoutePath<String>,
    Json(input): Json<Attachment>,
) -> Api<StatusCode> {
    let path = agent.project(&project).await?.join("files");
    let name = attachment_name(&input.name)?;
    if input.text.len() > 700 * 1024 {
        return Err(AgentError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Tệp văn bản vượt 700 KiB.".into(),
        ));
    }
    write_bytes(&path.join(name), input.text.into_bytes(), false).await?;
    Ok(StatusCode::CREATED)
}

fn run_file(path: &Path, id: &str) -> Api<PathBuf> {
    Ok(path.join("runs").join(require_id(id)?).join("run.json"))
}

fn recovered(mut run: Run) -> Run {
    if !run.status.final_state() {
        run.status = Status::Failed;
        run.error = Some("Tác vụ bị gián đoạn khi máy chủ dừng.".into());
    }
    run
}

async fn runs(
    State(agent): State<Agent>,
    RoutePath((project, thread)): RoutePath<(String, String)>,
) -> Api<Json<Vec<Run>>> {
    let (path, _) = agent.thread(&project, &thread).await?;
    let active = agent.running(&path).map(|running| running.snapshot());
    let mut history = records::<Run>(&path.join("runs"), "run.json")
        .await?
        .into_iter()
        .map(recovered)
        .collect::<Vec<_>>();
    if let Some(active) = active {
        history.retain(|run| run.id != active.id);
        history.push(active);
    }
    history.sort_by_key(|run| run.created_ms);
    Ok(Json(history))
}

fn executable() -> Result<PathBuf> {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let configured =
        std::env::var_os("OPENCREATOR_CODEX_BIN").unwrap_or_else(|| OsString::from("codex"));
    let candidate = PathBuf::from(configured);
    let choices = if candidate.components().count() > 1 {
        vec![candidate]
    } else {
        std::env::split_paths(&paths)
            .map(|part| part.join(&candidate))
            .collect()
    };
    choices
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .find(|path| path.is_file())
        .context("Không tìm thấy Codex CLI. Cài đặt Codex hoặc đặt OPENCREATOR_CODEX_BIN.")
}

async fn start(
    State(agent): State<Agent>,
    RoutePath((project, thread)): RoutePath<(String, String)>,
    Json(input): Json<Prompt>,
) -> Api<(StatusCode, Json<Run>)> {
    let (path, _) = agent.thread(&project, &thread).await?;
    let prompt = text_field(&input.text, 48 * 1024, "Nhập tin nhắn không quá 48 KiB.")?;
    if input.skills.len() > crate::extensions::MAX_AGENT_SKILLS {
        return Err(AgentError::input("Chọn tối đa 4 kỹ năng mỗi tác vụ."));
    }
    let extra = if input.use_memory || !input.skills.is_empty() {
        crate::extensions::agent_context(
            &agent.data,
            &project,
            Some(&thread),
            &input.skills,
            input.use_memory,
        )
        .map_err(|_| AgentError::input("Không thể nạp kỹ năng hoặc bộ nhớ đã chọn."))?
    } else {
        String::new()
    };
    let executable = executable()
        .map_err(|error| AgentError(StatusCode::SERVICE_UNAVAILABLE, error.to_string()))?;
    let permit = agent.capacity.clone().try_acquire_owned().map_err(|_| {
        AgentError(
            StatusCode::TOO_MANY_REQUESTS,
            "Agent đang xử lý hai tác vụ. Thử lại sau.".into(),
        )
    })?;
    let initial = Run {
        id: fresh_id(),
        prompt,
        created_ms: stamp(),
        status: Status::Starting,
        output: String::new(),
        summary: String::new(),
        activity: vec![],
        error: None,
    };
    let running = Arc::new(Running {
        run: Mutex::new(initial.clone()),
        version: watch::channel(0).0,
        cancel: CancellationToken::new(),
    });
    {
        let mut active = agent.active.lock().unwrap();
        if active.contains_key(&path) {
            return Err(AgentError(
                StatusCode::CONFLICT,
                "Hội thoại đang có một tác vụ.".into(),
            ));
        }
        active.insert(path.clone(), running.clone());
    }
    let run_directory = path.join("runs").join(&initial.id);
    let record_file = run_directory.join("run.json");
    let preparation = async {
        let record = read(&path.join("thread.json")).await?;
        fs::create_dir(&run_directory)
            .await
            .map_err(AgentError::storage)?;
        write(&record_file, &initial).await?;
        Ok::<_, AgentError>(record)
    }
    .await;
    let record = match preparation {
        Ok(record) => record,
        Err(error) => {
            agent.active.lock().unwrap().remove(&path);
            return Err(error);
        }
    };
    let work = agent.root().join(&project).join("files");
    tokio::spawn(async move {
        let _permit = permit;
        let result = run_codex(&agent, &running, &executable, &work, &path, record, extra).await;
        let mut final_run = running.snapshot();
        match result {
            Ok(status) => final_run.status = status,
            Err(error) => {
                final_run.status = if running.cancel.is_cancelled() {
                    Status::Cancelled
                } else {
                    Status::Failed
                };
                if final_run.status == Status::Failed {
                    final_run.error = Some(error.to_string());
                }
            }
        }
        if write(&record_file, &final_run).await.is_err() {
            final_run.status = Status::Failed;
            final_run.error = Some("Không thể lưu kết quả Codex.".into());
        }
        running.update(|run| *run = final_run);
        agent.active.lock().unwrap().remove(&path);
    });
    Ok((StatusCode::ACCEPTED, Json(initial)))
}

async fn run_status(
    State(agent): State<Agent>,
    RoutePath((project, thread, run)): RoutePath<(String, String, String)>,
) -> Api<Json<Run>> {
    let (path, _) = agent.thread(&project, &thread).await?;
    if let Some(active) = agent
        .running(&path)
        .map(|active| active.snapshot())
        .filter(|active| active.id == run)
    {
        return Ok(Json(active));
    }
    Ok(Json(recovered(read(&run_file(&path, &run)?).await?)))
}

async fn cancel(
    State(agent): State<Agent>,
    RoutePath((project, thread, run)): RoutePath<(String, String, String)>,
) -> Api<StatusCode> {
    let (path, _) = agent.thread(&project, &thread).await?;
    if let Some(active) = agent
        .running(&path)
        .filter(|active| active.snapshot().id == run)
    {
        active.cancel.cancel();
        return Ok(StatusCode::ACCEPTED);
    }
    read::<Run>(&run_file(&path, &run)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn events(
    State(agent): State<Agent>,
    RoutePath((project, thread, run)): RoutePath<(String, String, String)>,
) -> Api<Response> {
    let (path, _) = agent.thread(&project, &thread).await?;
    if let Some(active) = agent
        .running(&path)
        .filter(|active| active.snapshot().id == run)
    {
        let receiver = active.version.subscribe();
        let stream = futures_util::stream::unfold(
            (active, receiver, true, false),
            |(active, mut receiver, first, finished)| async move {
                if finished {
                    return None;
                }
                if !first {
                    receiver.changed().await.ok()?;
                    sleep(Duration::from_millis(45)).await;
                    receiver.borrow_and_update();
                }
                let run = active.snapshot();
                let done = run.status.final_state();
                let event = Event::default().event("run").json_data(run).ok()?;
                Some((
                    Ok::<Event, std::convert::Infallible>(event),
                    (active, receiver, false, done),
                ))
            },
        );
        return Ok(Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }
    let terminal = recovered(read(&run_file(&path, &run)?).await?);
    let event = Event::default()
        .event("run")
        .json_data(terminal)
        .map_err(AgentError::storage)?;
    Ok(Sse::new(futures_util::stream::iter([Ok::<
        Event,
        std::convert::Infallible,
    >(event)]))
    .into_response())
}

struct Rpc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    buffered: Vec<u8>,
}

impl Rpc {
    fn spawn(executable: &Path, home: &Path, work: &Path) -> Result<Self> {
        let absolute_file = |path: &Path| -> Result<String> {
            serde_json::to_string(path.to_str().context("Đường dẫn Codex phải dùng UTF-8.")?)
                .context("Đường dẫn Codex không hợp lệ.")
        };
        let profile = format!(
            "permissions.{PROFILE}.filesystem={{\":minimal\"=\"read\", {}=\"read\", {}=\"read\"}}",
            absolute_file(work)?,
            absolute_file(executable)?
        );
        let mut command = Command::new(executable);
        command
            .args([
                "app-server",
                "--stdio",
                "--strict-config",
                "-c",
                "default_permissions=\"opencreator-agent\"",
                "-c",
                &profile,
                "-c",
                "permissions.opencreator-agent.network.enabled=false",
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "web_search=\"disabled\"",
                "-c",
                "mcp_servers={}",
                "-c",
                "shell_environment_policy.inherit=\"none\"",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "image_generation",
                "--disable",
                "skill_mcp_dependency_install",
                "--disable",
                "standalone_web_search",
            ])
            .current_dir(work)
            .env_clear()
            .env("CODEX_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for name in [
            "PATH",
            "LANG",
            "LC_ALL",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "SSL_CERTIFICATE_FILE",
            "CURL_CA_BUNDLE",
            "REQUESTS_CA_BUNDLE",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        if let Some(key) = std::env::var_os("OPENCREATOR_CODEX_API_KEY") {
            command.env("OPENAI_API_KEY", key);
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|_| anyhow::anyhow!("Không thể khởi động Codex app-server."))?;
        let stdin = child
            .stdin
            .take()
            .context("Không mở được luồng ghi Codex.")?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .context("Không mở được luồng đọc Codex.")?,
        );
        Ok(Self {
            child,
            stdin,
            stdout,
            buffered: Vec::new(),
        })
    }

    async fn send(&mut self, frame: Value) -> Result<()> {
        let mut frame = serde_json::to_vec(&frame).context("Tin nhắn Codex không hợp lệ.")?;
        ensure!(frame.len() < MAX_FRAME, "Tin nhắn Codex quá lớn.");
        frame.push(b'\n');
        self.stdin
            .write_all(&frame)
            .await
            .map_err(|_| anyhow::anyhow!("Mất kết nối đến Codex app-server."))
    }

    async fn receive(&mut self) -> Result<Value> {
        loop {
            let bytes = self
                .stdout
                .fill_buf()
                .await
                .map_err(|_| anyhow::anyhow!("Không đọc được phản hồi Codex."))?;
            ensure!(
                !bytes.is_empty(),
                "Codex app-server dừng trước khi hoàn tất. Kiểm tra phiên bản CLI và đăng nhập trong thư mục Codex riêng."
            );
            let newline = bytes.iter().position(|byte| *byte == b'\n');
            let count = newline.map_or(bytes.len(), |index| index + 1);
            ensure!(
                self.buffered.len() + count <= MAX_FRAME,
                "Khung phản hồi Codex vượt giới hạn."
            );
            self.buffered.extend_from_slice(&bytes[..count]);
            self.stdout.consume(count);
            if newline.is_none() {
                continue;
            }
            if self.buffered.iter().all(u8::is_ascii_whitespace) {
                self.buffered.clear();
                continue;
            }
            let frame =
                serde_json::from_slice(&self.buffered).context("Phản hồi Codex không hợp lệ.");
            self.buffered.clear();
            return frame;
        }
    }

    async fn reply(
        &mut self,
        wanted: u64,
        label: &str,
        session: &mut Conversation<'_>,
    ) -> Result<Value> {
        loop {
            let frame = self.receive().await?;
            if frame.get("method").is_none()
                && frame.get("id").and_then(Value::as_u64) == Some(wanted)
            {
                ensure!(
                    frame.get("error").is_none(),
                    "Codex không thể {label}. Kiểm tra phiên bản CLI và cấu hình đăng nhập trong thư mục Codex riêng."
                );
                return frame
                    .get("result")
                    .cloned()
                    .context("Phản hồi Codex thiếu nội dung.");
            }
            self.notice(frame, session).await?;
        }
    }

    async fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        label: &str,
        session: &mut Conversation<'_>,
    ) -> Result<Value> {
        timeout(SETUP_TIMEOUT, async {
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await?;
            self.reply(id, label, session).await
        })
        .await
        .context("Codex app-server hết thời gian chờ.")?
    }

    async fn notice(&mut self, mut frame: Value, session: &mut Conversation<'_>) -> Result<()> {
        let Some(method) = frame["method"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        if let Some(id) = frame
            .get("id")
            .filter(|value| value.is_string() || value.is_number())
        {
            if let Some(result) = denied(&method) {
                session.running.event(
                    "denied",
                    "Một yêu cầu công cụ đã bị từ chối bởi quyền chỉ đọc.",
                );
                self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}))
                    .await?;
            } else {
                self.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Request unavailable in this profile"}})).await?;
            }
            return Ok(());
        }
        session.update(&method, frame["params"].take());
        Ok(())
    }

    async fn stop(mut self) {
        let pid = self.child.id();
        let _ = timeout(Duration::from_millis(250), self.stdin.shutdown()).await;
        drop(self.stdin);
        if let Ok(Ok(_)) = timeout(Duration::from_millis(600), self.child.wait()).await {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = pid {
            // This child owns a new process group. A signal sent to its negative PID
            // covers subprocesses created by sandbox tools during an interrupted turn.
            let _ = timeout(
                Duration::from_millis(500),
                Command::new("kill")
                    .args(["-KILL", "--", &format!("-{pid}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .status(),
            )
            .await;
        }
        #[cfg(not(unix))]
        let _ = pid;
        let _ = self.child.kill().await;
    }
}

fn denied(method: &str) -> Option<Value> {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({"decision": "decline"}))
        }
        "execCommandApproval" | "applyPatchApproval" => Some(json!({"decision": "denied"})),
        "item/permissions/requestApproval" => Some(json!({"permissions": {}, "scope": "turn"})),
        "mcpServer/elicitation/request" => {
            Some(json!({"action": "decline", "content": null, "_meta": null}))
        }
        "item/tool/requestUserInput" => Some(json!({"answers": {}})),
        "item/tool/call" => Some(json!({"contentItems": [], "success": false})),
        _ => None,
    }
}

struct Conversation<'a> {
    running: &'a Running,
    thread: String,
    turn: String,
    terminal: Option<Status>,
    failure: Option<String>,
    message_start: Option<(String, usize)>,
    pending_notices: VecDeque<(String, Value)>,
}

fn capped(output: &mut String, text: &str) {
    let budget = TEXT_LIMIT.saturating_sub(output.len());
    output.push_str(&text[..text.floor_char_boundary(text.len().min(budget))]);
}

impl Conversation<'_> {
    fn update(&mut self, method: &str, params: Value) {
        if self.thread.is_empty() || params["threadId"].as_str() != Some(&self.thread) {
            return;
        }
        if self.turn.is_empty() {
            // Resume can replay an older turn before the requested turn's response.
            if matches!(
                method,
                "turn/completed"
                    | "item/agentMessage/delta"
                    | "item/reasoning/summaryTextDelta"
                    | "item/started"
                    | "item/completed"
            ) {
                if self.pending_notices.len() == 32 {
                    self.pending_notices.pop_front();
                }
                self.pending_notices.push_back((method.into(), params));
            }
            return;
        }
        let reported_turn = params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str());
        if reported_turn != Some(&self.turn) {
            return;
        }
        match method {
            "turn/completed" => {
                self.terminal = match params["turn"]["status"].as_str() {
                    Some("completed") => Some(Status::Completed),
                    Some("interrupted") => Some(Status::Cancelled),
                    Some("failed") => Some(Status::Failed),
                    _ => None,
                };
                self.failure = params["turn"]["error"]["message"]
                    .as_str()
                    .map(|message| message.trim().chars().take(300).collect::<String>())
                    .filter(|message| !message.is_empty());
            }
            "item/agentMessage/delta" => {
                let id = params["itemId"].as_str().unwrap_or_default();
                if let Some(text) = params["delta"].as_str() {
                    self.running.update(|run| {
                        if self
                            .message_start
                            .as_ref()
                            .is_none_or(|(current, _)| current != id)
                        {
                            if !run.output.is_empty() {
                                capped(&mut run.output, "\n\n");
                            }
                            self.message_start = Some((id.into(), run.output.len()));
                        }
                        capped(&mut run.output, text);
                    });
                }
            }
            "item/reasoning/summaryTextDelta" => {
                if let Some(text) = params["delta"].as_str() {
                    self.running.update(|run| capped(&mut run.summary, text));
                }
            }
            "item/started" | "item/completed" => {
                let item = &params["item"];
                let started = method == "item/started";
                match item["type"].as_str() {
                    Some("agentMessage") if !started => {
                        if let Some(text) = item["text"].as_str() {
                            let id = item["id"].as_str().unwrap_or_default();
                            self.running.update(|run| {
                                if let Some((_, start)) = self
                                    .message_start
                                    .take()
                                    .filter(|(current, _)| current == id)
                                {
                                    run.output.truncate(start);
                                } else if !run.output.is_empty() {
                                    capped(&mut run.output, "\n\n");
                                }
                                capped(&mut run.output, text);
                            });
                        }
                    }
                    Some("commandExecution") => self.running.event(
                        "command",
                        if started {
                            "Đang sử dụng công cụ đọc trong môi trường giới hạn."
                        } else {
                            "Công cụ đã kết thúc."
                        },
                    ),
                    Some("reasoning") if started => {
                        self.running.event("reasoning", "Đang phân tích yêu cầu.")
                    }
                    Some("fileChange") => self.running.event(
                        "file",
                        if started {
                            "Codex đã gửi sự kiện liên quan đến tệp."
                        } else {
                            "Sự kiện tệp đã kết thúc."
                        },
                    ),
                    Some("mcpToolCall" | "dynamicToolCall") => self.running.event(
                        "tool",
                        if started {
                            "Đã nhận sự kiện bắt đầu công cụ."
                        } else {
                            "Đã nhận sự kiện kết thúc công cụ."
                        },
                    ),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

async fn run_codex(
    agent: &Agent,
    running: &Running,
    executable: &Path,
    work: &Path,
    thread_path: &Path,
    thread: ThreadFile,
    context: String,
) -> Result<Status> {
    let mut rpc = Rpc::spawn(executable, &agent.home, work)?;
    let result = protocol(&mut rpc, running, work, thread_path, thread, context).await;
    rpc.stop().await;
    result
}

async fn protocol(
    rpc: &mut Rpc,
    running: &Running,
    work: &Path,
    thread_path: &Path,
    mut thread: ThreadFile,
    context: String,
) -> Result<Status> {
    let mut session = Conversation {
        running,
        thread: String::new(),
        turn: String::new(),
        terminal: None,
        failure: None,
        message_start: None,
        pending_notices: VecDeque::new(),
    };
    let startup = async {
        rpc.request(1, "initialize", json!({
            "clientInfo": {"name": "opencreator_agent", "title": "OpenCreator Agent", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true},
        }), "khởi tạo kết nối", &mut session).await?;
        rpc.send(json!({"jsonrpc": "2.0", "method": "initialized"}))
            .await?;
        let configuration = rpc
            .request(
                5,
                "config/read",
                json!({"includeLayers": false}),
                "kiểm tra quyền",
                &mut session,
            )
            .await?;
        let mcp_safe = configuration["config"]["mcp_servers"]
            .as_object()
            .is_none_or(|servers| {
                servers
                    .values()
                    .all(|server| server["enabled"].as_bool() == Some(false))
            });
        ensure!(
            mcp_safe,
            "Tắt các máy chủ MCP trong thư mục chạy Codex riêng trước khi mở hội thoại chỉ đọc."
        );
        let mut params = json!({"cwd": work, "permissions": PROFILE, "approvalPolicy": "never", "approvalsReviewer": "user"});
        let method = if let Some(id) = thread.codex_id.as_ref() {
            params["threadId"] = json!(id);
            params["excludeTurns"] = json!(true);
            "thread/resume"
        } else {
            params["ephemeral"] = json!(false);
            params["serviceName"] = json!("opencreator-agent");
            "thread/start"
        };
        let result = rpc
            .request(2, method, params, "mở hội thoại", &mut session)
            .await?;
        ensure!(
            result["activePermissionProfile"]["id"].as_str() == Some(PROFILE)
                && result["approvalPolicy"].as_str() == Some("never")
                && result["sandbox"]["type"].as_str() == Some("readOnly")
                && result["sandbox"]["networkAccess"].as_bool() == Some(false),
            "Codex CLI không kích hoạt được quyền chỉ đọc và giới hạn mạng."
        );
        let cwd = result["cwd"]
            .as_str()
            .context("Codex không xác nhận thư mục dự án.")?;
        ensure!(
            Path::new(cwd) == work,
            "Codex không xác nhận thư mục dự án."
        );
        let id = result["thread"]["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
            .context("Codex không trả về ID hội thoại.")?;
        ensure!(
            thread
                .codex_id
                .as_deref()
                .is_none_or(|previous| previous == id),
            "Mã hội thoại Codex đã đổi."
        );
        session.thread = id.into();
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        biased;
        _ = running.cancel.cancelled() => return Ok(Status::Cancelled),
        result = startup => result?,
    }
    let prompt = running.snapshot().prompt;
    let text = if context.is_empty() {
        prompt
    } else {
        format!("{prompt}\n\nBối cảnh được chọn cho lượt này:\n{context}")
    };
    let params = json!({"threadId": session.thread, "cwd": work, "permissions": PROFILE, "approvalPolicy": "never", "approvalsReviewer": "user",
        "input": [{"type": "text", "text": text, "text_elements": []}]});
    let turn = tokio::select! {
        biased;
        _ = running.cancel.cancelled() => return interrupt(rpc, &mut session).await,
        result = rpc.request(3, "turn/start", params, "bắt đầu lượt", &mut session) => result?,
    };
    let id = turn["turn"]["id"]
        .as_str()
        .context("Codex không trả về ID lượt chạy.")?;
    session.turn = id.into();
    for (method, params) in std::mem::take(&mut session.pending_notices) {
        session.update(&method, params);
    }
    if thread.codex_id.is_none() {
        thread.codex_id = Some(session.thread.clone());
        write(&thread_path.join("thread.json"), &thread)
            .await
            .map_err(|_| anyhow::anyhow!("Không thể lưu ID hội thoại Codex."))?;
    }
    running.update(|run| run.status = Status::Running);
    let deadline = Instant::now() + RUN_TIMEOUT;
    while session.terminal.is_none() {
        let frame = tokio::select! {
            biased;
            _ = running.cancel.cancelled() => return interrupt(rpc, &mut session).await,
            _ = tokio::time::sleep_until(deadline) => {
                let _ = interrupt(rpc, &mut session).await;
                anyhow::bail!("Lượt Codex vượt quá thời gian tối đa.");
            }
            frame = rpc.receive() => frame?,
        };
        rpc.notice(frame, &mut session).await?;
    }
    let outcome = session.terminal.unwrap_or(Status::Failed);
    if outcome == Status::Failed {
        match session.failure {
            Some(reason) => anyhow::bail!("Lượt Codex thất bại: {reason}"),
            None => anyhow::bail!(
                "Lượt Codex thất bại. Kiểm tra cấu hình và quyền sử dụng mô hình rồi thử lại."
            ),
        }
    }
    Ok(outcome)
}

async fn interrupt(rpc: &mut Rpc, session: &mut Conversation<'_>) -> Result<Status> {
    session
        .running
        .update(|run| run.status = Status::Cancelling);
    if !session.turn.is_empty() && session.terminal.is_none() {
        let _ = timeout(INTERRUPT_TIMEOUT, async {
            rpc.send(json!({"jsonrpc": "2.0", "id": 4, "method": "turn/interrupt", "params": {"threadId": session.thread, "turnId": session.turn}})).await?;
            while session.terminal.is_none() {
                let frame = rpc.receive().await?;
                rpc.notice(frame, session).await?;
            }
            Ok::<(), anyhow::Error>(())
        }).await;
    }
    Ok(Status::Cancelled)
}
