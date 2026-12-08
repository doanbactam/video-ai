use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{OnceLock, RwLock},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header, uri::Authority},
    response::IntoResponse,
    routing::get,
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::dubbing::{ELEVENLABS_BASE, ELEVENLABS_MODEL};

const OPENAI_BASE: &str = "https://api.openai.com/v1";
const MAX_FILE: u64 = 128 * 1024;
static STORE: OnceLock<Store> = OnceLock::new();

#[derive(Clone, Default, Deserialize, Serialize)]
struct Stored {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    values: BTreeMap<String, String>,
    #[serde(default)]
    key_scopes: BTreeMap<String, String>,
}

struct Store {
    path: PathBuf,
    settings: RwLock<Stored>,
}

#[derive(Clone, Copy)]
struct Group {
    prefix: &'static str,
    label: &'static str,
    model: Option<&'static str>,
    capabilities: &'static [&'static str],
}

const GROUPS: [Group; 7] = [
    Group {
        prefix: "OPENAI",
        label: "Kết nối mặc định",
        model: None,
        capabilities: &[],
    },
    Group {
        prefix: "ASR",
        label: "Nhận dạng giọng nói",
        model: Some("whisper-1"),
        capabilities: &["Tạo phụ đề từ âm thanh"],
    },
    Group {
        prefix: "TRANSLATION",
        label: "Dịch phụ đề",
        model: Some("gpt-4o-mini"),
        capabilities: &["Dịch từng cue", "Giữ mốc thời gian"],
    },
    Group {
        prefix: "TTS",
        label: "Giọng đọc",
        model: Some("gpt-4o-mini-tts"),
        capabilities: &["Đọc văn bản", "Lồng tiếng theo phụ đề"],
    },
    Group {
        prefix: "ELEVENLABS",
        label: "ElevenLabs",
        model: Some(ELEVENLABS_MODEL),
        capabilities: &["Đọc văn bản", "Lồng tiếng theo phụ đề"],
    },
    Group {
        prefix: "WRITING",
        label: "Không gian viết",
        model: Some("gpt-4o-mini"),
        capabilities: &["Bài viết", "Bài đăng", "Kịch bản", "Trợ lý viết"],
    },
    Group {
        prefix: "CLIP",
        label: "Đoạn nổi bật",
        model: Some("gpt-4o-mini"),
        capabilities: &["Chọn đoạn từ phụ đề"],
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Name,
    Address,
    Model,
    Key,
    AsrEngine,
    TranslationEngine,
    TtsEngine,
    ModelPath,
    Voice,
}

struct FieldSpec {
    name: String,
    kind: Kind,
}

#[derive(Serialize)]
struct Description {
    editable: bool,
    revision: u64,
    tts_engine: &'static str,
    tools: Vec<Tool>,
    providers: Vec<ProviderDescription>,
}

#[derive(Serialize)]
struct Tool {
    id: &'static str,
    available: bool,
    capabilities: &'static [&'static str],
}

