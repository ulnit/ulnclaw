//! Browser-hosted Webapp listener — the ulnclaw port of hermes
//! `gateway/webapp_listener.py` + `hermes_cli/webapp.py`.
//!
//! The browser surface shares ulnclaw's hardened gateway: this module owns a
//! separate listener (its own host:port from the `webapp:` config block) that
//! serves the renderer bundle (`desktop-electron/dist-webapp` or
//! `ULNCLAW_WEBAPP_DIST`) as static files, gated on the browser session
//! token. It never creates a second API stack — the page talks to the main
//! gateway's `/api` routes.
//!
//! Semantics ported 1:1 from hermes:
//! - A missing, unreadable or malformed `webapp:` block reads as **off**, so
//!   a typo never exposes the listener; a block that cannot be used carries
//!   the reason in `reason`.
//! - The bundle is served the moment it appears or is rebuilt (building it
//!   needs no gateway restart); a missing/stale bundle reports
//!   `unavailable` with the reason.
//! - The browser's credential is the dashboard session token, kept in a
//!   user-only file under the gateway home (`webapp/session-token`), created
//!   on first use; rotating it signs every open tab out.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8642;
const TOKEN_PATH: &str = "webapp/session-token";
const STALE_MARKER: &str = ".hermes-stale";
const NOT_BUILT: &str = "The Webapp renderer is not built";
const NOT_REBUILT: &str = "The Webapp renderer is out of date (hermes update could not rebuild it)";

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// `webapp:` config block (hermes `webapp_settings`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebappConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub public_url: Option<String>,
}

/// Resolved listener settings: what the gateway will actually bind, and why
/// not when a block that asks for the Webapp cannot be used.
#[derive(Debug, Clone)]
pub struct WebappSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub public_url: String,
    pub reason: Option<String>,
}

impl Default for WebappSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            public_url: String::new(),
            reason: None,
        }
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

fn is_wildcard(host: &str) -> bool {
    matches!(host, "0.0.0.0" | "::" | "[::]")
}

