//! Chat attachment staging for the desktop/webapp composers (hermes
//! `web_routers/uploads.py` + `web_routers/files.py::upload_chat_image`
//! parity).
//!
//! `POST /api/chat/file-upload` — multipart browser-to-host staging: the
//! client never chooses a server path; a unique 0600 file under
//! `$HERMES_HOME/uploads` is returned for the existing `file.attach` flow.
//! Cap: 16 MiB (hermes `WEBAPP_ATTACHMENT_MAX_BYTES`).
//!
//! `POST /api/chat/image-upload` — base64 data-URL staging for browser
//! clipboard images the server-side clipboard can't see. The returned path
//! is gateway-visible under `$HERMES_HOME/images/` (the same dir
//! `clipboard.paste` / `image.attach` use). Cap: 25 MiB (hermes
//! `CHAT_IMAGE_MAX_BYTES`); allowed: png/jpg/jpeg/gif/webp/bmp.

use axum::http::StatusCode;
use serde_json::{json, Value};

/// hermes `WEBAPP_ATTACHMENT_MAX_BYTES`.
pub const WEBAPP_ATTACHMENT_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// hermes `CHAT_IMAGE_MAX_BYTES`.
const CHAT_IMAGE_MAX_BYTES: u64 = 25 * 1024 * 1024;

/// `_CHAT_IMAGE_ALLOWED_EXTENSIONS`.
const CHAT_IMAGE_ALLOWED_EXTENSIONS: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"];

fn uploads_dir() -> std::path::PathBuf {
    crate::config::ulnclaw_home().join("uploads")
}

fn images_dir() -> std::path::PathBuf {
    crate::config::ulnclaw_home().join("images")
}

/// One staged file ready for `file.attach`.
pub struct StagedUpload {
    pub path: std::path::PathBuf,
    pub size: u64,
}

/// `POST /api/chat/file-upload` — stage one user-selected browser file.
pub async fn stage_file_upload(
    bytes: Vec<u8>,
    filename: &str,
) -> Result<StagedUpload, (StatusCode, String)> {
    if bytes.len() as u64 > WEBAPP_ATTACHMENT_MAX_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "File is too large; cap is {} MiB",
                WEBAPP_ATTACHMENT_MAX_BYTES / (1024 * 1024)
            ),
        ));
    }
    let dir = uploads_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("could not create uploads dir: {e}")))?;
    let name = sanitize_filename(filename);
    // Unique 0600 staging target: timestamp + name, uniquified on collision.
    let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let mut target = dir.join(format!("{ts}_{name}"));
    let mut attempt = 0u32;
    while target.exists() {
        attempt += 1;
        target = dir.join(format!("{ts}_{attempt}_{name}"));
    }
    tokio::fs::write(&target, &bytes)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("could not write upload: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
    }
    Ok(StagedUpload {
        size: bytes.len() as u64,
        path: target,
    })
}

fn sanitize_filename(raw: &str) -> String {
    let candidate = std::path::Path::new(raw.trim())
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    let cleaned: String = candidate
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        "attachment".into()
    } else {
        cleaned
    }
}

/// `_chat_image_extension` — sniff the magic bytes; fall back to the
/// filename extension only when the content isn't recognized.
fn chat_image_extension(data: &[u8], fallback_filename: &str) -> Option<&'static str> {
    const MAGIC: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", ".png"),
        (b"\xff\xd8\xff", ".jpg"),
        (b"GIF87a", ".gif"),
        (b"GIF89a", ".gif"),
        (b"BM", ".bmp"),
    ];
    for (magic, ext) in MAGIC {
        if data.starts_with(magic) {
            return Some(ext);
        }
    }
    // webp: "RIFF....WEBP"
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some(".webp");
    }
    let ext = std::path::Path::new(fallback_filename)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    CHAT_IMAGE_ALLOWED_EXTENSIONS
        .iter()
        .find(|allowed| **allowed == format!(".{ext}"))
        .copied()
}

