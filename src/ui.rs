use axum::{
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use std::fmt::Write;

const NAVIGATION: [(&str, &str, &str, &str); 7] = [
    ("/", "Xử lý video", "video", "M3 5h18v14H3z M10 9l5 3-5 3z"),
    (
        "/#speech-card",
        "Tạo giọng đọc",
        "speech",
        "M5 10v4m4-7v10m3-14v18m3-14v10m4-7v4",
    ),
    (
        "/workspace",
        "Soạn thảo",
        "writing",
        "M4 4h12v16H4z M8 8h4m-4 4h4m-4 4h4 M20 6v12",
    ),
    (
        "/agent",
        "AI Agent",
        "agent",
        "M4 5h16v12H9l-5 4z M8 10h8m-8 3h5",
    ),
    (
        "/schedules",
        "Lịch chạy",
        "schedule",
        "M4 6h16v14H4z M8 3v6m8-6v6M4 10h16m-8 3v3h3",
    ),
    (
        "/extensions",
        "Kỹ năng &amp; bộ nhớ",
        "extensions",
        "M4 4h6v6H4z M14 4h6v6h-6z M4 14h6v6H4z M14 14h6v6h-6z",
    ),
    (
        "/settings",
        "Cài đặt",
        "settings",
        "M4 6h16M4 12h16M4 18h16 M8 3v6m8 0v6m-6 0v6",
    ),
];

pub(crate) fn studio(current: &str) -> Response {
    let mut links = String::new();
    for (href, label, name, path) in NAVIGATION {
        let active = if current == href {
            " aria-current=\"page\""
        } else {
            ""
        };
        let studio_href = if name == "video" {
            "/".to_owned()
        } else {
            format!("/?tool={name}")
        };
        write!(
            links,
            r#"<a class="studio-link" href="{studio_href}" data-studio-tool="{name}"{active}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="{path}"/></svg><span>{label}</span></a>"#
        )
        .expect("writing navigation to a string");
    }
    let shell = include_str!("../web/studio-nav.html").replace("<!-- studio-links -->", &links);
    let html = include_str!("../web/index.html").replace("<!-- studio-nav -->", &shell);
    html_response(html, STUDIO_POLICY)
}

// Each panel runs its existing scripts in its own same-origin document.
pub(crate) async fn panel(Path(tool): Path<String>) -> Response {
    let (template, policy) = match tool.as_str() {
        "writing" => (include_str!("../web/workspace.html"), PANEL_POLICY),
        "agent" => (include_str!("../web/agent.html"), AGENT_PANEL_POLICY),
        "schedule" => (include_str!("../web/schedules.html"), PANEL_POLICY),
        "extensions" => (include_str!("../web/extensions.html"), PANEL_POLICY),
        "settings" => (include_str!("../web/settings.html"), PANEL_POLICY),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    html_response(
        template
            .replace("<!-- studio-nav -->", "")
            .replace("class=\"studio-page\"", "class=\"studio-embedded\""),
        policy,
    )
}

const STUDIO_POLICY: &str = "default-src 'self'; media-src 'self' blob:; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'";
const PANEL_POLICY: &str =
    "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'";
const AGENT_PANEL_POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self'";

fn html_response(html: String, policy: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        html,
    )
        .into_response()
}