#[derive(Serialize)]
struct ProviderDescription {
    id: &'static str,
    label: &'static str,
    name: Option<String>,
    host: Option<String>,
    model: Option<String>,
    auth: Auth,
    test_status: TestStatus,
    capabilities: &'static [&'static str],
    fields: Vec<FieldDescription>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Auth {
    None,
    Stored,
    Environment,
    Disabled,
    Local,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum TestStatus {
    NotRun,
    MissingConfiguration,
    LocalPrerequisitesReady,
    LocalPrerequisitesMissing,
    SharedConfiguration,
}

#[derive(Serialize)]
struct FieldDescription {
    name: String,
    kind: Kind,
    source: FieldSource,
    saved: bool,
    suspended: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum FieldSource {
    Environment,
    Stored,
    Default,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    revision: u64,
    changes: BTreeMap<String, Option<String>>,
    #[serde(default)]
    confirm_credentials: bool,
}

pub fn initialize(data: &Path) -> Result<()> {
    let directory = fs::canonicalize(data)
        .context("locate app data for settings")?
        .join(".settings");
    create_private_dir(&directory)?;
    let path = directory.join("providers.json");
    if let Some(store) = STORE.get() {
        ensure!(
            store.path == path,
            "settings already use another app data directory"
        );
        return Ok(());
    }
    let settings = read_stored(&path)?;
    STORE
        .set(Store {
            path,
            settings: RwLock::new(settings),
        })
        .map_err(|_| anyhow::anyhow!("settings already initialized"))?;
    Ok(())
}

pub fn value(name: &str) -> Option<String> {
    let store = STORE.get()?;
    let settings = store.settings.read().ok()?;
    settings.usable_value(name).map(str::to_owned)
}

pub fn revision() -> u64 {
    STORE
        .get()
        .and_then(|store| store.settings.read().ok().map(|settings| settings.revision))
        .unwrap_or(0)
}

pub fn same_base(left: &str, right: &str) -> bool {
    canonical_base(left)
        .zip(canonical_base(right))
        .is_some_and(|(left, right)| left == right)
}

pub fn routes(bind: SocketAddr) -> Router {
    Router::new()
        .route(
            "/settings",
            get(|| async { crate::ui::studio("/settings") }),
        )
        .route(
            "/settings.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../web/settings.css"),
                )
            }),
        )
        .route(
            "/settings.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/settings.js"),
                )
            }),
        )
        .route(
            "/api/settings",
            get(describe)
                .patch(edit)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .with_state(bind)
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, content_type)], body)
}

async fn describe(State(bind): State<SocketAddr>, headers: HeaderMap) -> impl IntoResponse {
    let snapshot = STORE
        .get()
        .and_then(|store| store.settings.read().ok().map(|settings| settings.clone()))
        .unwrap_or_default();
    settings_response(
        StatusCode::OK,
        description(&snapshot, local_authority(bind, &headers).is_some()),
    )
}

async fn edit(
    State(bind): State<SocketAddr>,
    headers: HeaderMap,
    input: Result<Json<Edit>, JsonRejection>,
) -> impl IntoResponse {
    let same_origin = local_authority(bind, &headers).is_some_and(|authority| {
        let expected = format!("http://{authority}");
        headers
            .get(header::ORIGIN)
            .and_then(|origin| origin.to_str().ok())
            .is_some_and(|origin| origin.eq_ignore_ascii_case(&expected))
    });
    if !same_origin {
        return settings_error(
            StatusCode::FORBIDDEN,
            "Chỉ chỉnh sửa cài đặt khi mở ứng dụng trực tiếp trên máy cục bộ.",
        );
    }
    let Ok(Json(input)) = input else {
        return settings_error(StatusCode::BAD_REQUEST, "Dữ liệu cài đặt không hợp lệ.");
    };
    let Some(store) = STORE.get() else {
        return settings_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Kho cài đặt chưa sẵn sàng.",
        );
    };
    match tokio::task::spawn_blocking(move || store.apply(input)).await {
        Ok(Ok(snapshot)) => settings_response(StatusCode::OK, description(&snapshot, true)),
        Ok(Err(error)) => settings_error(error.status, &error.message),
        Err(_) => settings_error(StatusCode::INTERNAL_SERVER_ERROR, "Không thể lưu cài đặt."),
    }
}

