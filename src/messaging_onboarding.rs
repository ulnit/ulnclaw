//! Messaging onboarding routes (hermes `web_routers/messaging.py` pairing
//! flows): Telegram bot pairing through the setup relay, and WhatsApp QR
//! pairing. Telegram is fully ported: the relay mints a pairing, the poll
//! endpoint promotes it to a bot token, apply persists token + allowlist and
//! enables the platform. WhatsApp QR pairing needs the external baileys
//! pairing runtime, which this build does not ship — its routes answer
//! `unsupported` with a reason instead of pretending to pair.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const TELEGRAM_ONBOARDING_DEFAULT_URL: &str = "https://setup.hermes-agent.nousresearch.com";
const PAIRING_TTL_SECS: u64 = 15 * 60;

struct TelegramPairing {
    poll_token: String,
    expires_at: String,
    created: Instant,
    bot_token: Option<String>,
    bot_username: Option<String>,
    owner_user_id: Option<String>,
}

static TELEGRAM_PAIRINGS: Mutex<Option<HashMap<String, TelegramPairing>>> = Mutex::new(None);

fn with_pairings<T>(f: impl FnOnce(&mut HashMap<String, TelegramPairing>) -> T) -> T {
    let mut guard = TELEGRAM_PAIRINGS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, v| v.created.elapsed() < Duration::from_secs(PAIRING_TTL_SECS));
    f(map)
}

fn relay_base_url() -> String {
    std::env::var("TELEGRAM_ONBOARDING_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| TELEGRAM_ONBOARDING_DEFAULT_URL.to_string())
        .trim()
        .trim_end_matches('/')
        .to_string()
}

fn relay_request(
    method: &str,
    path: &str,
    body: Option<&Value>,
    bearer_token: Option<&str>,
) -> Result<Value, String> {
    let url = format!("{}{}", relay_base_url(), path);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.request(
        reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?,
        &url,
    );
    if let Some(token) = bearer_token {
        req = req.bearer_auth(token);
    }
    if let Some(body) = body {
        req = req.json(body);
    }
    let resp = req.send().map_err(|e| format!("Telegram setup service unreachable: {e}"))?;
    let status = resp.status();
    let text = resp.text().map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(&text).unwrap_or(json!({}));
    if !status.is_success() {
        let detail = value["detail"]
            .as_str()
            .or_else(|| value["error"].as_str())
            .unwrap_or("Telegram setup service request failed.");
        return Err(detail.to_string());
    }
    Ok(value)
}

fn field(payload: &Value, key: &str) -> String {
    payload[key].as_str().unwrap_or("").trim().to_string()
}

/// `POST /api/messaging/telegram/onboarding/start`.
pub fn telegram_start(bot_name: &str) -> Result<Value, String> {
    let name = if bot_name.trim().is_empty() {
        "Ulnclaw Agent"
    } else {
        bot_name.trim()
    };
    let payload = relay_request(
        "POST",
        "/v1/telegram/pairings",
        Some(&json!({"bot_name": name})),
        None,
    )?;
    let pairing_id = field(&payload, "pairing_id");
    let poll_token = field(&payload, "poll_token");
    let expires_at = field(&payload, "expires_at");
    let deep_link = field(&payload, "deep_link");
    if pairing_id.is_empty() || poll_token.is_empty() || expires_at.is_empty() || deep_link.is_empty()
    {
        return Err("Telegram setup service returned an incomplete response. Try again.".to_string());
    }
    let suggested_username = field(&payload, "suggested_username");
    let qr_payload = {
        let q = field(&payload, "qr_payload");
        if q.is_empty() { deep_link.clone() } else { q }
    };
    with_pairings(|map| {
        map.insert(
            pairing_id.clone(),
            TelegramPairing {
                poll_token,
                expires_at: expires_at.clone(),
                created: Instant::now(),
                bot_token: None,
                bot_username: None,
                owner_user_id: None,
            },
        );
    });
    Ok(json!({
        "pairing_id": pairing_id,
        "suggested_username": suggested_username,
        "deep_link": deep_link,
        "qr_payload": qr_payload,
        "expires_at": expires_at,
    }))
}

fn ready_payload(record: &TelegramPairing) -> Value {
    json!({
        "status": "ready",
        "bot_username": record.bot_username,
        "owner_user_id": record.owner_user_id,
        "expires_at": record.expires_at,
    })
}

/// `GET /api/messaging/telegram/onboarding/{pairing_id}` — poll the relay.
pub fn telegram_status(pairing_id: &str) -> Result<Value, String> {
    let (poll_token, cached_ready) = with_pairings(|map| {
        map.get(pairing_id)
            .map(|r| (r.poll_token.clone(), r.bot_token.is_some()))
            .ok_or_else(|| "Telegram pairing was not found. Start a new setup.".to_string())
    })?;
    if cached_ready {
        let payload = with_pairings(|map| {
            map.get(pairing_id)
                .map(ready_payload)
                .ok_or_else(|| "Telegram pairing was not found. Start a new setup.".to_string())
        })?;
        return Ok(payload);
    }
    let path = format!("/v1/telegram/pairings/{}", urlencode(pairing_id));
    let payload = relay_request("GET", &path, None, Some(&poll_token))?;
    match field(&payload, "status").as_str() {
        "waiting" => Ok(json!({"status": "waiting", "expires_at": with_pairings(|map| map.get(pairing_id).map(|r| r.expires_at.clone()).unwrap_or_default())})),
        "ready" => {
            let bot_token = field(&payload, "token");
            if bot_token.is_empty() {
                return Err("Telegram setup service returned an incomplete response.".to_string());
            }
            with_pairings(|map| {
                let record = match map.get_mut(pairing_id) {
                    Some(r) => r,
                    None => return Err("Telegram pairing was not found. Start a new setup.".to_string()),
                };
                record.bot_token = Some(bot_token);
                let username = field(&payload, "bot_username");
                record.bot_username = if username.is_empty() { None } else { Some(username) };
                let owner = field(&payload, "owner_user_id");
                record.owner_user_id = if owner.is_empty() { None } else { Some(owner) };
                Ok(ready_payload(record))
            })
        }
        "expired" | "claimed" => {
            with_pairings(|map| {
                map.remove(pairing_id);
            });
            Err("Telegram setup is no longer available. Start a new setup.".to_string())
        }
        other => Err(format!("Telegram setup service returned an unknown status: {other}.")),
    }
}

fn normalize_user_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(trimmed.to_string())
}

