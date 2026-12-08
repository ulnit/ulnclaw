//! `/loop` — recurring in-session wakeups (the ulnclaw port of hermes
//! `hermes_cli/loops.py`).
//!
//! A loop is a per-session standing order: "every N minutes, run this
//! prompt". The scheduler tick (gateway idle watcher or CLI driver) claims a
//! due tick with [`LoopManager::fire_tick`], injects the wakeup-framed
//! prompt as a turn, then evaluates the finished turn with
//! [`LoopManager::complete_tick`]. The loop stops itself when the agent
//! ends a reply with `LOOP_COMPLETE`, when `--times` runs out, or when an
//! `--until` stop condition is judged met (the /goal judge, fail-open).
//!
//! State persists in the session store's `state_meta` table under
//! `loop:<session_id>` (the goals module's cache pattern), so a resumed or
//! restarted session picks its loop back up.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::goals::judge_goal;
use crate::session::sqlite::SqliteSessionStore;

pub const DEFAULT_MIN_INTERVAL_SECONDS: i64 = 30;
/// Backstop tick budget so an unattended loop can't run forever
/// (`loops.max_ticks`, 0 = unlimited).
pub const DEFAULT_MAX_TICKS: i64 = 100;
/// Self-paced mode: start at the floor, double while replies are unchanged,
/// cap at the ceiling, snap back to the floor on any change.
pub const DEFAULT_SELF_PACED_FLOOR_SECONDS: i64 = 60;
pub const DEFAULT_SELF_PACED_CEILING_SECONDS: i64 = 15 * 60;

/// Completion sentinel the wakeup prompt teaches the agent to emit.
pub const LOOP_COMPLETE_MARKER: &str = "LOOP_COMPLETE";

const META_PREFIX: &str = "loop:";

fn meta_key(session_id: &str) -> String {
    format!("{META_PREFIX}{session_id}")
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// LoopState
// ---------------------------------------------------------------------------

/// Serializable `/loop` state stored per session (hermes `LoopState`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoopState {
    pub prompt: String,
    /// `interval` (fixed cadence) or `self_paced` (backs off while output
    /// is unchanged).
    pub mode: String,
    pub interval_seconds: f64,
    pub current_delay: f64,
    pub times: i64,
    pub until: String,
    pub max_ticks: i64,
    pub created_at: f64,
    pub next_due_at: f64,
    #[serde(default)]
    pub route: HashMap<String, String>,
    /// `/loop ... --forever --later` keeps heartbeat's quiet delivery.
    #[serde(default)]
    pub quiet: bool,
    /// `active` | `paused` | `done` | `cleared`.
    pub status: String,
    #[serde(default)]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub last_stop_reason: Option<String>,
    #[serde(default)]
    pub ticks_fired: i64,
    #[serde(default)]
    pub last_fired_at: f64,
    #[serde(default)]
    pub awaiting_response: bool,
    #[serde(default)]
    pub queued_turn: String,
    #[serde(default)]
    pub last_response_digest: Option<String>,
}

impl LoopState {
    pub fn cadence_label(&self) -> String {
        if self.mode == "self_paced" {
            if self.current_delay > 0.0 {
                format!("self-paced, currently {}", format_interval(self.current_delay))
            } else {
                "self-paced".to_string()
            }
        } else {
            format!("every {}", format_interval(self.interval_seconds))
        }
    }

    fn remaining_label(&self) -> String {
        if self.status != "active" {
            return String::new();
        }
        let remaining = self.next_due_at - now_secs();
        if remaining <= 0.0 {
            "due now".to_string()
        } else {
            format!("next in {}", format_interval(remaining))
        }
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Total seconds for `30s`/`5m`/`2h`/`1h30m`, else `None`.
///
/// A bare number is NOT an interval (it collides with prompt text like
/// `/loop 3 things`).
pub fn parse_interval_token(token: &str) -> Option<i64> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    // Compound units first: ^(?=\d)(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?$
    let bytes = token.as_bytes();
    if bytes.first().map(|b| b.is_ascii_digit()).unwrap_or(false) {
        if let Some(total) = parse_compound_hms(token) {
            return if total > 0 { Some(total) } else { None };
        }
    }
    // /heartbeat's single-unit spellings: 1.5h, 90sec, 10min, 2hours, 1d.
    // (A token with whitespace in it is never an interval.)
    if token.chars().any(char::is_whitespace) {
        return None;
    }
    heartbeat_interval_seconds(token)
}

/// `30s` / `5m` / `2h` / `1h30m` — at least one unit, compound allowed.
/// `None` when the token is not a pure h/m/s compound.
fn parse_compound_hms(token: &str) -> Option<i64> {
    let bytes = token.as_bytes();
    let mut idx = 0;
    let mut total: i64 = 0;
    for expected in [b'h', b'm', b's'] {
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > start {
            let value: i64 = token[start..idx].parse().ok()?;
            if idx >= bytes.len() || !bytes[idx].eq_ignore_ascii_case(&expected) {
                return None;
            }
            let mult: i64 = match expected {
                b'h' => 3600,
                b'm' => 60,
                _ => 1,
            };
            total += value * mult;
            idx += 1;
        }
    }
    if idx == bytes.len() && total > 0 {
        Some(total)
    } else {
        None
    }
}

/// Single-unit interval spellings shared with `/heartbeat`: `1.5h`, `90sec`,
/// `10min`, `2hours`, `1d`.
pub fn heartbeat_interval_seconds(token: &str) -> Option<i64> {
    let token = token.trim().to_ascii_lowercase();
    let (value_str, unit): (String, String) = {
        let split_at = token
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(token.len());
        (token[..split_at].to_string(), token[split_at..].to_string())
    };
    if value_str.is_empty() || unit.is_empty() {
        return None;
    }
    let value: f64 = value_str.parse().ok()?;
    if value <= 0.0 {
        return None;
    }
    let mult: f64 = match unit.as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86400.0,
        _ => return None,
    };
    let total = value * mult;
    if total > 0.0 {
        Some(total as i64)
    } else {
        None
    }
}