fn settings_response(code: StatusCode, body: impl Serialize) -> axum::response::Response {
    (code, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn settings_error(code: StatusCode, message: &str) -> axum::response::Response {
    settings_response(code, serde_json::json!({ "error": message }))
}

fn local_authority(bind: SocketAddr, headers: &HeaderMap) -> Option<Authority> {
    if !bind.ip().is_loopback() {
        return None;
    }
    let authority: Authority = headers.get(header::HOST)?.to_str().ok()?.parse().ok()?;
    let host = authority
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    let port = authority.port_u16().unwrap_or(80);
    (loopback && port == bind.port()).then_some(authority)
}

impl Store {
    fn apply(&self, input: Edit) -> Result<Stored, EditError> {
        let mut current = self.settings.write().map_err(|_| EditError::internal())?;
        if input.revision != current.revision {
            return Err(EditError::conflict(
                "Cài đặt đã thay đổi. Tải lại trước khi lưu.",
            ));
        }
        let mut updated = current.clone();
        for (name, value) in &input.changes {
            let kind = field_kind(name)
                .ok_or_else(|| EditError::bad("Trường cài đặt không được hỗ trợ."))?;
            if env::var_os(name).is_some() {
                return Err(EditError::conflict(format!(
                    "Biến môi trường {name} đang ghi đè cài đặt này."
                )));
            }
            if matches!(kind, Kind::Address | Kind::Key) && !input.confirm_credentials {
                return Err(EditError::bad(
                    "Xác nhận địa chỉ và việc lưu khóa trước khi áp dụng.",
                ));
            }
            match value {
                Some(value) => {
                    let value = validate_value(kind, value).ok_or_else(|| {
                        EditError::bad(format!("Giá trị của {name} không hợp lệ."))
                    })?;
                    updated.values.insert(name.clone(), value.to_owned());
                }
                None => {
                    updated.values.remove(name);
                }
            }
        }

        for group in GROUPS {
            let key = format!("{}_API_KEY", group.prefix);
            let previous_base = current.credential_scope(group.prefix);
            let next_base = updated.credential_scope(group.prefix);
            if previous_base != next_base && var(&key).is_some_and(|value| !value.is_empty()) {
                return Err(EditError::conflict(format!(
                    "Địa chỉ của {} đang dùng khóa từ biến môi trường {key}. Hãy cập nhật địa chỉ và khóa trong môi trường chạy.",
                    group.label
                )));
            }
            if input.changes.contains_key(&key) {
                updated.key_scopes.remove(&key);
                if updated
                    .values
                    .get(&key)
                    .is_some_and(|value| !value.is_empty())
                {
                    let scope = next_base.ok_or_else(|| {
                        EditError::bad("Đặt địa chỉ API hợp lệ trước khi lưu khóa.")
                    })?;
                    updated.key_scopes.insert(key, scope);
                }
            } else if previous_base != next_base
                && current
                    .usable_value(&key)
                    .is_some_and(|key| !key.is_empty())
            {
                return Err(EditError::conflict(format!(
                    "Địa chỉ của {} đã thay đổi. Xóa hoặc nhập lại khóa của kết nối này trong cùng lần lưu.",
                    group.label
                )));
            }
        }

        if updated.values != current.values || updated.key_scopes != current.key_scopes {
            updated.revision = current
                .revision
                .checked_add(1)
                .ok_or_else(EditError::internal)?;
            write_stored(&self.path, &updated).map_err(|_| EditError::internal())?;
            *current = updated;
        }
        Ok(current.clone())
    }
}

impl Stored {
    fn usable_value(&self, name: &str) -> Option<&str> {
        let value = self.values.get(name)?;
        if let Some(prefix) = name.strip_suffix("_API_KEY")
            && !value.is_empty()
            && !self
                .credential_scope(prefix)
                .as_ref()
                .zip(self.key_scopes.get(name))
                .is_some_and(|(effective, recorded)| effective == recorded)
        {
            return None;
        }
        Some(value)
    }

    fn direct(&self, name: &str) -> Option<String> {
        var(name).or_else(|| self.usable_value(name).map(str::to_owned))
    }

    fn base(&self, prefix: &str) -> String {
        if prefix == "ELEVENLABS" {
            return ELEVENLABS_BASE.to_owned();
        }
        self.direct(&format!("{prefix}_BASE_URL"))
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.direct("OPENAI_BASE_URL")
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| OPENAI_BASE.to_owned())
    }

    fn credential_scope(&self, prefix: &str) -> Option<String> {
        canonical_base(&self.base(prefix))
    }

    fn auth(&self, prefix: &str) -> Auth {
        let name = format!("{prefix}_API_KEY");
        if let Some(key) = var(&name) {
            return if key.is_empty() {
                Auth::Disabled
            } else {
                Auth::Environment
            };
        }
        if let Some(key) = self.usable_value(&name) {
            return if key.is_empty() {
                Auth::Disabled
            } else {
                Auth::Stored
            };
        }
        if !matches!(prefix, "OPENAI" | "ELEVENLABS")
            && same_base(&self.base(prefix), &self.base("OPENAI"))
        {
            return self.auth("OPENAI");
        }
        Auth::None
    }
}

struct EditError {
    status: StatusCode,
    message: String,
}

impl EditError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }
    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }
    fn internal() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "Không thể lưu cài đặt.".to_owned(),
        }
    }
}

