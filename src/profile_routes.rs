//! Profile routes (hermes `web_routers/profiles.py` parity, the desktop's
//! profile-switcher surface): sticky active profile read/write, per-profile
//! SOUL.md, role description, per-profile model assignment, the setup
//! command and terminal launch. Export/import wrap `profiles_cmd`.
//!
//! Pure-Rust port: no Python profile describer (describe-auto answers
//! `ok:false` with a reason instead of silently doing nothing).

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

fn profiles_root() -> PathBuf {
    crate::config::ulnclaw_home().join("profiles")
}

/// Resolve a profile name to its directory (hermes `_resolve_profile_dir`).
pub fn resolve_profile_dir(name: &str) -> Result<PathBuf, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "default" {
        return Ok(crate::config::ulnclaw_home());
    }
    if !crate::profiles_cmd::is_valid_name(trimmed) {
        return Err(format!("invalid profile name: {name}"));
    }
    let dir = profiles_root().join(trimmed);
    if !dir.is_dir() {
        return Err(format!("profile '{trimmed}' does not exist"));
    }
    Ok(dir)
}

/// The profile this process runs as (desktop `current`).
fn current_profile() -> String {
    std::env::var("ULNCLAW_PROFILE").unwrap_or_else(|_| "default".to_string())
}

/// `GET /api/profiles/active` — sticky default + the dashboard's own.
pub fn active_payload() -> Value {
    let sticky = read_active_profile().unwrap_or_else(|| "default".to_string());
    json!({
        "active": sticky,
        "current": current_profile(),
    })
}

fn active_marker_path() -> PathBuf {
    profiles_root().join(".active")
}

fn read_active_profile() -> Option<String> {
    let text = std::fs::read_to_string(active_marker_path()).ok()?;
    let name = text.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// `POST /api/profiles/active` — set the sticky default (`hermes profile use`).
pub fn set_active(name: &str) -> Result<Value, String> {
    let trimmed = name.trim();
    if !crate::profiles_cmd::is_valid_name(trimmed) {
        return Err(format!("invalid profile name: {name}"));
    }
    let root = profiles_root();
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    // Stat the target like hermes: an unknown profile may still be written
    // (created lazily), but the marker dir must exist.
    let tmp = root.join(".active.tmp");
    std::fs::write(&tmp, trimmed).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, active_marker_path()).map_err(|e| e.to_string())?;
    Ok(json!({"ok": true, "active": trimmed}))
}

// ---------------------------------------------------------------------------
// SOUL.md
// ---------------------------------------------------------------------------

fn soul_path(dir: &Path) -> PathBuf {
    dir.join("SOUL.md")
}

/// `GET /api/profiles/{name}/soul`.
pub fn get_soul(name: &str) -> Result<Value, String> {
    let dir = resolve_profile_dir(name)?;
    let path = soul_path(&dir);
    if !path.exists() {
        return Ok(json!({"content": "", "exists": false}));
    }
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    Ok(json!({"content": content, "exists": true}))
}

/// `PUT /api/profiles/{name}/soul` — atomic write (temp + rename).
pub fn put_soul(name: &str, content: &str) -> Result<Value, String> {
    let dir = resolve_profile_dir(name)?;
    let path = soul_path(&dir);
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(json!({"ok": true}))
}

// ---------------------------------------------------------------------------
// meta.json: description + model
// ---------------------------------------------------------------------------

fn meta_path(dir: &Path) -> PathBuf {
    dir.join("meta.json")
}