/// Render seconds as a compact human interval (`90` → `1m30s`).
pub fn format_interval(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as i64;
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

/// Parsed `/loop` arguments (hermes `parse_loop_args`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LoopArgs {
    /// `None` = self-paced.
    pub interval_seconds: Option<i64>,
    pub prompt: String,
    pub times: i64,
    pub until: String,
    pub forever: bool,
    pub later: bool,
    /// `Some("empty")` for no arguments, `Some(message)` for unusable input.
    pub error: Option<String>,
}

/// Parse `/loop [interval] <prompt> [--times N] [--until ...]`.
pub fn parse_loop_args(text: &str) -> LoopArgs {
    let mut out = LoopArgs::default();
    let mut raw = text.trim().to_string();
    if raw.is_empty() {
        out.error = Some("empty".to_string());
        return out;
    }

    // --forever and --later are standalone words anywhere.
    for flag in ["forever", "later"] {
        let pattern = format!("--{flag}");
        let stripped = strip_standalone_flag(&raw, &pattern);
        if stripped != raw {
            out.later = out.later || flag == "later";
            out.forever = out.forever || flag == "forever";
            raw = stripped;
        }
    }

    // Trailing flags first so an interval-looking token inside the --until
    // clause can't confuse the front parse.
    if let Some((times, remainder)) = extract_times(&raw) {
        match times {
            Ok(n) => {
                out.times = n;
                raw = remainder;
            }
            Err(bad) => {
                out.error = Some(format!("--times expects a positive integer, got {bad:?}"));
                return out;
            }
        }
    }
    if let Some((until, remainder)) = extract_until(&raw) {
        out.until = until;
        raw = remainder;
    }

    // Leading "every" sugar: /loop every 5m <prompt>
    let mut tokens = raw.splitn(2, ' ');
    let first = tokens.next().unwrap_or("").to_string();
    let second = tokens.next().unwrap_or("").trim().to_string();
    let (first, second) = if first.eq_ignore_ascii_case("every") && !second.is_empty() {
        let mut t = second.splitn(2, ' ');
        (
            t.next().unwrap_or("").to_string(),
            t.next().unwrap_or("").trim().to_string(),
        )
    } else {
        (first, second)
    };

    let interval = parse_interval_token(&first);
    if interval.is_some() {
        raw = second;
    }
    if raw.is_empty() {
        out.error = Some("missing prompt (usage: /loop [interval] <prompt>)".to_string());
        return out;
    }
    out.interval_seconds = interval;
    out.prompt = raw;
    out
}

fn strip_standalone_flag(text: &str, flag: &str) -> String {
    let mut out = String::new();
    let mut changed = false;
    for (i, word) in text.split_whitespace().enumerate() {
        if word == flag {
            changed = true;
            continue;
        }
        if i > 0 && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if !changed {
        text.to_string()
    } else {
        out.trim().to_string()
    }
}

fn extract_times(raw: &str) -> Option<(Result<i64, String>, String)> {
    let idx = raw.find("--times")?;
    let before = raw[..idx].trim_end().to_string();
    let after = raw[idx + "--times".len()..].trim_start();
    let mut it = after.splitn(2, ' ');
    let value = it.next().unwrap_or("").to_string();
    let rest = it.next().unwrap_or("").to_string();
    let parsed = value
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| value.clone());
    Some((
        parsed,
        format!("{before} {rest}").trim().to_string(),
    ))
}

fn extract_until(raw: &str) -> Option<(String, String)> {
    let idx = raw.find("--until")?;
    let before = raw[..idx].trim_end().to_string();
    let after = raw[idx + "--until".len()..].trim();
    Some((after.to_string(), before))
}

// ---------------------------------------------------------------------------
// Wakeup prompt + completion marker
// ---------------------------------------------------------------------------

const WAKEUP_PROMPT_TEMPLATE: &str =
    "[/loop wakeup #{tick}{cadence}]\nRecurring task: {prompt}\n\nThis is an automatic wakeup from the /loop the user set. Perform the task now against the CURRENT state (re-check files, processes, or services fresh — do not assume anything from earlier iterations still holds). Report concisely what you found or did this iteration.\nIf the task is now complete, no longer applicable, or the thing you were watching has finished, say so and end your reply with LOOP_COMPLETE on its own line — that stops the loop.";

const WAKEUP_PROMPT_WITH_UNTIL_TEMPLATE: &str =
    "[/loop wakeup #{tick}{cadence}]\nRecurring task: {prompt}\n\nStop condition: {until}\n\nThis is an automatic wakeup from the /loop the user set. Perform the task now against the CURRENT state (re-check files, processes, or services fresh — do not assume anything from earlier iterations still holds). Report concisely what you found or did this iteration, and show concrete evidence of the stop condition's status.\nIf the stop condition is met, or the task is no longer applicable, say so and end your reply with LOOP_COMPLETE on its own line — that stops the loop.";

fn render_wakeup(template: &str, tick: i64, cadence: &str, prompt: &str, until: &str) -> String {
    template
        .replace("{tick}", &tick.to_string())
        .replace("{cadence}", cadence)
        .replace("{prompt}", prompt)
        .replace("{until}", until)
}

