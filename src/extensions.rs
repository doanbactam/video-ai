use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::server::asset;

const NOTES_LIMIT: usize = 12_000;
const SKILL_LIMIT: usize = 8_000;
const BUILT_INS: &[(&str, &str, &str)] = &[
    (
        "media",
        "Tải video và âm thanh",
        "Inspect a supported media link with opencreator inspect, then use opencreator download. Use only media the user is authorized to access.",
    ),
    (
        "subtitles",
        "Tạo và dịch phụ đề",
        "Use opencreator run with the input video or audio, optional --captions and --target. Preserve timeline precision and review the output.",
    ),
    (
        "dubbing",
        "Lồng tiếng",
        "Use opencreator tts for standalone text or timed captions. Use opencreator run --dub for a source video and optional translated captions.",
    ),
    (
        "render",
        "Kết xuất ngang và dọc",
        "Use opencreator render with existing video and subtitle files. Choose --layout horizontal or vertical.",
    ),
];

#[derive(Clone)]
struct Store(PathBuf, PathBuf);

#[derive(Clone, Serialize, Deserialize)]
struct Skill {
    id: String,
    title: String,
    description: String,
    #[serde(default)]
    managed: bool,
    body: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Note {
    id: String,
    title: String,
    text: String,
    project: Option<String>,
    thread: Option<String>,
    #[serde(default)]
    include_in_agent: bool,
}

#[derive(Deserialize, Default)]
struct Scope {
    project: Option<String>,
    thread: Option<String>,
}

pub fn routes(data: PathBuf, _bind: SocketAddr) -> Result<Router> {
    let root = data.join("extensions");
    let codex = data.join("agent").join("codex");
    std::fs::create_dir_all(root.join("skills"))?;
    std::fs::create_dir_all(root.join("memory"))?;
    Ok(Router::new()
        .route(
            "/extensions",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_bytes!("../web/extensions.html"),
                )
            }),
        )
        .route(
            "/extensions.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/extensions.js"),
                )
            }),
        )
        .route("/api/extensions/skills", get(list_skills).post(add_skill))
        .route(
            "/api/extensions/skills/{id}",
            axum::routing::delete(remove_skill),
        )
        .route("/api/extensions/memory", get(list_notes).post(add_note))
        .route(
            "/api/extensions/memory/{id}",
            axum::routing::put(update_note).delete(remove_note),
        )
        .layer(DefaultBodyLimit::max(32 * 1024))
        .route("/api/extensions/mcp", get(mcp_inventory))
        .with_state(Store(root, codex)))
}

fn built_ins() -> impl Iterator<Item = Skill> {
    BUILT_INS.iter().map(|(id, title, description)| Skill {
        id: (*id).into(),
        title: (*title).into(),
        description: (*description).into(),
        managed: false,
        body: format!("# {title}\n\n{description}"),
    })
}

fn slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 80
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
}

fn uuid(value: &str) -> Result<String> {
    Ok(Uuid::parse_str(value)?.to_string())
}

fn validate_scope(project: Option<&str>, thread: Option<&str>) -> Result<()> {
    ensure!(
        thread.is_none() || project.is_some(),
        "Bộ nhớ hội thoại cần ID dự án"
    );
    for id in [project, thread].into_iter().flatten() {
        ensure!(
            uuid(id).is_ok_and(|canonical| canonical == id),
            "ID phải là UUID hợp lệ"
        );
    }
    Ok(())
}

fn visible(note: &Note, project: Option<&str>, thread: Option<&str>) -> bool {
    note.project
        .as_deref()
        .is_none_or(|value| Some(value) == project)
        && note
            .thread
            .as_deref()
            .is_none_or(|value| Some(value) == thread)
}

fn read_dir<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let mut entries = std::fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    entries
        .into_iter()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .map(|entry| Ok(serde_json::from_reader(std::fs::File::open(entry.path())?)?))
        .collect()
}

fn save<T: Serialize>(directory: &Path, id: &str, value: &T, replace: bool) -> Result<()> {
    let path = directory.join(format!("{id}.json"));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), value)?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

pub fn agent_context(
    data: &Path,
    project_id: &str,
    thread_id: Option<&str>,
    skills: &[String],
    use_memory: bool,
) -> Result<String> {
    validate_scope(Some(project_id), thread_id)?;
    ensure!(skills.len() <= 4, "Chọn tối đa 4 Skills");
    let root = data.join("extensions");
    let mut context = String::new();
    for id in skills {
        ensure!(slug(id), "ID Skill không hợp lệ");
        let skill = match built_ins().find(|skill| skill.id == *id) {
            Some(skill) => skill,
            None => serde_json::from_reader(std::fs::File::open(
                root.join("skills").join(format!("{id}.json")),
            )?)?,
        };
        context.push_str(&format!(
            "\nUser-selected skill {}\n{}\n",
            skill.title, skill.body
        ));
    }
    if use_memory {
        let notes: Vec<Note> = read_dir(&root.join("memory"))?;
        let mut remaining = NOTES_LIMIT;
        for note in notes
            .iter()
            .filter(|note| note.include_in_agent && visible(note, Some(project_id), thread_id))
        {
            let entry = format!("\nSaved user reference {}\n{}\n", note.title, note.text);
            if entry.len() <= remaining {
                remaining -= entry.len();
                context.push_str(&entry);
            }
        }
    }
    Ok(context)
}