fn description(settings: &Stored, editable: bool) -> Description {
    let ffmpeg = executable("ffmpeg");
    let ffprobe = executable("ffprobe");
    let yt_dlp = executable("yt-dlp");
    let whisper_bin = env::var_os("ASR_WHISPER_BIN").unwrap_or_else(|| "whisper-cli".into());
    let whisper = executable(&whisper_bin);
    let whisper_model = settings.direct("ASR_WHISPER_MODEL");
    let whisper_model_found = whisper_model
        .as_deref()
        .is_some_and(|path| Path::new(path).is_file());
    let local_asr = settings.direct("ASR_ENGINE").as_deref() == Some("whisper-cli");
    let claude_bin = env::var_os("OPENCREATOR_CLAUDE_BIN")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "claude".into());
    let claude = executable(&claude_bin);
    let claude_translation =
        settings.direct("TRANSLATION_ENGINE").as_deref() == Some("claude-code");
    let mut providers = Vec::with_capacity(GROUPS.len());

    for group in GROUPS {
        let prefix = group.prefix;
        let fields = if editable {
            group_fields(prefix)
                .into_iter()
                .map(|field| {
                    let saved = settings.values.contains_key(&field.name);
                    let from_environment = env::var_os(&field.name).is_some();
                    let suspended = field.kind == Kind::Key
                        && saved
                        && settings.usable_value(&field.name).is_none();
                    let source = if from_environment {
                        FieldSource::Environment
                    } else if saved {
                        FieldSource::Stored
                    } else {
                        FieldSource::Default
                    };
                    let value = (field.kind != Kind::Key && !from_environment)
                        .then(|| settings.values.get(&field.name).cloned())
                        .flatten();
                    FieldDescription {
                        name: field.name,
                        kind: field.kind,
                        source,
                        saved,
                        suspended,
                        value,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        let local_asr = prefix == "ASR" && local_asr;
        let claude_translation = prefix == "TRANSLATION" && claude_translation;
        let is_local = local_asr || claude_translation;
        let name = settings
            .direct(&format!("{prefix}_NAME"))
            .filter(|value| !value.is_empty());
        let address = base_url(&settings.base(prefix));
        let host = (!is_local)
            .then(|| {
                address
                    .as_ref()
                    .map(|url| url.origin().ascii_serialization())
            })
            .flatten();
        let model = if claude_translation {
            settings
                .direct("TRANSLATION_MODEL")
                .filter(|model| !model.is_empty())
                .or_else(|| Some("sonnet".to_owned()))
        } else if local_asr {
            whisper_model
                .as_deref()
                .and_then(|path| Path::new(path).file_name())
                .and_then(|file| file.to_str())
                .map(str::to_owned)
        } else {
            settings
                .direct(&format!("{prefix}_MODEL"))
                .filter(|model| !model.is_empty())
                .or_else(|| group.model.map(str::to_owned))
        };
        let auth = if is_local {
            Auth::Local
        } else {
            settings.auth(prefix)
        };
        let test_status = if prefix == "OPENAI" {
            TestStatus::SharedConfiguration
        } else if (local_asr && whisper && whisper_model_found && ffmpeg)
            || (claude_translation && claude)
        {
            TestStatus::LocalPrerequisitesReady
        } else if is_local {
            TestStatus::LocalPrerequisitesMissing
        } else if address.as_ref().is_none_or(|url| {
            (prefix == "ELEVENLABS" || url.host_str() == Some("api.openai.com"))
                && matches!(auth, Auth::None | Auth::Disabled)
        }) {
            TestStatus::MissingConfiguration
        } else {
            TestStatus::NotRun
        };
        providers.push(ProviderDescription {
            id: prefix,
            label: group.label,
            name,
            host,
            model,
            auth,
            test_status,
            capabilities: group.capabilities,
            fields,
        });
    }

    Description {
        editable,
        revision: settings.revision,
        tts_engine: if settings.direct("TTS_ENGINE").as_deref() == Some("elevenlabs") {
            "elevenlabs"
        } else {
            "openai"
        },
        providers,
        tools: vec![
            Tool {
                id: "ffmpeg",
                available: ffmpeg,
                capabilities: &["Tách âm thanh", "Kết xuất video", "Dạng sóng"],
            },
            Tool {
                id: "ffprobe",
                available: ffprobe,
                capabilities: &["Kiểm tra thông tin tệp"],
            },
            Tool {
                id: "yt-dlp",
                available: yt_dlp,
                capabilities: &["Tra cứu và tải từ nền tảng video"],
            },
            Tool {
                id: "whisper-cli",
                available: whisper,
                capabilities: &["Nhận dạng giọng nói cục bộ"],
            },
            Tool {
                id: "claude",
                available: claude,
                capabilities: &["Dịch phụ đề bằng gói Claude đã đăng nhập"],
            },
        ],
    }
}

fn group_fields(prefix: &str) -> Vec<FieldSpec> {
    if prefix == "ELEVENLABS" {
        return [
            ("ELEVENLABS_API_KEY", Kind::Key),
            ("ELEVENLABS_MODEL", Kind::Model),
            ("ELEVENLABS_VOICE", Kind::Voice),
        ]
        .into_iter()
        .map(|(name, kind)| FieldSpec {
            name: name.to_owned(),
            kind,
        })
        .collect();
    }
    let mut fields = vec![
        FieldSpec {
            name: format!("{prefix}_NAME"),
            kind: Kind::Name,
        },
        FieldSpec {
            name: format!("{prefix}_BASE_URL"),
            kind: Kind::Address,
        },
        FieldSpec {
            name: format!("{prefix}_API_KEY"),
            kind: Kind::Key,
        },
    ];
    if prefix != "OPENAI" {
        fields.insert(
            2,
            FieldSpec {
                name: format!("{prefix}_MODEL"),
                kind: Kind::Model,
            },
        );
    }
    match prefix {
        "ASR" => fields.extend([
            FieldSpec {
                name: "ASR_ENGINE".to_owned(),
                kind: Kind::AsrEngine,
            },
            FieldSpec {
                name: "ASR_WHISPER_MODEL".to_owned(),
                kind: Kind::ModelPath,
            },
        ]),
        "TRANSLATION" => fields.push(FieldSpec {
            name: "TRANSLATION_ENGINE".to_owned(),
            kind: Kind::TranslationEngine,
        }),
        "TTS" => fields.extend([
            FieldSpec {
                name: "TTS_ENGINE".to_owned(),
                kind: Kind::TtsEngine,
            },
            FieldSpec {
                name: "TTS_VOICE".to_owned(),
                kind: Kind::Voice,
            },
        ]),
        _ => {}
    }
    fields
}

fn field_kind(name: &str) -> Option<Kind> {
    GROUPS
        .into_iter()
        .flat_map(|group| group_fields(group.prefix))
        .find(|field| field.name == name)
        .map(|field| field.kind)
}

fn validate_value(kind: Kind, raw: &str) -> Option<&str> {
    let value = raw.trim();
    if raw.chars().any(char::is_control) {
        return None;
    }
    let allowed = match kind {
        Kind::Address => {
            value.len() <= 2048
                && base_url(value).is_some_and(|url| {
                    url.scheme() == "https"
                        || match url.host() {
                            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
                            Some(url::Host::Ipv4(host)) => host.is_loopback(),
                            Some(url::Host::Ipv6(host)) => host.is_loopback(),
                            None => false,
                        }
                })
        }
        Kind::Key => {
            value.len() <= 4096
                && value.is_ascii()
                && !value.bytes().any(|byte| byte.is_ascii_whitespace())
        }
        Kind::AsrEngine => matches!(value, "openai" | "whisper-cli"),
        Kind::TranslationEngine => matches!(value, "openai" | "claude-code"),
        Kind::TtsEngine => matches!(value, "openai" | "elevenlabs"),
        Kind::ModelPath => !value.is_empty() && value.len() <= 4096,
        Kind::Name | Kind::Model | Kind::Voice => !value.is_empty() && value.len() <= 256,
    };
    allowed.then_some(value)
}

fn base_url(base: &str) -> Option<Url> {
    let url = Url::parse(base).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn canonical_base(base: &str) -> Option<String> {
    let url = base_url(base.trim())?;
    Some(
        url.as_str()
            .strip_suffix('/')
            .unwrap_or(url.as_str())
            .to_owned(),
    )
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().map(|value| value.trim().to_owned())
}

fn executable(program: impl AsRef<Path>) -> bool {
    let program = program.as_ref();
    if program.components().count() > 1 {
        return is_executable(program);
    }
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths).any(|directory| {
            let candidate = directory.join(program);
            is_executable(&candidate)
                || (cfg!(windows)
                    && candidate.extension().is_none()
                    && is_executable(&candidate.with_extension("exe")))
        })
    })
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        metadata.is_file()
    })
}

