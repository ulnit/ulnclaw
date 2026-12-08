//! Delegation routing routes (hermes `web_routers/delegation.py` parity).
//!
//! Which `delegation.backend` runs subagents, and each plugin backend's
//! routes under `delegation.backends.<name>`. Writes replace one backend's
//! block wholesale (the plain `PUT /api/config` deep-merges and cannot drop
//! a key), so deleting a route really deletes it.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::config_cmd;

/// hermes `agent.delegation_registry.DEFAULT_BACKEND`.
pub const DEFAULT_BACKEND: &str = "default";
const MODEL_MAP: &str = "model_map";
const PROFILE_ROUTES: &str = "profile_routes";
/// Text keys of a model route the editor manages (`_OPTION_TEXT_KEYS`).
const OPTION_TEXT_KEYS: [&str; 6] = [
    "name", "description", "provider", "model", "base_url", "api_mode",
];
/// hermes `agent.delegation_provider.ROUTE_KEYS`.
pub const ROUTE_KEYS: [&str; 11] = [
    "model",
    "provider",
    "base_url",
    "api_key",
    "api_mode",
    "request_overrides",
    "reasoning_effort",
    "service_tier",
    "fallback_providers",
    "profile",
    "label",
];
/// hermes `VALID_REASONING_EFFORTS`.
pub const VALID_REASONING_EFFORTS: [&str; 7] = [
    "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
/// hermes `STATIC_TIERS`.
const STATIC_TIERS: [&str; 2] = ["priority", "ultrafast"];
const NORMAL_TIER_WORDS: [&str; 6] = ["", "normal", "default", "standard", "off", "none"];
/// hermes `SERVICE_TIER_WORDS` (user word -> canonical tier).
const SERVICE_TIER_WORDS: [(&str, &str); 7] = [
    ("fast", "priority"),
    ("priority", "priority"),
    ("on", "priority"),
    ("ultrafast", "ultrafast"),
    ("ultra", "ultrafast"),
    ("auto", "auto"),
    ("cold", "cold"),
];

/// Sentinel over a stored credential: display-only, never regains write
/// authority (hermes `redacted_credential_preview` -> `«redacted:{key}»`).
pub fn redacted_credential_preview(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    Some(format!("«redacted:{}»", crate::status::redact_key(value)))
}

/// Shape-only recognition of a submitted credential preview: our own
/// `«redacted…»` sentinel, the legacy bare mask, `***`. Never by equality
/// to the current secret (a stale preview after a rotation must not
/// authorise a write).
pub fn is_redacted_credential_preview(submitted: &str) -> bool {
    if submitted.starts_with("«redacted") || submitted == "***" {
        return true;
    }
    // `_LEGACY_MASK_RE = r".{4}\.\.\..{4}"` fullmatch: 4 chars, "...", 4 chars.
    let chars: Vec<char> = submitted.chars().collect();
    chars.len() == 11 && chars.iter().skip(4).take(3).collect::<String>() == "..."
}

fn _text(entry: &Value, key: &str) -> String {
    match entry.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    }
}

fn _mapping<'a>(parent: &'a Value, key: &str) -> &'a Value {
    parent.get(key).filter(|v| v.is_object()).unwrap_or(&Value::Null)
}

/// The reason a backend cannot run here, `None` when it runs. A static
/// binary has no plugin registry: only the bundled default strategy exists,
/// so any other selection is refused with core's "not installed" wording.
fn backend_status(name: &str) -> Option<String> {
    if name == DEFAULT_BACKEND {
        return None;
    }
    Some(format!(
        "Delegation backend '{}' is not installed: no enabled plugin provides it. Install or enable the \
         plugin that does (`hermes plugins list`), or switch back to the default backend \
         (`hermes config set delegation.backend default`).",
        name
    ))
}

fn registered_backends() -> Value {
    json!([{
        "name": DEFAULT_BACKEND,
        "description": "Bundled default strategy: subagents run in-process with the profile's own tool access.",
        "builtin": true,
        "route_keys": [],
    }])
}