/// `POST /api/chat/image-upload` — persist a browser clipboard image where
/// the agent can read it. Body: `{"data_url": "data:image/png;base64,...",
/// "filename": "pasted.png"}`.
pub async fn stage_image_upload(
    data_url: &str,
    filename: &str,
) -> Result<Value, (StatusCode, String)> {
    let (data, mime_type) = decode_data_url(data_url)?;
    if !mime_type.to_lowercase().starts_with("image/") {
        return Err((StatusCode::BAD_REQUEST, "Upload payload must be an image".into()));
    }
    if data.len() as u64 > CHAT_IMAGE_MAX_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Image is too large; cap is {} MB", CHAT_IMAGE_MAX_BYTES / (1024 * 1024)),
        ));
    }
    let ext = chat_image_extension(&data, filename)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Unsupported image type".into()))?;
    let dir = images_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Could not create image directory: {e}")))?;
    let stem = {
        let base = sanitize_filename(filename);
        let stem = std::path::Path::new(&base)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let cleaned: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let cleaned = cleaned.trim_matches(|c| matches!(c, '.' | '_' | '-')).to_string();
        if cleaned.is_empty() {
            "pasted-image".to_string()
        } else {
            cleaned
        }
    };
    let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let random = random_hex_4();
    let target = dir.join(format!("dashboard_{ts}_{random}_{stem}{ext}"));
    tokio::fs::write(&target, &data)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Could not write image: {e}")))?;
    Ok(json!({
        "ok": true,
        "path": target.to_string_lossy(),
        "name": target.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
        "bytes": data.len(),
        "mime_type": mime_type,
    }))
}

fn decode_data_url(data_url: &str) -> Result<(Vec<u8>, String), (StatusCode, String)> {
    use base64::Engine as _;
    let text = data_url.trim();
    if !text.starts_with("data:") || !text.contains(',') {
        return Err((StatusCode::BAD_REQUEST, "Upload payload must be a data URL".into()));
    }
    let (header, encoded) = text.split_once(',').expect("checked above");
    let mime_type = header[5..]
        .split(';')
        .next()
        .filter(|m| !m.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    if !header.contains(";base64") {
        return Err((StatusCode::BAD_REQUEST, "Upload payload must be base64 encoded".into()));
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Upload payload is not valid base64".into()))?;
    Ok((data, mime_type))
}

fn random_hex_4() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let salt = std::process::id() as u128;
    format!("{:08x}", (nanos ^ (salt << 64)) & 0xffff_ffff)
}

/// `GET /api/chat/workspaces` — projects + discovered repos a fresh chat
/// may start in (hermes `get_chat_workspaces` parity). Without a
/// projects.db parity layer the scan is a no-op; the response still carries
/// the home directory and launch cwd the desktop's workspace picker needs.
pub async fn chat_workspaces(_scan: bool) -> Value {
    let home = crate::config::ulnclaw_home();
    json!({
        "projects": [],
        "repos": [],
        "default_cwd": std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "home": home.to_string_lossy(),
        "scan_enabled": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_is_sanitized() {
        // Path components are stripped: only the final name survives.
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(""), "attachment");
        assert_eq!(sanitize_filename(".hidden"), "hidden");
    }

    #[test]
    fn detected_image_extensions_match_magic_bytes() {
        assert_eq!(chat_image_extension(b"\x89PNG\r\n\x1a\nrest", "x.bin"), Some(".png"));
        assert_eq!(chat_image_extension(b"\xff\xd8\xff\xe0", "x.bin"), Some(".jpg"));
        assert_eq!(chat_image_extension(b"GIF89a123", "x.bin"), Some(".gif"));
        assert_eq!(chat_image_extension(b"RIFF1234WEBP", "x.bin"), Some(".webp"));
        assert_eq!(chat_image_extension(b"notanimage", "x.png"), Some(".png"));
        assert_eq!(chat_image_extension(b"notanimage", "x.exe"), None);
    }

    #[test]
    fn data_url_decoding_follows_hermes_contract() {
        let (data, mime) = decode_data_url("data:image/png;base64,aGk=").unwrap();
        assert_eq!(data, b"hi");
        assert_eq!(mime, "image/png");
        assert!(decode_data_url("http://x/y").is_err());
        assert!(decode_data_url("data:image/png,raw").is_err());
    }
}