fn create_private_dir(directory: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("create private settings directory"),
    }
    let metadata = fs::symlink_metadata(directory).context("inspect settings directory")?;
    ensure!(
        metadata.is_dir() && private(&metadata),
        "settings directory must be private"
    );
    Ok(())
}

fn private(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

fn read_stored(path: &Path) -> Result<Stored> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
        Err(error) => return Err(error).context("inspect saved settings"),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_FILE && private(&metadata),
        "settings file must be private and cannot exceed 128 KiB"
    );
    let data = fs::read(path).context("read saved settings")?;
    let settings: Stored =
        serde_json::from_slice(&data).map_err(|_| anyhow::anyhow!("saved settings are invalid"))?;
    ensure!(
        settings.values.iter().all(|(name, value)| {
            field_kind(name).is_some_and(|kind| validate_value(kind, value) == Some(value.as_str()))
        }) && settings.key_scopes.iter().all(|(name, destination)| {
            field_kind(name) == Some(Kind::Key)
                && settings
                    .values
                    .get(name)
                    .is_some_and(|value| !value.is_empty())
                && canonical_base(destination).is_some()
        }),
        "saved settings are invalid"
    );
    Ok(settings)
}

fn write_stored(path: &Path, updated: &Stored) -> Result<()> {
    let serialized = serde_json::to_vec(updated).context("encode settings")?;
    ensure!(
        serialized.len() as u64 <= MAX_FILE,
        "settings file exceeds 128 KiB"
    );
    let mut staged = tempfile::Builder::new()
        .prefix(".providers-")
        .tempfile_in(path.parent().context("locate settings directory")?)
        .context("stage settings")?;
    staged.write_all(&serialized).context("write settings")?;
    staged.as_file().sync_all().context("sync settings")?;
    staged.persist(path).context("replace saved settings")?;
    Ok(())
}