struct Api(anyhow::Error);
impl From<anyhow::Error> for Api {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}
impl IntoResponse for Api {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": self.0.to_string()})),
        )
            .into_response()
    }
}
type ApiResult<T> = std::result::Result<T, Api>;

fn same_site(headers: &HeaderMap) -> Result<()> {
    ensure!(
        !headers
            .get("sec-fetch-site")
            .is_some_and(|value| value == "cross-site"),
        "Yêu cầu khác trang bị từ chối"
    );
    Ok(())
}

async fn list_skills(State(store): State<Store>) -> ApiResult<Json<Vec<Skill>>> {
    let custom: Vec<Skill> = read_dir(&store.0.join("skills"))?;
    Ok(Json(built_ins().chain(custom).collect()))
}

async fn add_skill(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(mut skill): Json<Skill>,
) -> ApiResult<StatusCode> {
    same_site(&headers)?;
    if !slug(&skill.id)
        || built_ins().any(|entry| entry.id == skill.id)
        || skill.title.trim().is_empty()
        || skill.title.len() > 180
        || skill.description.len() > 600
        || skill.body.trim().is_empty()
        || skill.body.len() > SKILL_LIMIT
    {
        return Err(anyhow::anyhow!("Skill không hợp lệ hoặc vượt giới hạn").into());
    }
    skill.managed = true;
    save(&store.0.join("skills"), &skill.id, &skill, false)?;
    Ok(StatusCode::CREATED)
}

async fn remove_skill(
    State(store): State<Store>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<StatusCode> {
    same_site(&headers)?;
    if !slug(&id) || built_ins().any(|entry| entry.id == id) {
        return Err(anyhow::anyhow!("Skill này không thể xóa").into());
    }
    std::fs::remove_file(store.0.join("skills").join(format!("{id}.json")))
        .context("Không thể xóa Skill")?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_notes(
    State(store): State<Store>,
    Query(scope): Query<Scope>,
) -> ApiResult<Json<Vec<Note>>> {
    validate_scope(scope.project.as_deref(), scope.thread.as_deref())?;
    let mut notes: Vec<Note> = read_dir(&store.0.join("memory"))?;
    if scope.project.is_some() {
        notes.retain(|note| visible(note, scope.project.as_deref(), scope.thread.as_deref()));
    }
    Ok(Json(notes))
}

fn check_note(note: &Note) -> Result<()> {
    validate_scope(note.project.as_deref(), note.thread.as_deref())?;
    ensure!(
        !note.title.trim().is_empty() && note.title.len() <= 180,
        "Tiêu đề không hợp lệ"
    );
    ensure!(
        !note.text.trim().is_empty() && note.text.len() <= 8_000,
        "Nội dung bộ nhớ không hợp lệ"
    );
    Ok(())
}

async fn add_note(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(mut note): Json<Note>,
) -> ApiResult<Json<Note>> {
    same_site(&headers)?;
    check_note(&note)?;
    note.id = Uuid::new_v4().to_string();
    save(&store.0.join("memory"), &note.id, &note, false)?;
    Ok(Json(note))
}

async fn update_note(
    State(store): State<Store>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
    Json(mut note): Json<Note>,
) -> ApiResult<Json<Note>> {
    same_site(&headers)?;
    check_note(&note)?;
    note.id = uuid(&id)?;
    let directory = store.0.join("memory");
    std::fs::metadata(directory.join(format!("{}.json", note.id)))
        .context("Không tìm thấy bộ nhớ")?;
    save(&directory, &note.id, &note, true)?;
    Ok(Json(note))
}

async fn remove_note(
    State(store): State<Store>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<String>,
) -> ApiResult<StatusCode> {
    same_site(&headers)?;
    std::fs::remove_file(store.0.join("memory").join(format!("{}.json", uuid(&id)?)))
        .context("Không thể xóa bộ nhớ")?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct McpServer {
    name: String,
    transport: String,
    enabled: bool,
}

async fn mcp_inventory(State(store): State<Store>) -> ApiResult<Json<Vec<McpServer>>> {
    let executable = std::env::var_os("OPENCREATOR_CODEX_BIN").unwrap_or_else(|| "codex".into());
    let mut command = tokio::process::Command::new(executable);
    command
        .current_dir(&store.0)
        .env("CODEX_HOME", &store.1)
        .args(["mcp", "list", "--json"])
        .kill_on_drop(true);
    tokio::fs::create_dir_all(&store.1)
        .await
        .context("Không thể mở dữ liệu Codex")?;
    let output = tokio::time::timeout(std::time::Duration::from_secs(6), command.output())
        .await
        .context("Hết thời gian đọc cấu hình MCP")?
        .context("Không thể khởi chạy Codex CLI")?;
    if !output.status.success() || output.stdout.len() > 1024 * 1024 {
        return Err(anyhow::anyhow!("Không đọc được danh sách MCP").into());
    }
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(&output.stdout).context("Kết quả danh sách MCP không hợp lệ")?;
    let rows = entries
        .iter()
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?;
            let transport = entry
                .get("transport")
                .and_then(|value| value.get("type"))
                .and_then(|value| value.as_str())
                .unwrap_or("");
            Some(McpServer {
                name: name.to_owned(),
                transport: match transport {
                    "stdio" => "stdio",
                    "streamable_http" | "streamableHttp" => "http",
                    _ => "unknown",
                }
                .into(),
                enabled: entry
                    .get("enabled")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
            })
        })
        .collect();
    Ok(Json(rows))
}