/// True when the agent ended its reply with the `LOOP_COMPLETE` marker
/// (own line, tolerating surrounding whitespace / trailing punctuation).
pub fn response_signals_complete(response: &str) -> bool {
    if response.is_empty() {
        return false;
    }
    for line in response.lines() {
        let trimmed = line.trim();
        let stripped = trimmed.strip_suffix('.').unwrap_or(trimmed);
        let stripped = stripped.strip_suffix('!').unwrap_or(stripped);
        if stripped.trim() == LOOP_COMPLETE_MARKER {
            return true;
        }
    }
    false
}

/// Digest for self-paced change detection; whitespace-normalized with
/// clock/timestamp/duration tokens stripped so "checked at 14:02:33" doesn't
/// defeat the backoff.
fn digest_response(response: &str) -> String {
    use sha2::{Digest, Sha256};
    let text = response.trim().to_lowercase();
    // Strip clock times (h:mm[:ss]), dates (yyyy-mm-dd), and duration tokens
    // so "checked at 14:02:33" and "took 5m" don't defeat the backoff.
    let mut out = String::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if let Some(len) = match_clock(rest) {
            i += len;
            continue;
        }
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            if let Some(len) = match_date(rest) {
                i += len;
                continue;
            }
            if let Some(len) = match_duration(rest) {
                i += len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        if ch.is_whitespace() {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    let mut hasher = Sha256::new();
    hasher.update(out.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn match_clock(rest: &str) -> Option<usize> {
    // \d{1,2}:\d{2}(:\d{2})?
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 2 && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 2 || i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    i += 1;
    let mut d2 = 0;
    while i < bytes.len() && d2 < 2 && bytes[i].is_ascii_digit() {
        i += 1;
        d2 += 1;
    }
    if d2 != 2 {
        return None;
    }
    if i + 2 < bytes.len() && bytes[i] == b':' && bytes[i + 1].is_ascii_digit() && bytes[i + 2].is_ascii_digit() {
        i += 3;
    }
    Some(i)
}

fn match_date(rest: &str) -> Option<usize> {
    // \d{4}-\d{2}-\d{2}
    let bytes = rest.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for (i, b) in bytes.iter().take(10).enumerate() {
        let ok = match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        };
        if !ok {
            return None;
        }
    }
    Some(10)
}

fn match_duration(rest: &str) -> Option<usize> {
    // \b\d+(\.\d+)?\s*(s|sec|secs|seconds|m|min|mins|minutes|h|hr|hrs|hours)\b
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > i + 1 {
            i = j;
        }
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let rest_str = &rest[i..];
    for unit in [
        "seconds", "second", "secs", "sec", "minutes", "minute", "mins", "min", "hours", "hour", "hrs", "hr", "s", "m",
        "h",
    ] {
        if rest_str.len() >= unit.len()
            && rest_str[..unit.len()].eq_ignore_ascii_case(unit)
            && !rest_str[unit.len()..]
                .chars()
                .next()
                .map(|c| c.is_alphanumeric())
                .unwrap_or(false)
        {
            return Some(i + unit.len());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// LoopManager
// ---------------------------------------------------------------------------

/// Result of [`LoopManager::complete_tick`] / stop paths.
#[derive(Debug, Clone, PartialEq)]
pub struct TickOutcome {
    /// `active` | `done` | `paused` | `None` (no state).
    pub status: Option<String>,
    pub stopped: bool,
    pub reason: String,
    pub message: String,
}

/// Per-session `/loop` state + tick decisions (hermes `LoopManager`).
pub struct LoopManager {
    pub session_id: String,
    store: Option<Arc<SqliteSessionStore>>,
    state: Option<LoopState>,
    /// The raw row this manager last read (compare-and-set writes land only
    /// while the stored row is still this one).
    raw: Option<String>,
}

impl LoopManager {
    pub fn new(session_id: impl Into<String>, store: Option<Arc<SqliteSessionStore>>) -> Self {
        let session_id = session_id.into();
        let (state, raw) = load_raw(store.as_deref(), &session_id);
        Self {
            session_id,
            store,
            state,
            raw,
        }
    }

    /// Re-read state from the store (cross-process safety for the gateway).
    pub fn refresh(&mut self) {
        let (state, raw) = load_raw(self.store.as_deref(), &self.session_id);
        self.state = state;
        self.raw = raw;
    }

    pub fn state(&self) -> Option<&LoopState> {
        self.state.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.state
            .as_ref()
            .map(|s| s.status == "active")
            .unwrap_or(false)
    }

    pub fn has_loop(&self) -> bool {
        self.state
            .as_ref()
            .map(|s| matches!(s.status.as_str(), "active" | "paused"))
            .unwrap_or(false)
    }

    fn save(&mut self) -> &LoopState {
        if let Some(state) = &self.state {
            save_loop(self.store.as_deref(), &self.session_id, state);
            self.raw = serde_json::to_string(state).ok();
        }
        self.state.as_ref().expect("save called with state")
    }

    /// Compare-and-set write for the tick lifecycle: lands only while the
    /// stored row is still the one this manager read.
    fn save_claimed(&mut self) -> bool {
        let (Some(store), Some(state), Some(raw)) = (&self.store, &self.state, &self.raw) else {
            return false;
        };
        let Ok(new) = serde_json::to_string(state) else {
            return false;
        };
        let Ok(current) = store.get_meta(&meta_key(&self.session_id)) else {
            return false;
        };
        if current.as_deref() != Some(raw.as_str()) {
            self.refresh();
            return false;
        }
        if store.set_meta(&meta_key(&self.session_id), &new).is_err() {
            return false;
        }
        self.raw = Some(new);
        true
    }

    pub fn status_line(&self) -> String {
        let Some(s) = &self.state else {
            return "No loop set. Start one with /loop [interval] <prompt>.".to_string();
        };
        if s.status == "cleared" {
            return "No loop set. Start one with /loop [interval] <prompt>.".to_string();
        }
        let fired = ticks_label(s.ticks_fired);
        let mut caps: Vec<String> = if s.times > 0 {
            vec![format!("{}/{} runs", s.ticks_fired, s.times)]
        } else if s.max_ticks > 0 {
            vec![format!("{}/{} budget", s.ticks_fired, s.max_ticks)]
        } else if s.ticks_fired > 0 {
            vec!["no limit".to_string(), fired.clone()]
        } else {
            vec!["no limit".to_string()]
        };
        if !s.until.is_empty() {
            caps.push(format!("until: {}", s.until));
        }
        let meta = format!("{}, {}", s.cadence_label(), caps.join(", "));
        match s.status.as_str() {
            "active" => {
                let tail = if s.awaiting_response {
                    ", wakeup running".to_string()
                } else {
                    let remaining = s.remaining_label();
                    if remaining.is_empty() {
                        String::new()
                    } else {
                        format!(", {remaining}")
                    }
                };
                format!("↻ Loop (active, {meta}{tail}): {}", s.prompt)
            }
            "paused" => {
                let reason = s
                    .paused_reason
                    .as_deref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default();
                format!("⏸ Loop (paused, {meta}{reason}): {}", s.prompt)
            }
            "done" => {
                let reason = s
                    .last_stop_reason
                    .as_deref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default();
                format!("✓ Loop finished ({fired}{reason}): {}", s.prompt)
            }
            other => format!("Loop ({other}, {meta}): {}", s.prompt),
        }
    }

    /// Start a new loop (replaces any existing one for the session).
    /// `forever` drops the `max_ticks` cap; `later` holds the first run one
    /// interval (or the self-paced delay).
    pub fn set(
        &mut self,
        prompt: &str,
        interval_seconds: Option<i64>,
        times: i64,
        until: &str,
        route: Option<HashMap<String, String>>,
        forever: bool,
        later: bool,
    ) -> Result<LoopState, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("loop prompt is empty".to_string());
        }
        let now = now_secs();
        let self_paced = interval_seconds.is_none();
        let interval = if self_paced {
            0.0
        } else {
            interval_seconds
                .unwrap_or(0)
                .max(min_interval_seconds())
                as f64
        };
        let current_delay = if self_paced {
            self_paced_floor_seconds() as f64
        } else {
            interval
        };
        let mut state = LoopState {
            prompt: prompt.to_string(),
            mode: if self_paced { "self_paced" } else { "interval" }.to_string(),
            interval_seconds: interval,
            current_delay,
            times: times.max(0),
            until: until.trim().to_string(),
            max_ticks: if forever { 0 } else { max_ticks_default() },
            created_at: now,
            next_due_at: now,
            route: route.unwrap_or_default(),
            quiet: forever && later,
            status: "active".to_string(),
            paused_reason: None,
            last_stop_reason: None,
            ticks_fired: 0,
            last_fired_at: 0.0,
            awaiting_response: false,
            queued_turn: String::new(),
            last_response_digest: None,
        };
        if later {
            state.next_due_at = now + state.current_delay;
        }
        self.state = Some(state);
        Ok(self.save().clone())
    }

    pub fn pause(&mut self, reason: &str) -> Option<LoopState> {
        let s = self.state.as_mut()?;
        if !matches!(s.status.as_str(), "active" | "paused") {
            return None;
        }
        s.status = "paused".to_string();
        s.paused_reason = Some(reason.to_string());
        s.awaiting_response = false;
        s.queued_turn.clear();
        Some(self.save().clone())
    }

    pub fn resume(&mut self) -> Option<LoopState> {
        let s = self.state.as_mut()?;
        if s.status == "cleared" {
            return None;
        }
        s.status = "active".to_string();
        s.paused_reason = None;
        s.awaiting_response = false;
        s.queued_turn.clear();
        // Re-arm relative to now so a long pause doesn't fire instantly N times.
        let delay = if s.current_delay > 0.0 {
            s.current_delay
        } else if s.interval_seconds > 0.0 {
            s.interval_seconds
        } else {
            self_paced_floor_seconds() as f64
        };
        s.next_due_at = now_secs() + delay.min(5.0);
        Some(self.save().clone())
    }

    /// Mark a loop cleared in the store (preserved for audit).
    pub fn clear(&mut self) -> bool {
        let Some(s) = self.state.as_mut() else {
            return false;
        };
        if s.status == "cleared" {
            return false;
        }
        s.status = "cleared".to_string();
        self.save();
        self.state = None;
        true
    }

    /// Cheap check: active, not mid-wakeup, and the clock has passed.
    pub fn is_due(&self) -> bool {
        self.state
            .as_ref()
            .map(|s| {
                s.status == "active" && !s.awaiting_response && now_secs() >= s.next_due_at
            })
            .unwrap_or(false)
    }

    /// Claim a due tick; returns the message to inject, or `None`.
    pub fn fire_tick(&mut self) -> Option<String> {
        let due = self.is_due();
        if !due {
            return None;
        }
        let s = self.state.as_mut()?;
        s.ticks_fired += 1;
        s.last_fired_at = now_secs();
        s.awaiting_response = true;
        s.queued_turn = new_claim_token();
        // Provisional schedule from NOW: complete_tick reschedules from turn
        // end, but if the process dies mid-turn this keeps the persisted loop
        // from being "due" in a tight loop.
        let delay = if s.current_delay > 0.0 {
            s.current_delay
        } else if s.interval_seconds > 0.0 {
            s.interval_seconds
        } else {
            self_paced_floor_seconds() as f64
        };
        s.next_due_at = s.last_fired_at + delay;
        if !self.save_claimed() {
            return None;
        }
        let s = self.state.as_ref()?;
        let prompt = s.prompt.trim().to_string();
        if prompt.starts_with('/') {
            return Some(prompt);
        }
        let cadence = if s.mode == "interval" {
            format!(", {}", s.cadence_label())
        } else {
            ", self-paced".to_string()
        };
        let template = if s.until.is_empty() {
            WAKEUP_PROMPT_TEMPLATE
        } else {
            WAKEUP_PROMPT_WITH_UNTIL_TEMPLATE
        };
        Some(render_wakeup(
            template,
            s.ticks_fired,
            &cadence,
            &s.prompt,
            &s.until,
        ))
    }

    /// Roll back a fired tick whose injection failed (nothing ran).
    pub fn abandon_tick(&mut self) {
        let Some(s) = self.state.as_mut() else {
            return;
        };
        if !s.awaiting_response {
            return;
        }
        s.awaiting_response = false;
        s.queued_turn.clear();
        s.ticks_fired = (s.ticks_fired - 1).max(0);
        self.save_claimed();
    }

    fn stop(&mut self, status: &str, reason: &str, message: &str) -> TickOutcome {
        let Some(s) = self.state.as_mut() else {
            return self.claim_lost();
        };
        s.status = status.to_string();
        if status == "done" {
            s.last_stop_reason = Some(reason.to_string());
        } else {
            s.paused_reason = Some(reason.to_string());
        }
        if !self.save_claimed() {
            return self.claim_lost();
        }
        TickOutcome {
            status: Some(status.to_string()),
            stopped: true,
            reason: reason.to_string(),
            message: message.to_string(),
        }
    }

    fn claim_lost(&self) -> TickOutcome {
        TickOutcome {
            status: self.state.as_ref().map(|s| s.status.clone()),
            stopped: false,
            reason: "tick claim lost".to_string(),
            message: String::new(),
        }
    }

    /// Evaluate the finished wakeup turn and schedule what's next.
    pub async fn complete_tick(
        &mut self,
        config: &crate::config::UlncLawConfig,
        main_provider: Arc<dyn crate::provider::Provider>,
        last_response: &str,
    ) -> TickOutcome {
        let Some(s) = self.state.as_mut() else {
            return TickOutcome {
                status: None,
                stopped: false,
                reason: "no tick in flight".to_string(),
                message: String::new(),
            };
        };
        if !s.awaiting_response {
            return TickOutcome {
                status: Some(s.status.clone()),
                stopped: false,
                reason: "no tick in flight".to_string(),
                message: String::new(),
            };
        }
        let until = s.until.clone();
        let times = s.times;
        let max_ticks = s.max_ticks;
        s.awaiting_response = false;
        s.queued_turn.clear();
        let ticks = ticks_label(s.ticks_fired);

        // 1. Agent self-stop marker.
        if response_signals_complete(last_response) {
            return self.stop(
                "done",
                "agent signaled the task is complete",
                &format!("✓ Loop finished after {ticks} — task complete."),
            );
        }

        // 2. Evidence-based --until judge (reuses the /goal judge; fail-open).
        if !until.is_empty() && !last_response.trim().is_empty() {
            let (verdict, _prompt_tokens) = judge_goal(
                config,
                main_provider,
                &until,
                last_response,
                &[],
                &[],
                None,
            )
            .await;
            match verdict.verdict.as_str() {
                "done" => {
                    return self.stop(
                        "done",
                        &format!("stop condition met: {}", verdict.reason),
                        &format!("✓ Loop finished after {ticks} — {}", verdict.reason),
                    );
                }
                "blocked" => {
                    let why = format!("stop condition judged unachievable: {}", verdict.reason);
                    return self.stop(
                        "paused",
                        &why,
                        &format!(
                            "⏸ Loop paused — {why}. /loop resume to keep going, /loop stop to end it."
                        ),
                    );
                }
                _ => {}
            }
        }

        // 3. --times user cap.
        if times > 0 && self.state.as_ref().map(|s| s.ticks_fired).unwrap_or(0) >= times {
            return self.stop(
                "done",
                &format!("completed the requested {times} runs"),
                &format!("✓ Loop finished — ran {times}/{times} times."),
            );
        }

        // 4. Config backstop budget → pause (recoverable), not done.
        let fired = self.state.as_ref().map(|s| s.ticks_fired).unwrap_or(0);
        if max_ticks > 0 && fired >= max_ticks {
            return self.stop(
                "paused",
                &format!("tick budget exhausted ({fired}/{max_ticks})"),
                &format!(
                    "⏸ Loop paused — {fired}/{max_ticks} ticks used (loops.max_ticks). /loop resume to keep going, /loop stop to end it."
                ),
            );
        }

        // 5. Still looping — schedule the next tick from turn end.
        let now = now_secs();
        let s = self.state.as_mut().expect("checked above");
        if s.mode == "self_paced" {
            let digest = digest_response(last_response);
            let floor = self_paced_floor_seconds() as f64;
            if !digest.is_empty() && Some(&digest) == s.last_response_digest.as_ref() {
                s.current_delay =
                    (s.current_delay.max(floor) * 2.0).min(self_paced_ceiling_seconds() as f64);
            } else {
                s.current_delay = floor;
            }
            s.last_response_digest = Some(digest);
        } else {
            s.current_delay = s.interval_seconds;
        }
        s.next_due_at = now + s.current_delay;
        if !self.save_claimed() {
            return self.claim_lost();
        }
        TickOutcome {
            status: Some("active".to_string()),
            stopped: false,
            reason: "loop continues".to_string(),
            message: String::new(),
        }
    }
}

fn ticks_label(ticks: i64) -> String {
    if ticks == 1 {
        "1 tick".to_string()
    } else {
        format!("{ticks} ticks")
    }
}

fn new_claim_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Store helpers
// ---------------------------------------------------------------------------

fn load_raw(
    store: Option<&SqliteSessionStore>,
    session_id: &str,
) -> (Option<LoopState>, Option<String>) {
    let Some(store) = store else {
        return (None, None);
    };
    match store.get_meta(&meta_key(session_id)) {
        Ok(Some(raw)) => match serde_json::from_str::<LoopState>(&raw) {
            Ok(state) => (Some(state), Some(raw)),
            Err(_) => (None, Some(raw)),
        },
        _ => (None, None),
    }
}

fn save_loop(store: Option<&SqliteSessionStore>, session_id: &str, state: &LoopState) {
    if session_id.is_empty() {
        return;
    }
    let Some(store) = store else {
        return;
    };
    if let Ok(raw) = serde_json::to_string(state) {
        let _ = store.set_meta(&meta_key(session_id), &raw);
    }
}

/// `[(session_id, LoopState), ...]` for every ACTIVE loop (the gateway's
/// idle wakeup watcher scans for due loops on a coarse tick).
pub fn list_active_loops(store: &SqliteSessionStore) -> Vec<(String, LoopState)> {
    let Ok(rows) = store.list_meta_prefix(META_PREFIX) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, raw) in rows {
        if let Ok(state) = serde_json::from_str::<LoopState>(&raw) {
            if state.status == "active" {
                out.push((key[META_PREFIX.len()..].to_string(), state));
            }
        }
    }
    out
}

/// True when an ACTIVE, non-parked /goal should defer this session's /loop tick.
pub fn goal_blocks_loop_tick(store: Option<Arc<SqliteSessionStore>>, session_id: &str) -> bool {
    let Some(store) = store else {
        return false;
    };
    let mut mgr = crate::goals::GoalManager::new(session_id, Some(store), 0);
    mgr.is_active() && !mgr.is_waiting()
}

// ---------------------------------------------------------------------------
// Config knobs
// ---------------------------------------------------------------------------

fn loops_config_int(key: &str, default: i64, floor: i64) -> i64 {
    // `loops.<key>` from the raw config file (the `loops` section is not
    // modeled in UlncLawConfig; read the TOML directly like hermes does).
    let raw = crate::config::UlncLawConfig::load(None)
        .ok()
        .and_then(|_| {
            let path = crate::config::ulnclaw_home().join("config.toml");
            let text = std::fs::read_to_string(path).ok()?;
            let value: toml::Value = toml::from_str(&text).ok()?;
            value.get("loops")?.get(key)?.as_integer()
        });
    match raw {
        Some(v) => v.max(floor),
        None => default.max(floor),
    }
}

pub fn min_interval_seconds() -> i64 {
    loops_config_int("min_interval_seconds", DEFAULT_MIN_INTERVAL_SECONDS, 5)
}

pub fn max_ticks_default() -> i64 {
    loops_config_int("max_ticks", DEFAULT_MAX_TICKS, 0)
}

pub fn self_paced_floor_seconds() -> i64 {
    loops_config_int(
        "self_paced_floor_seconds",
        DEFAULT_SELF_PACED_FLOOR_SECONDS,
        10,
    )
}

pub fn self_paced_ceiling_seconds() -> i64 {
    let floor = self_paced_floor_seconds();
    loops_config_int(
        "self_paced_ceiling_seconds",
        DEFAULT_SELF_PACED_CEILING_SECONDS.max(floor),
        floor,
    )
}

// ---------------------------------------------------------------------------
// Command dispatch (surface-agnostic)
// ---------------------------------------------------------------------------

pub const LOOP_HELP: &str = "Usage: /loop [interval] <prompt> [--times N] [--forever] [--later] [--until <condition>]\n  /loop 5m check the deploy status      — first run now, then every 5m\n  /loop every 10m /recap                — loop a slash command\n  /loop keep fixing tests until green   — self-paced (backs off while output is unchanged)\n  /loop 2m poll CI --times 30           — stop after 30 runs (default cap: 100)\n  /loop 10m check CI --later --forever  — first run in 10m, no run limit\n  /loop 5m watch the queue --until queue is empty\n  /loop every 1.5h summarize the inbox  — 1.5h / 90min / 1d spellings work too\nControls: /loop status · /loop pause · /loop resume · /loop stop (or off)\n\nThe loop also stops itself when the agent replies with LOOP_COMPLETE.";

/// Result of [`dispatch_loop_command`]: `output` is printed/sent verbatim by
/// each surface; `created` tells the surface to start a tick driver.
#[derive(Debug, Clone, Default)]
pub struct LoopDispatch {
    pub output: String,
    pub created: bool,
    /// `Some(word)` when a control word acted on the heartbeat manager.
    pub heartbeat: Option<String>,
}

/// Surface-agnostic handler for `/loop <args>`.
pub fn dispatch_loop_command(mgr: &mut LoopManager, args: &str, route: Option<HashMap<String, String>>) -> LoopDispatch {
    let arg = args.trim();
    match arg.to_ascii_lowercase().as_str() {
        "" | "status" => {
            return LoopDispatch {
                output: mgr.status_line(),
                ..Default::default()
            }
        }
        "help" => {
            return LoopDispatch {
                output: LOOP_HELP.to_string(),
                ..Default::default()
            }
        }
        "pause" => {
            return LoopDispatch {
                output: match mgr.pause("user-paused") {
                    Some(state) => {
                        format!("⏸ Loop paused: {}\nUse /loop resume to continue.", state.prompt)
                    }
                    None => "No loop set.".to_string(),
                },
                ..Default::default()
            }
        }
        "resume" => {
            return LoopDispatch {
                output: match mgr.resume() {
                    Some(state) => {
                        format!("▶ Loop resumed ({}): {}", state.cadence_label(), state.prompt)
                    }
                    None => "No loop to resume.".to_string(),
                },
                ..Default::default()
            }
        }
        "stop" | "clear" | "cancel" | "off" => {
            let cleared = mgr.clear();
            return LoopDispatch {
                output: if cleared {
                    "⏹ Loop stopped.".to_string()
                } else {
                    "No loop to stop.".to_string()
                },
                ..Default::default()
            };
        }
        _ => {}
    }

    let parsed = parse_loop_args(arg);
    if let Some(err) = &parsed.error {
        let output = if err == "empty" {
            "Usage: /loop [interval] <prompt> — see /loop help.".to_string()
        } else {
            format!("/loop: {err}")
        };
        return LoopDispatch {
            output,
            ..Default::default()
        };
    }

    let replacing = mgr.has_loop();
    let state = match mgr.set(
        &parsed.prompt,
        parsed.interval_seconds,
        parsed.times,
        &parsed.until,
        route,
        parsed.forever,
        parsed.later,
    ) {
        Ok(state) => state,
        Err(e) => {
            return LoopDispatch {
                output: format!("/loop: {e}"),
                ..Default::default()
            }
        }
    };

    let mut lines = vec![format!(
        "↻ Loop set ({}): {}",
        state.cadence_label(),
        state.prompt
    )];
    if replacing {
        lines.push("(replaced the previous loop for this session)".to_string());
    }
    if let Some(interval) = parsed.interval_seconds {
        if (interval as f64) < state.interval_seconds {
            lines.push(format!(
                "(interval raised to the {} minimum — loops.min_interval_seconds)",
                format_interval(state.interval_seconds)
            ));
        }
    }
    if state.mode == "self_paced" {
        lines.push(format!(
            "Self-paced: first check in {}; backs off up to {} while nothing changes.",
            format_interval(state.current_delay),
            format_interval(self_paced_ceiling_seconds() as f64)
        ));
    }
    if state.times > 0 {
        let plural = if state.times == 1 { "" } else { "s" };
        lines.push(format!("Runs {} time{}, then stops.", state.times, plural));
    }
    if !state.until.is_empty() {
        lines.push(format!("Stops when: {}", state.until));
    }
    if state.times == 0 && state.max_ticks > 0 {
        lines.push(format!(
            "Backstop budget: {} ticks (loops.max_ticks; 0 = unlimited).",
            state.max_ticks
        ));
    } else if state.times == 0 {
        lines.push("No run limit: runs until /loop stop.".to_string());
    }
    let first = if state.next_due_at <= state.created_at {
        "fires now, then on the cadence above"
    } else {
        "first run in the interval above"
    };
    lines.push(format!("First tick {first}. Output is delivered here when the wakeup turn finishes."));
    LoopDispatch {
        output: lines.join("\n"),
        created: true,
        heartbeat: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_token_compound_units() {
        assert_eq!(parse_interval_token("30s"), Some(30));
        assert_eq!(parse_interval_token("5m"), Some(300));
        assert_eq!(parse_interval_token("2h"), Some(7200));
        assert_eq!(parse_interval_token("1h30m"), Some(5400));
        assert_eq!(parse_interval_token("1.5h"), Some(5400));
        assert_eq!(parse_interval_token("90min"), Some(5400));
        assert_eq!(parse_interval_token("1d"), Some(86400));
        assert_eq!(parse_interval_token("10sec"), Some(10));
        // A bare number is NOT an interval.
        assert_eq!(parse_interval_token("3"), None);
        assert_eq!(parse_interval_token(""), None);
    }

    #[test]
    fn parse_args_basic() {
        let args = parse_loop_args("5m check the deploy status");
        assert_eq!(args.interval_seconds, Some(300));
        assert_eq!(args.prompt, "check the deploy status");
        assert_eq!(args.times, 0);
        assert!(args.until.is_empty());
        assert!(!args.forever);
        assert!(!args.later);
        assert!(args.error.is_none());
    }

    #[test]
    fn parse_args_self_paced() {
        let args = parse_loop_args("keep fixing tests until green");
        assert_eq!(args.interval_seconds, None);
        assert_eq!(args.prompt, "keep fixing tests until green");
    }

    #[test]
    fn parse_args_every_sugar() {
        let args = parse_loop_args("every 10m /recap");
        assert_eq!(args.interval_seconds, Some(600));
        assert_eq!(args.prompt, "/recap");
    }

    #[test]
    fn parse_args_flags() {
        let args = parse_loop_args("10m check CI --later --forever");
        assert_eq!(args.interval_seconds, Some(600));
        assert_eq!(args.prompt, "check CI");
        assert!(args.later);
        assert!(args.forever);
    }

    #[test]
    fn parse_args_times_and_until() {
        let args = parse_loop_args("2m poll CI --times 30");
        assert_eq!(args.interval_seconds, Some(120));
        assert_eq!(args.prompt, "poll CI");
        assert_eq!(args.times, 30);

        let args = parse_loop_args("5m watch the queue --until queue is empty");
        assert_eq!(args.interval_seconds, Some(300));
        assert_eq!(args.prompt, "watch the queue");
        assert_eq!(args.until, "queue is empty");

        let args = parse_loop_args("1m check --until the 5m mark --times 3");
        assert_eq!(args.until, "the 5m mark");
        assert_eq!(args.times, 3);
        assert_eq!(args.prompt, "check");
    }

    #[test]
    fn parse_args_errors() {
        assert_eq!(parse_loop_args("").error.as_deref(), Some("empty"));
        assert!(parse_loop_args("5m")
            .error
            .as_deref()
            .unwrap()
            .contains("missing prompt"));
        assert!(parse_loop_args("1m x --times 0").error.is_some());
        assert!(parse_loop_args("1m x --times abc").error.is_some());
    }

    #[test]
    fn format_interval_labels() {
        assert_eq!(format_interval(90.0), "1m30s");
        assert_eq!(format_interval(3600.0), "1h");
        assert_eq!(format_interval(3720.0), "1h2m");
        assert_eq!(format_interval(45.0), "45s");
    }

    #[test]
    fn completion_marker_detected() {
        assert!(response_signals_complete(
            "all done\nLOOP_COMPLETE"
        ));
        assert!(response_signals_complete("done.\n\n LOOP_COMPLETE \n"));
        assert!(response_signals_complete("LOOP_COMPLETE."));
        assert!(!response_signals_complete(
            "the LOOP_COMPLETE marker was mentioned mid-sentence"
        ));
        assert!(!response_signals_complete(""));
    }

    #[test]
    fn digest_ignores_clock_and_durations() {
        let a = digest_response("checked at 14:02:33, all healthy");
        let b = digest_response("checked at 09:11:02, all healthy");
        assert_eq!(a, b, "clock tokens must not defeat the self-paced backoff");
        let c = digest_response("took 5m but all healthy");
        let d = digest_response("took 9m but all healthy");
        assert_eq!(c, d, "duration tokens must not defeat the backoff");
        assert_ne!(a, digest_response("something broke"));
    }

    #[test]
    fn loop_manager_lifecycle() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SqliteSessionStore::open(&dir.join("s.db")).unwrap());
        let mut mgr = LoopManager::new("s1", Some(store.clone()));
        assert!(mgr.status_line().contains("No loop set"));

        let state = mgr
            .set("check the deploy", Some(300), 0, "", None, false, false)
            .unwrap();
        assert_eq!(state.status, "active");
        assert!(mgr.is_due());

        let wakeup = mgr.fire_tick().expect("due tick fires");
        assert!(wakeup.contains("[/loop wakeup #1"));
        assert!(wakeup.contains("check the deploy"));
        assert!(mgr.state().unwrap().awaiting_response);

        // Pause mid-tick is a no-op claim; the wakeup turn is still owned.
        assert!(mgr.state().unwrap().queued_turn.starts_with(char::is_alphanumeric));

        mgr.pause("user-paused");
        assert_eq!(mgr.state().unwrap().status, "paused");

        let resumed = mgr.resume().unwrap();
        assert_eq!(resumed.status, "active");

        assert!(mgr.clear());
        assert!(!mgr.clear());
    }

    #[test]
    fn manager_persists_across_instances() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-loop2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SqliteSessionStore::open(&dir.join("s.db")).unwrap());
        let mut mgr = LoopManager::new("s2", Some(store.clone()));
        mgr.set("poll CI", Some(600), 0, "", None, false, false)
            .unwrap();
        drop(mgr);
        let reloaded = LoopManager::new("s2", Some(store.clone()));
        assert!(reloaded.has_loop());
        assert_eq!(reloaded.state().unwrap().prompt, "poll CI");
        assert_eq!(list_active_loops(&store).len(), 1);
    }

    #[test]
    fn dispatch_control_words() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-loop3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SqliteSessionStore::open(&dir.join("s.db")).unwrap());
        let mut mgr = LoopManager::new("s3", Some(store));
        assert!(dispatch_loop_command(&mut mgr, "", None).output.contains("No loop set"));
        assert!(dispatch_loop_command(&mut mgr, "status", None)
            .output
            .contains("No loop set"));
        assert!(dispatch_loop_command(&mut mgr, "help", None)
            .output
            .starts_with("Usage: /loop"));

        let created = dispatch_loop_command(&mut mgr, "5m check status", None);
        assert!(created.created);
        assert!(created.output.contains("↻ Loop set"));
        assert!(created.output.contains("fires now"));

        let paused = dispatch_loop_command(&mut mgr, "pause", None);
        assert!(paused.output.contains("⏸ Loop paused"));
        let resumed = dispatch_loop_command(&mut mgr, "resume", None);
        assert!(resumed.output.contains("▶ Loop resumed"));
        let stopped = dispatch_loop_command(&mut mgr, "stop", None);
        assert_eq!(stopped.output, "⏹ Loop stopped.");
    }

    #[test]
    fn dispatch_replace_notes_replacement() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-loop4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SqliteSessionStore::open(&dir.join("s.db")).unwrap());
        let mut mgr = LoopManager::new("s4", Some(store));
        dispatch_loop_command(&mut mgr, "1m first", None);
        let replaced = dispatch_loop_command(&mut mgr, "2m second", None);
        assert!(replaced.output.contains("replaced the previous loop"));
        assert!(replaced.output.contains("second"));
    }

    #[test]
    fn self_paced_set_and_backoff_labels() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-loop5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SqliteSessionStore::open(&dir.join("s.db")).unwrap());
        let mut mgr = LoopManager::new("s5", Some(store));
        let state = mgr
            .set("keep fixing tests", None, 0, "", None, false, false)
            .unwrap();
        assert_eq!(state.mode, "self_paced");
        assert!(state.cadence_label().starts_with("self-paced"));
        let status = mgr.status_line();
        assert!(status.contains("self-paced"));
    }

    #[test]
    fn forever_drops_tick_cap() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-loop6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SqliteSessionStore::open(&dir.join("s.db")).unwrap());
        let mut mgr = LoopManager::new("s6", Some(store));
        let state = mgr
            .set("watch forever", Some(300), 0, "", None, true, false)
            .unwrap();
        assert_eq!(state.max_ticks, 0);
    }
}