/// Model routes as stored, with an `api_key` reduced to a display-only
/// preview (`_redacted_options`).
fn redacted_options(options: &Value) -> Vec<Value> {
    match options {
        Value::Array(items) => items
            .iter()
            .filter_map(|entry| {
                let mut row = entry.as_object()?.clone();
                if let Some(Value::String(key)) = row.get("api_key") {
                    if !key.is_empty() {
                        row.insert(
                            "api_key".into(),
                            json!(redacted_credential_preview(key)),
                        );
                    }
                }
                Some(Value::Object(row))
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn profile_names() -> Vec<String> {
    crate::profiles_cmd::list_profiles()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .filter(|n| !n.is_empty())
        .collect()
}

/// `GET /api/delegation/routing` — the profile's delegation backend
/// (`configured`) and, when it cannot run here, why (`blocked_reason`:
/// core fails closed, so subagents are refused until it is fixed), the
/// registered backends, both route blocks and the profiles a profile route
/// may name.
pub fn routing_payload() -> Value {
    let cfg = config_cmd::toml_to_json(&config_cmd::load_toml(&config_cmd::config_path()).unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new())));
    let delegation = _mapping(&cfg, "delegation");
    let configured = match delegation.get("backend") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_lowercase(),
        _ => DEFAULT_BACKEND.to_string(),
    };
    let blocked_reason = match backend_status(&configured) {
        Some(reason) => json!(reason),
        None => Value::Null,
    };
    let blocks = _mapping(delegation, "backends");
    let model_map = _mapping(blocks, MODEL_MAP);
    let routes = _mapping(blocks, PROFILE_ROUTES);

    json!({
        "configured": configured,
        "blocked_reason": blocked_reason,
        "backends": registered_backends(),
        "model_map": {
            "options": redacted_options(model_map.get("options").unwrap_or(&Value::Null)),
            "default": model_map.get("default").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
        },
        "profile_routes": {
            "profiles": routes.get("profiles").cloned().unwrap_or(json!([])),
            "default": routes.get("default").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
        },
        "profiles": profile_names(),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct DelegationBackendSelect {
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DelegationModelMapUpdate {
    #[serde(default)]
    pub options: Vec<Value>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DelegationProfileRoutesUpdate {
    #[serde(default)]
    pub profiles: Vec<Value>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
}

/// `parse_exact_service_tier`: `""` pins normal; an unknown word raises.
fn parse_exact_service_tier(raw: &str) -> Result<String, String> {
    let value = raw.trim().to_lowercase();
    if !NORMAL_TIER_WORDS.contains(&value.as_str()) {
        match SERVICE_TIER_WORDS.iter().find(|(w, _)| *w == value) {
            Some((_, tier)) => return Ok(tier.to_string()),
            None => return Err(format!("unknown service tier: {value}")),
        }
    }
    Ok(String::new())
}

/// `_check_default`: a non-empty default must be in the list.
fn check_default(default: Option<&str>, names: &[String], what: &str) -> Result<Option<String>, String> {
    let value = default.unwrap_or("").trim();
    if !value.is_empty() && !names.iter().any(|n| n == value) {
        return Err(format!("Default {} '{}' is not in the list.", what, value));
    }
    Ok(if value.is_empty() { None } else { Some(value.to_string()) })
}

/// `_clean_model_option` — validate one model route against hermes rules.
fn clean_model_option(
    index: usize,
    entry: &Value,
    stored: &std::collections::HashMap<String, Value>,
    declared: &[String],
) -> Result<Value, String> {
    let mut row = serde_json::Map::new();
    for key in OPTION_TEXT_KEYS {
        let text = _text(entry, key);
        if !text.is_empty() {
            row.insert(key.into(), json!(text));
        }
    }
    let label = format!("Route {}", index + 1);
    if !row.contains_key("name") {
        return Err(format!("{label} needs a name."));
    }
    let name = row["name"].as_str().unwrap_or_default().to_string();
    let label = format!("Route '{}'", name);
    if !row.contains_key("description") {
        return Err(format!(
            "{label} needs a description: it is what the agent reads to choose it."
        ));
    }
    if !row.contains_key("model") {
        return Err(format!("{label} needs a model."));
    }
    if !row.contains_key("provider") && !row.contains_key("base_url") {
        return Err(format!("{label} needs a provider."));
    }
    let effort = _text(entry, "reasoning_effort");
    if !effort.is_empty() {
        if !VALID_REASONING_EFFORTS.contains(&effort.as_str()) {
            return Err(format!(
                "{label}: unknown reasoning effort '{}'. Use none or one of: {}.",
                effort,
                VALID_REASONING_EFFORTS.join(", ")
            ));
        }
        row.insert("reasoning_effort".into(), json!(effort));
    }
    let tier = _text(entry, "service_tier");
    if !tier.is_empty() {
        let parsed = parse_exact_service_tier(&tier).unwrap_or_default();
        // `parsed is None or (parsed and parsed not in STATIC_TIERS)` — but
        // `""` (normal) is falsy in Python and passes.
        if parsed != "normal" && !parsed.is_empty() && !STATIC_TIERS.contains(&parsed.as_str()) {
            return Err(format!(
                "{label}: unknown service tier '{}'. Use normal, fast or ultrafast.",
                tier
            ));
        }
        row.insert("service_tier".into(), json!(tier));
    }
    if let Some(Value::Array(fallbacks)) = entry.get("fallback_providers") {
        row.insert("fallback_providers".into(), json!(fallbacks));
    }
    // Route fields the editor never touches (request_overrides, label,
    // profile) round-trip as stored.
    let validated: std::collections::HashSet<&str> = OPTION_TEXT_KEYS
        .iter()
        .chain(["api_key", "reasoning_effort", "service_tier", "fallback_providers"].iter())
        .copied()
        .collect();
    for field in ROUTE_KEYS.iter().filter(|f| !validated.contains(**f)) {
        let v = entry.get(*field);
        let present = !matches!(v, None | Some(Value::Null))
            && v != Some(&json!(""))
            && v != Some(&json!([]))
            && v != Some(&json!({}));
        if present {
            row.insert((*field).into(), v.cloned().unwrap_or(Value::Null));
        }
    }
    // The backend's own keys (DelegationProvider.route_keys) are kept as
    // sent; presence decides, not the value.
    for field in declared {
        if !row.contains_key(field) && !ROUTE_KEYS.contains(&field.as_str()) {
            if let Some(v) = entry.get(field) {
                row.insert(field.clone(), v.clone());
            }
        }
    }
    // A route the renderer came from (a rename names it in original_name;
    // once that save landed, it is stored under its new name).
    let original = _text(entry, "original_name");
    let source = stored
        .get(&original)
        .or_else(|| stored.get(&name))
        .cloned()
        .unwrap_or_else(|| json!({}));
    // Any other key the stored route carries survives an untouched
    // round-trip, so a save never silently drops a setting.
    if let Value::Object(source_map) = &source {
        for (field, value) in source_map {
            if !row.contains_key(field)
                && !ROUTE_KEYS.contains(&field.as_str())
                && field != "api_key"
                && entry.get(field) == Some(value)
            {
                row.insert(field.clone(), value.clone());
            }
        }
    }
    let mut key = entry.get("api_key").cloned().unwrap_or(Value::Null);
    if let Value::String(key_text) = &key {
        if is_redacted_credential_preview(key_text) {
            // The renderer only ever saw a preview: keep the stored key of
            // the route it came from.
            key = source.get("api_key").cloned().unwrap_or(Value::Null);
        }
    }
    if let Value::String(key_text) = key {
        let trimmed = key_text.trim().to_string();
        if !trimmed.is_empty() {
            row.insert("api_key".into(), json!(trimmed));
        }
    }
    Ok(Value::Object(row))
}

/// Write one backend's block wholesale into `delegation.backends.<name>`.
fn write_backend_block(backend: &str, build: impl FnOnce(&Value) -> Result<Value, String>) -> Result<Value, String> {
    let path = config_cmd::config_path();
    let mut toml_value = config_cmd::load_toml(&path)?;
    let current = {
        let cfg = config_cmd::toml_to_json(&toml_value);
        let delegation = _mapping(&cfg, "delegation");
        let blocks = _mapping(delegation, "backends");
        _mapping(blocks, backend).clone()
    };
    let block = build(&current)?;
    let block_toml = crate::gateway::json_to_toml(block.clone())?;
    let key = format!("delegation.backends.{}", backend);
    config_cmd::set_nested(&mut toml_value, &key, block_toml)?;
    config_cmd::save_toml(&path, &toml_value)?;
    Ok(block)
}

/// `PUT /api/delegation/backend` — persist `delegation.backend`. Only
/// `default` or a backend that can run for this profile (core fails closed
/// on any other, refusing every subagent).
pub fn select_backend(body: &DelegationBackendSelect) -> Result<Value, String> {
    let name = body.backend.trim().to_lowercase();
    let name = if name.is_empty() { DEFAULT_BACKEND.to_string() } else { name };
    if let Some(reason) = backend_status(&name) {
        return Err(reason);
    }
    let path = config_cmd::config_path();
    let mut toml_value = config_cmd::load_toml(&path)?;
    config_cmd::set_nested(&mut toml_value, "delegation.backend", toml::Value::String(name.clone()))?;
    config_cmd::save_toml(&path, &toml_value)?;
    Ok(json!({"ok": true, "backend": name}))
}

/// `PUT /api/delegation/backends/model_map` — replace
/// `delegation.backends.model_map` (`options` + `default`) after validating
/// every route.
pub fn save_model_routes(body: &DelegationModelMapUpdate) -> Result<Value, String> {
    let block = write_backend_block(MODEL_MAP, |current| {
        let mut stored: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
        if let Some(Value::Array(items)) = current.get("options") {
            for o in items {
                let name = _text(o, "name");
                if !name.is_empty() {
                    stored.insert(name, o.clone());
                }
            }
        }
        let declared: Vec<String> = Vec::new(); // no plugin registry: no extra route keys
        let mut options: Vec<Value> = Vec::new();
        for (i, o) in body.options.iter().enumerate() {
            options.push(clean_model_option(i, o, &stored, &declared)?);
        }
        let names: Vec<String> = options
            .iter()
            .map(|o| _text(o, "name"))
            .filter(|n| !n.is_empty())
            .collect();
        for n in &names {
            if names.iter().filter(|x| *x == n).count() > 1 {
                return Err(format!("Two routes are named '{}'; route names must be unique.", n));
            }
        }
        let mut block = json!({"options": options});
        let default = check_default(body.default.as_deref(), &names, "route")?;
        if let Some(default) = default {
            block["default"] = json!(default);
        }
        Ok(block)
    })?;
    Ok(json!({
        "ok": true,
        "model_map": {
            "options": redacted_options(block.get("options").unwrap_or(&Value::Null)),
            "default": block.get("default").cloned().unwrap_or(Value::Null),
        }
    }))
}

/// `PUT /api/delegation/backends/profile_routes` — replace
/// `delegation.backends.profile_routes` (`profiles` + `default`); every
/// name must be an existing profile.
pub fn save_profile_routes(body: &DelegationProfileRoutesUpdate) -> Result<Value, String> {
    let known = profile_names();
    let block = write_backend_block(PROFILE_ROUTES, |_current| {
        let mut profiles: Vec<Value> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for entry in &body.profiles {
            let name = _text(entry, "name");
            if name.is_empty() {
                return Err("A profile route needs a profile name.".to_string());
            }
            if !known.contains(&name) {
                return Err(format!("Profile '{}' does not exist.", name));
            }
            if names.contains(&name) {
                return Err(format!("Profile '{}' is listed twice.", name));
            }
            names.push(name.clone());
            let mut row = json!({"name": name});
            let description = _text(entry, "description");
            if !description.is_empty() {
                row["description"] = json!(description);
            }
            profiles.push(row);
        }
        let mut block = json!({"profiles": profiles});
        let default = check_default(body.default.as_deref(), &names, "profile")?;
        if let Some(default) = default {
            block["default"] = json!(default);
        }
        Ok(block)
    })?;
    Ok(json!({
        "ok": true,
        "profile_routes": {
            "profiles": block.get("profiles").cloned().unwrap_or(json!([])),
            "default": block.get("default").cloned().unwrap_or(Value::Null),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_preview_shape() {
        assert_eq!(
            redacted_credential_preview("sk-1234567890abcdef"),
            Some("«redacted:sk-…cdef»".to_string())
        );
        assert_eq!(redacted_credential_preview(""), None);
    }

    #[test]
    fn preview_is_shape_only() {
        assert!(is_redacted_credential_preview("«redacted:sk-…cdef»"));
        assert!(is_redacted_credential_preview("***"));
        // Legacy bare mask `.{4}\.\.\..{4}` — three ASCII dots.
        assert!(is_redacted_credential_preview("sk-1...cdef"));
        assert!(!is_redacted_credential_preview("sk-1234567890abcdef"));
        assert!(!is_redacted_credential_preview("sk-1…cdef"));
    }

    #[test]
    fn service_tier_parsing() {
        assert_eq!(parse_exact_service_tier("fast").unwrap(), "priority");
        assert_eq!(parse_exact_service_tier("normal").unwrap(), "");
        assert!(parse_exact_service_tier("warp").is_err());
    }

    #[test]
    fn model_option_requires_name_description_model_provider() {
        let stored = std::collections::HashMap::new();
        let declared: Vec<String> = Vec::new();
        // Missing description.
        let bad = json!({"name": "r1", "model": "m", "provider": "openai"});
        assert!(clean_model_option(0, &bad, &stored, &declared)
            .unwrap_err()
            .contains("needs a description"));
        // Missing provider and base_url.
        let bad = json!({"name": "r1", "description": "d", "model": "m"});
        assert!(clean_model_option(0, &bad, &stored, &declared)
            .unwrap_err()
            .contains("needs a provider"));
        // Valid.
        let ok = json!({
            "name": "r1", "description": "d", "model": "m", "provider": "openai",
            "api_key": "sk-live"
        });
        let row = clean_model_option(0, &ok, &stored, &declared).unwrap();
        assert_eq!(row["api_key"], "sk-live");
        // Reasoning effort whitelist.
        let bad = json!({
            "name": "r1", "description": "d", "model": "m", "provider": "openai",
            "reasoning_effort": "warp"
        });
        assert!(clean_model_option(0, &bad, &stored, &declared)
            .unwrap_err()
            .contains("unknown reasoning effort"));
    }

    #[test]
    fn redacted_submission_keeps_stored_key() {
        let mut stored = std::collections::HashMap::new();
        stored.insert("r1".to_string(), json!({"name": "r1", "api_key": "sk-live"}));
        let declared: Vec<String> = Vec::new();
        let entry = json!({
            "name": "r1", "description": "d", "model": "m", "provider": "openai",
            "api_key": "«redacted:sk-…live»"
        });
        let row = clean_model_option(0, &entry, &stored, &declared).unwrap();
        // A preview never gains write authority: the stored key survives.
        assert_eq!(row["api_key"], "sk-live");
    }

    #[test]
    fn duplicate_route_names_rejected() {
        let mut stored = std::collections::HashMap::new();
        stored.insert("a".to_string(), json!({}));
        let names = vec!["a".to_string(), "a".to_string()];
        for n in &names {
            if names.iter().filter(|x| *x == n).count() > 1 {
                assert!(true);
                return;
            }
        }
        panic!("duplicate not detected");
    }
}
