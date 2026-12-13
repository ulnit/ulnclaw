//! Desktop session controls (tui_gateway/methods_session_control.py, v1.0.3).
use super::{publish, require_session_id, GatewayState};
use crate::{goals, loops};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn now() -> f64 {
    chrono::Utc::now().timestamp_micros() as f64 / 1e6
}

// Rust's goal manager predates gates. Read the wire-safe projection from
// metadata rather than exposing raw gate logs, routes, or queued prompts.
fn goal_view(g: &goals::GoalState, raw: &str) -> Value {
    let data = serde_json::from_str::<Value>(raw).unwrap_or_default();
    let gates: Vec<_> = data["gates"].as_array().into_iter().flatten().map(|gate| json!({
        "command":gate["command"], "timeout_seconds":gate["timeout_seconds"],
        "max_retries":gate["max_retries"], "attempts":gate["attempts"], "last_exit_code":gate["last_exit_code"]
    })).collect();
    let mut v = json!({"title":g.goal,"status":g.status,"turns_used":g.turns_used,"max_turns":g.max_turns,
    "contract":g.contract,"subgoals":g.subgoals,"gates":gates});
    if g.created_at > 0.0 {
        v["created_at"] = json!(g.created_at);
    }
    if g.last_turn_at > 0.0 {
        v["updated_at"] = json!(g.last_turn_at);
    }
    optional(&mut v, "paused_reason", g.paused_reason.as_deref());
    optional(&mut v, "last_reason", g.last_reason.as_deref());
    optional(
        &mut v,
        "last_verdict",
        match g.last_verdict.as_deref() {
            Some("needs_user") => Some("blocked"),
            other => other,
        },
    );
    let reason = g.waiting_reason.as_deref().unwrap_or_default();
    if g.waiting_until > now() {
        v["wait_barrier"] = json!({"type":"until","until_at":g.waiting_until,"reason":reason});
    } else if let Some(target) = &g.waiting_on_session {
        v["wait_barrier"] = json!({"type":"session","target":target,"reason":reason});
    } else if let Some(target) = g.waiting_on_pid {
        v["wait_barrier"] = json!({"type":"pid","target":target,"reason":reason});
    }
    v
}
fn optional(v: &mut Value, key: &str, value: Option<&str>) {
    if let Some(s) = value.filter(|s| !s.is_empty()) {
        v[key] = json!(s);
    }
}

fn loop_view(l: &loops::LoopState, goal: Option<&goals::GoalState>) -> Value {
    // GoalManager::is_waiting mutates expired barriers; polling must not write.
    let deferred = l.status == "active"
        && goal.is_some_and(|g| {
            g.is_active()
                && !(g.waiting_until > now()
                    || g.waiting_on_session
                        .as_deref()
                        .is_some_and(goals::session_waiting)
                    || g.waiting_on_pid.is_some_and(goals::pid_alive))
        });
    let mut v = json!({"prompt":l.prompt,"status":l.status,"mode":l.mode,"interval_seconds":l.interval_seconds,
    "current_delay":l.current_delay,"times":l.times,"until":l.until,"max_ticks":l.max_ticks,"ticks_fired":l.ticks_fired,
    "created_at":l.created_at,"last_fired_at":l.last_fired_at,"next_due_at":l.next_due_at,"awaiting_response":l.awaiting_response,"deferred_by_goal":deferred});
    optional(&mut v, "paused_reason", l.paused_reason.as_deref());
    optional(&mut v, "last_stop_reason", l.last_stop_reason.as_deref());
    v
}
fn heartbeat(state: &GatewayState, id: &str) -> Result<Value, String> {
    Ok(state
        .store
        .get_meta(&format!("heartbeat:{id}"))
        .map_err(|e| e.to_string())?
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_default())
}
fn snapshot(state: &GatewayState, id: &str) -> Result<Value, String> {
    let raw = state
        .store
        .get_meta(&goals::meta_key(id))
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let g = goals::GoalState::from_json(&raw);
    let loops = loops::LoopManager::new(id, Some(state.store.clone()));
    let l = loops.state();
    let h = heartbeat(state, id)?;
    let mut updated = h["created_at"]
        .as_f64()
        .unwrap_or_default()
        .max(h["last_fired_at"].as_f64().unwrap_or_default());
    if let Some(g) = &g {
        updated = updated.max(g.created_at).max(g.last_turn_at);
    }
    if let Some(l) = l {
        updated = updated.max(l.created_at).max(l.last_fired_at);
    }
    let goal = g
        .as_ref()
        .filter(|g| g.status != "cleared")
        .map(|g| goal_view(g, &raw));
    let task = l
        .filter(|l| l.status != "cleared")
        .map(|l| loop_view(l, g.as_ref()));
    let beat=matches!(h["status"].as_str(),Some("active"|"paused")).then(||json!({"prompt":h["prompt"].as_str().unwrap_or_default(),"status":h["status"],"interval_seconds":h["interval_seconds"].as_i64().unwrap_or_default(),"created_at":h["created_at"].as_f64().unwrap_or_default(),"last_fired_at":h["last_fired_at"].as_f64().unwrap_or_default(),"fire_count":h["fire_count"].as_u64().unwrap_or_default()}));
    let empty = goal.is_none() && task.is_none() && beat.is_none();
    let mut v = json!({"goal":goal,"loop":task,"heartbeat":beat});
    v.sort_all_objects();
    let revision = if empty {
        String::new()
    } else {
        format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
    };
    v["revision"] = json!(revision);
    v["updated_at"] = if updated == 0.0 {
        json!(0)
    } else {
        json!(updated)
    };
    Ok(v)
}