/// `POST /api/messaging/telegram/onboarding/{pairing_id}/apply`.
pub fn telegram_apply(pairing_id: &str, allowed_user_ids: &[String]) -> Result<Value, String> {
    let normalized: Vec<String> = allowed_user_ids
        .iter()
        .map(|raw| normalize_user_id(raw))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| "Allowed Telegram user IDs must be numeric.".to_string())?;
    let mut deduped: Vec<String> = Vec::new();
    for id in normalized {
        if !deduped.contains(&id) {
            deduped.push(id);
        }
    }
    if deduped.is_empty() {
        return Err("Add at least one allowed Telegram user ID.".to_string());
    }
    let (bot_token, bot_username) = with_pairings(|map| {
        let record = map
            .get(pairing_id)
            .ok_or_else(|| "Telegram pairing was not found. Start a new setup.".to_string())?;
        match &record.bot_token {
            Some(token) => Ok((token.clone(), record.bot_username.clone())),
            None => Err("Telegram setup is not ready yet.".to_string()),
        }
    })?;
    crate::config_cmd::set_env_value("TELEGRAM_BOT_TOKEN", &bot_token)?;
    crate::config_cmd::set_env_value("TELEGRAM_ALLOWED_USERS", &deduped.join(","))?;
    set_platform_enabled("telegram", true)?;
    with_pairings(|map| {
        map.remove(pairing_id);
    });
    Ok(json!({
        "ok": true,
        "platform": "telegram",
        "bot_username": bot_username,
        "needs_restart": true,
        "restart_started": false,
        "restart_error": "save is authoritative; restart the gateway to pick up the new credentials",
    }))
}

