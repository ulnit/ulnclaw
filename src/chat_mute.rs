//! Per-chat mute store for the gateway (the `/mute` toggle) — the ulnclaw
//! port of hermes `gateway/chat_mute.py`.
//!
//! "Be quiet" is a *state command handled by the harness*, not
//! conversational input the model gets to argue with. While a chat is
//! muted the gateway drops a person's ordinary messages there
//! deterministically — no agent turn, no tokens, no reply. Slash commands
//! always pierce the mute so a second `/mute` (and everything else) keeps
//! working.
//!
//! A message is judged by when it ARRIVED, not by when it reaches the gate.
//! State lives in `{ULNCLAW_HOME}/.chat_mutes.json` so a mute survives
//! gateway restarts. Keys are the runner's `(bot, chat)` key
//! (`[<bot profile>:]<platform>:<chat_id>`), so two bots in one chat mute
//! independently. Each entry is the chat's recent mute intervals,
//! `{"intervals": [[<muted at>, <ends at|null>], ...]}`: null is
//! indefinite, an unmute closes the live one at the unmute's arrival, and
//! `/mute <duration>` while muted moves its end, never its start. Closed
//! intervals are kept briefly for messages still in a text batch, then
//! pruned on the next write.
//!
//! Reads never fail: an unreadable or corrupt store reads as "nothing
//! muted" (fail-open — a broken marker file must never silence every chat).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MUTE_STORE_FILENAME: &str = ".chat_mutes.json";
/// How long a closed interval still judges late-flushed messages.
const CLOSED_RETENTION_S: f64 = 600.0;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct MuteEntry {
    /// `[start, end]` pairs; `end == None` means indefinite.
    intervals: Vec<(f64, Option<f64>)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct MuteStore {
    #[serde(flatten)]
    chats: HashMap<String, MuteEntry>,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `{ULNCLAW_HOME}/.chat_mutes.json`.
pub fn store_path() -> PathBuf {
    crate::config::ulnclaw_home().join(MUTE_STORE_FILENAME)
}

fn load_store() -> MuteStore {
    // Fail-open: unreadable or corrupt → nothing muted.
    std::fs::read_to_string(store_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_store(store: &MuteStore) {
    let path = store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(store) {
        // Atomic write (tmp + rename) so a crash mid-write never corrupts
        // the store (hermes `atomic_json_write`).
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn end_of(end: Option<f64>) -> f64 {
    // An unparsable end degrades to indefinite: the user asked for silence.
    end.unwrap_or(f64::INFINITY)
}

fn live_interval(intervals: &[(f64, Option<f64>)], at: f64) -> Option<usize> {
    intervals
        .iter()
        .position(|(start, end)| *start <= at && at < end_of(*end))
}

/// True when the chat under `key` was muted at `at` (default: now).
pub fn is_muted(key: &str, at: Option<f64>) -> bool {
    let at = at.unwrap_or_else(now_secs);
    let store = load_store();
    store
        .chats
        .get(key)
        .map(|entry| live_interval(&entry.intervals, at).is_some())
        .unwrap_or(false)
}

/// True when some chat has a mute on record: no store means no per-message
/// key lookup.
pub fn any_mutes() -> bool {
    !load_store().chats.is_empty()
}

/// Mute `key` from `at` (the `/mute`'s arrival; default now), indefinitely
/// or for `duration_seconds`. A mute already live at `at` keeps its start
/// and takes the new end, so a message that arrived during it stays muted.
/// Returns `(muted_at, expires_at)` of the live mute.
pub fn set_chat_mute(key: &str, duration_seconds: Option<f64>, at: Option<f64>) -> (f64, Option<f64>) {
    let start = at.unwrap_or_else(now_secs);
    let end = duration_seconds.map(|d| start + d);
    let mut store = load_store();
    let entry = store.chats.entry(key.to_string()).or_default();
    match live_interval(&entry.intervals, start) {
        Some(idx) => entry.intervals[idx].1 = end,
        None => entry.intervals.push((start, end)),
    }
    let muted_at = entry
        .intervals
        .iter()
        .find(|(s, e)| *s <= start && start < end_of(*e))
        .map(|(s, _)| *s)
        .unwrap_or(start);
    prune_and_write(&mut store, start);
    (muted_at, end)
}

/// Close `key`'s live mute at `at` (default now). Returns false when it was
/// not muted.
pub fn clear_chat_mute(key: &str, at: Option<f64>) -> bool {
    let at = at.unwrap_or_else(now_secs);
    let mut store = load_store();
    let Some(entry) = store.chats.get_mut(key) else {
        return false;
    };
    let Some(idx) = live_interval(&entry.intervals, at) else {
        return false;
    };
    entry.intervals[idx].1 = Some(at);
    prune_and_write(&mut store, at);
    true
}

fn prune_and_write(store: &mut MuteStore, now: f64) {
    let cutoff = now - CLOSED_RETENTION_S;
    for entry in store.chats.values_mut() {
        entry
            .intervals
            .retain(|(_, end)| end_of(*end) > cutoff);
    }
    store.chats.retain(|_, entry| !entry.intervals.is_empty());
    write_store(store);
}

/// Parse a `/mute` duration argument. Returns `(ok, seconds)`; `seconds` is
/// `None` for an indefinite mute (empty arg or "on"). `ok == false` means
/// the argument was unrecognized.
pub fn parse_mute_duration(arg: &str) -> (bool, Option<f64>) {
    let arg = arg.trim().to_ascii_lowercase();
    if arg.is_empty() || arg == "on" {
        return (true, None);
    }
    // ^(\\d+)\\s*(m|min|mins|minutes?|h|hr|hrs|hours?|d|days?)?$
    let bytes = arg.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == 0 {
        return (false, None);
    }
    let Ok(value) = arg[..idx].parse::<f64>() else {
        return (false, None);
    };
    if value <= 0.0 {
        return (false, None);
    }
    let unit = arg[idx..].trim_start();
    let mult = match unit {
        "" | "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86400.0,
        _ => return (false, None),
    };
    (true, Some(value * mult))
}

/// Human-readable remaining time for a mute entry ("" when indefinite).
pub fn format_remaining(expires_at: Option<f64>, now: Option<f64>) -> String {
    let Some(expires) = expires_at else {
        return String::new();
    };
    let now = now.unwrap_or_else(now_secs);
    let remaining = (expires - now).max(0.0);
    let total = remaining.round() as i64;
    let (h, rem) = (total / 3600, total % 3600);
    let (m, s) = (rem / 60, rem % 60);
    let mut parts: Vec<String> = Vec::new();
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s}s"));
    }
    parts.join("")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home_tag() -> String {
        format!("mute-test-{}", std::process::id())
    }

    #[test]
    fn duration_parsing() {
        assert_eq!(parse_mute_duration(""), (true, None));
        assert_eq!(parse_mute_duration("on"), (true, None));
        assert_eq!(parse_mute_duration("30m"), (true, Some(1800.0)));
        assert_eq!(parse_mute_duration("2h"), (true, Some(7200.0)));
        assert_eq!(parse_mute_duration("1d"), (true, Some(86400.0)));
        assert_eq!(parse_mute_duration("45"), (true, Some(2700.0)));
        assert_eq!(parse_mute_duration("90min"), (true, Some(5400.0)));
        assert_eq!(parse_mute_duration("0"), (false, None));
        assert_eq!(parse_mute_duration("-5m"), (false, None));
        assert_eq!(parse_mute_duration("abc"), (false, None));
        assert_eq!(parse_mute_duration("5x"), (false, None));
    }

    #[test]
    fn format_remaining_labels() {
        assert_eq!(format_remaining(None, None), "");
        assert_eq!(format_remaining(Some(100.0), Some(10.0)), "1m30s");
        assert_eq!(format_remaining(Some(5.0), Some(10.0)), "0s");
    }

    // The store tests below share one on-disk store file; run them under a
    // mutex so parallel test threads don't clobber each other's writes.
    static STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn store_roundtrip() {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{}-roundtrip", temp_home_tag());
        let t0 = 1_000_000.0;
        assert!(!is_muted(&key, Some(t0)));
        let (muted_at, expires) = set_chat_mute(&key, Some(60.0), Some(t0));
        assert_eq!(muted_at, t0);
        assert_eq!(expires, Some(t0 + 60.0));
        assert!(is_muted(&key, Some(t0 + 30.0)));
        assert!(!is_muted(&key, Some(t0 + 61.0)), "timed mute expires");
        // Re-muting while live moves the end, never the start.
        let (muted_at_2, expires_2) = set_chat_mute(&key, Some(120.0), Some(t0 + 10.0));
        assert_eq!(muted_at_2, t0, "start preserved");
        assert_eq!(expires_2, Some(t0 + 10.0 + 120.0));
        assert!(clear_chat_mute(&key, Some(t0 + 20.0)));
        assert!(!is_muted(&key, Some(t0 + 25.0)), "unmute closes the live interval");
        assert!(!clear_chat_mute(&key, Some(t0 + 30.0)), "second unmute is a no-op");
        let _ = std::fs::remove_file(store_path());
    }

    #[test]
    fn store_roundtrip_serial() {
        store_roundtrip();
    }

    #[test]
    fn indefinite_mute() {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{}-indef", temp_home_tag());
        let t0 = 2_000_000.0;
        let (muted_at, expires) = set_chat_mute(&key, None, Some(t0));
        assert_eq!(muted_at, t0);
        assert_eq!(expires, None);
        assert!(is_muted(&key, Some(t0 + 1.0)));
        assert!(is_muted(&key, Some(t0 + 100_000.0)), "indefinite mute never expires");
        assert!(clear_chat_mute(&key, Some(t0 + 5.0)));
        assert!(!is_muted(&key, Some(t0 + 6.0)));
        let _ = std::fs::remove_file(store_path());
    }
}