fn change_heartbeat(state: &GatewayState, id: &str, action: &str) -> Result<String, String> {
    let mut h = heartbeat(state, id)?;
    if !matches!(h["status"].as_str(), Some("active" | "paused")) {
        return Ok(if action == "heartbeat.resume" {
            "No heartbeat to resume."
        } else {
            "No heartbeat set."
        }
        .into());
    }
    let prompt = h["prompt"].as_str().unwrap_or_default();
    let (status, output) = match action {
        "heartbeat.pause" => ("paused", format!("⏸ Heartbeat paused: {prompt}")),
        "heartbeat.resume" => {
            let seconds = h["interval_seconds"].as_i64().unwrap_or_default();
            let (n, suffix) = [(86400, "d"), (3600, "h"), (60, "m")]
                .into_iter()
                .find(|(n, _)| seconds % n == 0)
                .unwrap_or((1, "s"));
            let output = format!(
                "▶ Heartbeat resumed (every {}{suffix}): {prompt}",
                seconds / n
            );
            h["last_fired_at"] = json!(now());
            ("active", output)
        }
        "heartbeat.clear" => ("cleared", "✓ Heartbeat cleared.".into()),
        _ => return Err("unknown heartbeat action".into()),
    };
    h["status"] = json!(status);
    state
        .store
        .set_meta(&format!("heartbeat:{id}"), &h.to_string())
        .map_err(|e| e.to_string())?;
    Ok(output)
}

fn apply(state: Arc<GatewayState>, id: &str, params: &Value) -> Result<String, String> {
    let action = params["action"].as_str().unwrap_or_default().trim();
    if action.is_empty() {
        return Err("action is required".into());
    }
    if action.starts_with("goal.gate") {
        return Err("gate actions are not allowed through session.control".into());
    }
    if params.get("args").is_some_and(|a| !a.is_object()) {
        return Err("args must be an object".into());
    }
    let args = &params["args"];
    let goal = || goals::GoalManager::new(id, Some(state.store.clone()), 0);
    match action {
        "goal.pause" | "goal.resume" | "goal.clear" | "goal.unwait" => {
            let result = super::command_dispatch(
                state,
                json!({"session_id":id,"name":"goal","arg":&action[5..]}),
            )?;
            Ok(result["output"].as_str().unwrap_or_default().into())
        }
        "loop.pause" | "loop.resume" | "loop.stop" => {
            let mut mgr = loops::LoopManager::new(id, Some(state.store.clone()));
            Ok(loops::dispatch_loop_command(&mut mgr, &action[5..], None).output)
        }
        "heartbeat.pause" | "heartbeat.resume" | "heartbeat.clear" => {
            change_heartbeat(&state, id, action)
        }
        "subgoal.add" => {
            let text = args["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("subgoal text is required")?;
            let mut mgr = goal();
            let text = mgr
                .add_subgoal(text)
                .map_err(|e| format!("/goal add: {e}"))?;
            Ok(format!(
                "✓ Added subgoal {}: {text}",
                mgr.state().map_or(0, |g| g.subgoals.len())
            ))
        }
        "subgoal.remove" => {
            let index = args["index"]
                .as_i64()
                .ok_or("subgoal index must be an integer")?;
            if index < 1 {
                return Err("subgoal index must be >= 1".into());
            }
            let text = goal()
                .remove_subgoal(index as usize)
                .map_err(|e| format!("/goal remove: {e}"))?;
            Ok(format!("✓ Removed subgoal {index}: {text}"))
        }
        "subgoal.clear" => {
            let count = goal()
                .clear_subgoals()
                .map_err(|e| format!("/goal remove all: {e}"))?;
            Ok(match count {
                0 => "No subgoals to clear.".into(),
                1 => "✓ Cleared 1 subgoal.".into(),
                _ => format!("✓ Cleared {count} subgoals."),
            })
        }
        _ => Err(format!("unknown action: {action}")),
    }
}

// Bare session.create intentionally leaves no SQLite row. Keep live IDs scoped
// to the gateway, not the connection (renderer reconnects are routine).
use std::sync::{Mutex, Weak};
#[derive(Default)]
struct Session {
    owner: Weak<GatewayState>,
    lock: Arc<Mutex<()>>,
}
static LIVE: Mutex<std::collections::BTreeMap<String, Session>> =
    Mutex::new(std::collections::BTreeMap::new());
pub(super) fn attach(state: &Arc<GatewayState>, id: &str) {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    live.retain(|_, s| s.owner.strong_count() > 0);
    live.entry(id.into()).or_default().owner = Arc::downgrade(state);
}
pub(super) fn close(id: &str) {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}
pub(super) fn handle(
    state: Arc<GatewayState>,
    params: Value,
    write: bool,
) -> Result<Value, String> {
    let id = require_session_id(&params)?;
    let lock = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .filter(|s| s.owner.ptr_eq(&Arc::downgrade(&state)))
        .map(|s| s.lock.clone());
    let lock = match lock {
        Some(l) => l,
        None => {
            if !state
                .store
                .get_session_row(&id)
                .map_err(|e| e.to_string())?
                .is_some_and(|r| r.ended_at.is_none())
            {
                return Err("unknown session".into());
            }
            attach(&state, &id);
            LIVE.lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .ok_or("unknown session")?
                .lock
                .clone()
        }
    };
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut result = json!({});
    if write {
        let output = apply(state.clone(), &id, &params)?;
        result["dispatch"] =
            json!({"type":"exec","output":output,"notice":null,"message":null,"display":null});
    }
    let control = snapshot(&state, &id)?;
    if write {
        publish(&id, "session.control.update", json!({"control":control}));
    }
    result["control"] = control;
    Ok(result)
}