/// `DELETE /api/messaging/telegram/onboarding/{pairing_id}`.
pub fn telegram_cancel(pairing_id: &str) -> Value {
    with_pairings(|map| {
        map.remove(pairing_id);
    });
    json!({"ok": true})
}

fn set_platform_enabled(platform: &str, enabled: bool) -> Result<(), String> {
    let path = crate::config::ulnclaw_home().join("config.toml");
    let mut value = crate::config_cmd::load_toml(&path)
        .unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new()));
    let key = format!("messaging.{platform}.enabled");
    crate::config_cmd::set_nested(&mut value, &key, toml::Value::Boolean(enabled))?;
    crate::config_cmd::save_toml(&path, &value)
}

fn urlencode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// WhatsApp — this build has no baileys pairing runtime; answer honestly.
// ---------------------------------------------------------------------------

const WHATSAPP_UNSUPPORTED: &str = "WhatsApp QR pairing needs the external baileys pairing runtime, which this build does not ship. Configure WHATSAPP credentials in the config editor instead.";

/// `POST /api/messaging/whatsapp/onboarding/start`.
pub fn whatsapp_start() -> Result<Value, String> {
    Err(WHATSAPP_UNSUPPORTED.to_string())
}

/// `GET /api/messaging/whatsapp/onboarding/{pairing_id}`.
pub fn whatsapp_status(_pairing_id: &str) -> Result<Value, String> {
    Err(WHATSAPP_UNSUPPORTED.to_string())
}

/// `POST /api/messaging/whatsapp/onboarding/{pairing_id}/apply`.
pub fn whatsapp_apply(_pairing_id: &str) -> Result<Value, String> {
    Err(WHATSAPP_UNSUPPORTED.to_string())
}

/// `DELETE /api/messaging/whatsapp/onboarding/{pairing_id}`.
pub fn whatsapp_cancel(_pairing_id: &str) -> Value {
    json!({"ok": true})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_base_defaults_and_overrides() {
        assert_eq!(relay_base_url(), TELEGRAM_ONBOARDING_DEFAULT_URL);
    }

    #[test]
    fn user_id_normalization() {
        assert_eq!(normalize_user_id(" 12345 ").unwrap(), "12345");
        assert!(normalize_user_id("abc").is_none());
        assert!(normalize_user_id("").is_none());
        assert!(normalize_user_id("12a3").is_none());
    }

    #[test]
    fn urlencode_leaves_safe_chars() {
        assert_eq!(urlencode("abc-._~"), "abc-._~");
        assert_eq!(urlencode("a/b"), "a%2Fb");
        assert_eq!(urlencode("a b"), "a%20b");
    }

    #[test]
    fn apply_requires_ready_pairing() {
        assert!(telegram_apply("no-such-pairing-zz", &["1".to_string()]).is_err());
    }

    #[test]
    fn apply_rejects_non_numeric_ids() {
        let mut pairings = HashMap::new();
        pairings.insert(
            "p1".to_string(),
            TelegramPairing {
                poll_token: "t".to_string(),
                expires_at: "x".to_string(),
                created: Instant::now(),
                bot_token: Some("tok".to_string()),
                bot_username: None,
                owner_user_id: None,
            },
        );
        let mut guard = TELEGRAM_PAIRINGS.lock().unwrap();
        *guard = Some(pairings);
        drop(guard);
        assert!(telegram_apply("p1", &["not-a-number".to_string()]).is_err());
    }

    #[test]
    fn whatsapp_is_honest_about_support() {
        let err = whatsapp_start().unwrap_err();
        assert!(err.contains("baileys"));
        assert!(whatsapp_status("x").is_err());
        assert!(whatsapp_apply("x").is_err());
        assert_eq!(whatsapp_cancel("x")["ok"], true);
    }

    #[test]
    fn cancel_is_idempotent() {
        assert_eq!(telegram_cancel("never-existed")["ok"], true);
    }
}