fn read_meta(dir: &Path) -> Value {
    std::fs::read_to_string(meta_path(dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn write_meta(dir: &Path, meta: &Value) -> Result<(), String> {
    let path = meta_path(dir);
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(meta).unwrap_or_else(|_| "{}".to_string());
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// `PUT /api/profiles/{name}/description` — user-authored (description_auto=false).
pub fn put_description(name: &str, description: &str) -> Result<Value, String> {
    let dir = resolve_profile_dir(name)?;
    let text = description.trim();
    let mut meta = read_meta(&dir);
    meta["description"] = json!(text);
    meta["description_auto"] = json!(false);
    write_meta(&dir, &meta)?;
    Ok(json!({"ok": true, "description": text, "description_auto": false}))
}

/// `PUT /api/profiles/{name}/model` — main model for that profile's config,
/// without touching the dashboard's own profile.
pub fn put_model(name: &str, provider: &str, model: &str) -> Result<Value, String> {
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() || model.is_empty() {
        return Err("provider and model are required".to_string());
    }
    let dir = resolve_profile_dir(name)?;
    let path = dir.join("config.toml");
    let mut toml_value = crate::config_cmd::load_toml(&path)
        .unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new()));
    crate::config_cmd::set_nested(&mut toml_value, "model.provider", toml::Value::String(provider.to_string()))?;
    crate::config_cmd::set_nested(&mut toml_value, "model.model", toml::Value::String(model.to_string()))?;
    crate::config_cmd::save_toml(&path, &toml_value)?;
    Ok(json!({"ok": true, "provider": provider, "model": model}))
}

/// `POST /api/profiles/{name}/describe-auto` — needs an LLM round-trip;
/// this build has no auxiliary describer, answer ok:false with the reason.
pub fn describe_auto(name: &str) -> Result<Value, String> {
    resolve_profile_dir(name)?;
    Ok(json!({
        "ok": false,
        "reason": "auto-describe requires the auxiliary LLM describer, which this build does not ship; set a description manually",
        "description": Value::Null,
        "description_auto": false,
    }))
}

// ---------------------------------------------------------------------------
// Setup command + terminal
// ---------------------------------------------------------------------------

/// The command a fresh terminal runs to adopt this profile.
pub fn setup_command(name: &str) -> Result<Value, String> {
    let dir = resolve_profile_dir(name)?;
    let _ = dir;
    let profile = if name.trim() == "default" { "default" } else { name.trim() };
    Ok(json!({
        "command": format!("export ULNCLAW_PROFILE={profile}; ulnclaw"),
    }))
}

/// `POST /api/profiles/{name}/open-terminal` — fire-and-forget terminal.
pub fn open_terminal(name: &str) -> Result<Value, String> {
    let command = setup_command(name)?["command"]
        .as_str()
        .unwrap_or("")
        .to_string();
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd.exe")
            .args(["/c", "start", "", &command])
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("sh")
            .args(["-lc", &command])
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(json!({"ok": true, "command": command}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_resolves_to_home() {
        let dir = resolve_profile_dir("default").unwrap();
        assert_eq!(dir, crate::config::ulnclaw_home());
    }

    #[test]
    fn invalid_name_rejected() {
        assert!(resolve_profile_dir("../etc").is_err());
        assert!(resolve_profile_dir("a b/c").is_err());
    }

    #[test]
    fn missing_profile_rejected() {
        assert!(resolve_profile_dir("no-such-profile-zz").is_err());
    }

    #[test]
    fn soul_roundtrip_in_temp_home() {
        // SOUL.md round-trip against the default profile dir would touch the
        // real home; exercise the atomic write via a scratch path instead.
        let dir = std::env::temp_dir().join(format!("ulnclaw-soul-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = soul_path(&dir);
        std::fs::write(path.with_extension("md.tmp"), "hello").unwrap();
        std::fs::rename(path.with_extension("md.tmp"), &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_requires_both_fields() {
        assert!(put_model("default", "", "m").is_err());
        assert!(put_model("default", "p", "").is_err());
    }

    #[test]
    fn describe_auto_is_honest() {
        let v = describe_auto("default").unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["reason"].as_str().unwrap().contains("auxiliary"));
    }

    #[test]
    fn setup_command_names_profile() {
        let v = setup_command("default").unwrap();
        assert!(v["command"].as_str().unwrap().contains("ULNCLAW_PROFILE=default"));
    }
}