/// Validate a `webapp.public_url`: an http(s) address with no credentials,
/// query or fragment (hermes `_public_url`).
fn valid_public_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Read the `webapp:` block into resolved settings (hermes
/// `webapp_settings`). A present block's valid `host`, `port` and
/// `public_url` are read whether or not it turns the Webapp on, so Web
/// Access shows the address the gateway would bind.
pub fn resolve(config: &WebappConfig) -> WebappSettings {
    let host = config.host.as_deref().map(str::trim).filter(|h| !h.is_empty());
    let port = config.port;
    let public_url = config.public_url.as_deref().map(str::trim).unwrap_or("");
    let mut configured = WebappSettings {
        host: host.unwrap_or(DEFAULT_HOST).to_string(),
        port: port.unwrap_or(DEFAULT_PORT),
        public_url: public_url.to_string(),
        ..Default::default()
    };

    if !config.enabled {
        return configured;
    }
    // A host that is not a bindable address keeps the listener off (hermes
    // HOST_CHOICES: a specific address of this machine, the wildcard, or a
    // loopback address).
    if let Some(host) = host {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let parseable = bare.parse::<IpAddr>().is_ok() || bare == "localhost";
        if !parseable {
            configured.reason = Some(format!(
                "webapp.host must be an IP address or 'localhost' (got {host:?})"
            ));
            return configured;
        }
    }
    if port == Some(0) {
        configured.reason = Some("webapp.port must be a port number (1-65535)".into());
        return configured;
    }
    if !public_url.is_empty() && !valid_public_url(public_url) {
        configured.reason = Some(
            "webapp.public_url must be an http:// or https:// address with no credentials, query or fragment".into(),
        );
        return configured;
    }
    configured.enabled = true;
    configured
}

// ---------------------------------------------------------------------------
// Bundle
// ---------------------------------------------------------------------------

/// Where the renderer bundle lives: `ULNCLAW_WEBAPP_DIST` (a packaged
/// bundle) or `desktop-electron/dist-webapp` under the project root.
pub fn dist_dir() -> PathBuf {
    if let Ok(packaged) = std::env::var("ULNCLAW_WEBAPP_DIST") {
        if !packaged.trim().is_empty() {
            return PathBuf::from(packaged);
        }
    }
    project_root().join("desktop-electron").join("dist-webapp")
}

fn project_root() -> PathBuf {
    // Same resolution order the rest of ulnclaw uses: source checkout first,
    // then the gateway home.
    if let Ok(cargo_manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let candidate = PathBuf::from(cargo_manifest).join("desktop-electron").join("dist-webapp");
        if candidate.join("index.html").is_file() {
            return PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
        }
    }
    crate::config::ulnclaw_home()
}

/// Why the Webapp cannot be served from `dist` (hermes
/// `bundle_missing_reason`): no bundle, or one marked out of date.
pub fn bundle_missing_reason(dist: &Path) -> Option<String> {
    if dist.join("index.html").is_file() {
        if dist.join(STALE_MARKER).is_file() {
            return Some(format!(
                "{NOT_REBUILT} ({} is marked stale). Run ulnclaw webapp to rebuild it.",
                dist.display()
            ));
        }
        return None;
    }
    Some(format!(
        "{NOT_BUILT} ({} is missing). Run ulnclaw webapp to build it.",
        dist.join("index.html").display()
    ))
}

/// Mark the built bundle out of date after a rebuild that failed (hermes
/// `mark_webapp_stale`). False when no bundle is built or the bundle is a
/// packaged one.
pub fn mark_stale() -> bool {
    if std::env::var("ULNCLAW_WEBAPP_DIST").is_ok() {
        return false;
    }
    let dist = dist_dir();
    if !dist.join("index.html").is_file() {
        return false;
    }
    std::fs::write(dist.join(STALE_MARKER), b"ulnclaw update could not rebuild this bundle\n")
        .is_ok()
}

// ---------------------------------------------------------------------------
// Browser session token
// ---------------------------------------------------------------------------

fn token_path(home: &Path) -> PathBuf {
    home.join(TOKEN_PATH)
}

fn token_format_ok(token: &str) -> bool {
    // secrets.token_urlsafe(32): 43 urlsafe-base64 characters.
    !token.is_empty()
        && token.len() <= 128
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The dashboard session token a Webapp browser holds, kept user-only in
/// `home` (hermes `browser_session_token`). Created on first use; `rotate`
/// replaces it, which signs every open tab out. A stored token that cannot
/// be read or is malformed is replaced the same way.
pub fn browser_session_token(home: &Path, rotate: bool) -> std::io::Result<String> {
    let path = token_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    if !rotate {
        if let Ok(token) = std::fs::read_to_string(&path) {
            let token = token.trim().to_string();
            if token_format_ok(&token) {
                return Ok(token);
            }
        }
    }
    let token = new_session_token();
    std::fs::write(&path, format!("{token}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

fn new_session_token() -> String {
    use rand::RngCore;
    use base64::Engine;
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

// ---------------------------------------------------------------------------
// Listener
// ---------------------------------------------------------------------------

/// Running Webapp listener status (hermes `webapp_status`):
/// starting / serving / off / unavailable, with the reason when not serving.
#[derive(Debug, Clone, Serialize)]
pub struct WebappStatus {
    pub state: String,
    pub url: Option<String>,
    pub reason: Option<String>,
    /// The host this listener actually bound (loopback and wildcard
    /// included), so CLI/Web Access can tell 127.0.0.1 from 0.0.0.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind_host: Option<String>,
}

/// Spawn the Webapp listener when `webapp.enabled`. Returns `None` when the
/// block reads off (the reason, if any, is logged by the caller).
pub async fn spawn(
    config: &WebappConfig,
    home: PathBuf,
) -> Option<tokio::task::JoinHandle<()>> {
    let settings = resolve(config);
    if !settings.enabled {
        return None;
    }
    let addr = SocketAddr::new(
        settings
            .host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .unwrap_or_else(|_| DEFAULT_HOST.parse().unwrap()),
        settings.port,
    );
    let home_for_task = home.clone();
    Some(tokio::spawn(async move {
        if let Err(e) = serve(addr, home_for_task).await {
            tracing::error!("webapp listener failed: {e}");
        }
    }))
}

async fn serve(addr: SocketAddr, home: PathBuf) -> std::io::Result<()> {
    let dist = dist_dir();
    let token = browser_session_token(&home, false)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;

    let app = axum::Router::new()
        .route("/webapp/health", axum::routing::get(webapp_health))
        .fallback(move |req: axum::extract::Request| {
            let dist = dist.clone();
            let token = token.clone();
            async move { serve_static(req, dist, token).await }
        });

    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    tracing::info!("ulnclaw webapp listening on http://{bound}");
    println!("ulnclaw webapp listening on http://{bound}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

async fn webapp_health() -> axum::response::Response {
    use axum::response::IntoResponse;
    let missing = bundle_missing_reason(&dist_dir());
    let state = if missing.is_none() { "serving" } else { "unavailable" };
    axum::Json(serde_json::json!({
        "state": state,
        "reason": missing,
    }))
    .into_response()
}

/// Serve a file from the bundle, gated on the browser session token.
///
/// The token may arrive as a cookie (`webapp_session`) or as the
/// `?ticket=`-exchangeed header; the launch page (`/webapp/launch`) is
/// always served so it can perform the exchange.
async fn serve_static(
    req: axum::extract::Request,
    dist: PathBuf,
    token: String,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    use tower_http::services::ServeDir;

    let path = req.uri().path().to_string();
    // The launch page and health probe are reachable without the token.
    let public = path == "/webapp/launch" || path == "/webapp/launch/";

    if !public && !request_authorized(&req, &token) {
        return axum::response::Response::builder()
            .status(axum::http::StatusCode::UNAUTHORIZED)
            .header("content-type", "text/html; charset=utf-8")
            .header("cache-control", "no-store")
            .body(axum::body::Body::from(
                "<!doctype html><title>ulnclaw webapp</title>\
                 <p>This Webapp requires a launch link. Run <code>ulnclaw webapp</code> to open it.</p>",
            ))
            .unwrap();
    }

    let service = ServeDir::new(&dist).append_index_html_on_directories(true);
    match tower::ServiceExt::oneshot(service, req).await {
        Ok(response) => response.map(axum::body::Body::new),
        Err(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn request_authorized(req: &axum::extract::Request, token: &str) -> bool {
    // Cookie first (set by the launch page after the ticket exchange).
    if let Some(header) = req.headers().get(axum::http::header::COOKIE) {
        if let Ok(raw) = header.to_str() {
            for part in raw.split(';') {
                let part = part.trim();
                if let Some(value) = part.strip_prefix("webapp_session=") {
                    if value == token {
                        return true;
                    }
                }
            }
        }
    }
    // Header fallback (native shells and launch-page fetches).
    if let Some(header) = req.headers().get("authorization") {
        if let Ok(raw) = header.to_str() {
            if let Some(bearer) = raw.strip_prefix("Bearer ") {
                return bearer == token;
            }
        }
    }
    if let Some(header) = req.headers().get("x-webapp-session") {
        return header.to_str().map(|v| v == token).unwrap_or(false);
    }
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_block_reads_off() {
        let settings = resolve(&WebappConfig::default());
        assert!(!settings.enabled);
        assert_eq!(settings.host, DEFAULT_HOST);
        assert_eq!(settings.port, DEFAULT_PORT);
        assert!(settings.reason.is_none());
    }

    #[test]
    fn enabled_block_binds_configured_address() {
        let settings = resolve(&WebappConfig {
            enabled: true,
            host: Some("0.0.0.0".into()),
            port: Some(9100),
            public_url: None,
        });
        assert!(settings.enabled);
        assert_eq!(settings.host, "0.0.0.0");
        assert_eq!(settings.port, 9100);
        assert!(settings.reason.is_none());
    }

    #[test]
    fn invalid_host_keeps_listener_off_with_reason() {
        let settings = resolve(&WebappConfig {
            enabled: true,
            host: Some("not an address".into()),
            port: None,
            public_url: None,
        });
        assert!(!settings.enabled);
        assert!(settings.reason.as_deref().unwrap_or("").contains("webapp.host"));
    }

    #[test]
    fn invalid_public_url_keeps_listener_off() {
        let settings = resolve(&WebappConfig {
            enabled: true,
            host: None,
            port: None,
            public_url: Some("https://user:pass@example.com/?q=1#f".into()),
        });
        assert!(!settings.enabled);
        assert!(settings
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("webapp.public_url"));
    }

    #[test]
    fn valid_public_url_is_accepted() {
        let settings = resolve(&WebappConfig {
            enabled: true,
            host: Some("127.0.0.1".into()),
            port: Some(8642),
            public_url: Some("https://claw.example.com/prefix".into()),
        });
        assert!(settings.enabled);
        assert_eq!(settings.public_url, "https://claw.example.com/prefix");
    }

    #[test]
    fn token_roundtrip_and_rotation() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-webapp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = browser_session_token(&dir, false).unwrap();
        assert!(token_format_ok(&first));
        let again = browser_session_token(&dir, false).unwrap();
        assert_eq!(first, again, "a stored token is reused");
        let rotated = browser_session_token(&dir, true).unwrap();
        assert_ne!(first, rotated, "rotate replaces the token");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_stored_token_is_replaced() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-webapp-test2-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("webapp")).unwrap();
        std::fs::write(dir.join(TOKEN_PATH), "not a valid token!!\n").unwrap();
        let token = browser_session_token(&dir, false).unwrap();
        assert!(token_format_ok(&token));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundle_missing_reason_reports_missing_index() {
        let dir = std::env::temp_dir().join("ulnclaw-webapp-empty-dist");
        let _ = std::fs::remove_dir_all(&dir);
        let reason = bundle_missing_reason(&dir).unwrap();
        assert!(reason.contains("not built"));
    }

    #[test]
    fn stale_marker_reports_out_of_date() {
        let dir = std::env::temp_dir().join("ulnclaw-webapp-stale-dist");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<html></html>").unwrap();
        assert!(bundle_missing_reason(&dir).is_none());
        std::fs::write(dir.join(STALE_MARKER), b"stale\n").unwrap();
        let reason = bundle_missing_reason(&dir).unwrap();
        assert!(reason.contains("out of date"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
