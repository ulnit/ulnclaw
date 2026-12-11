//! The user's own computer behind a session: sticky device routes and their targeted
//! requests (hermes v1.0 `gateway/user_device_bridge.py` + `tools/user_device` parity).
//!
//! A Desktop app that reaches this gateway from ANOTHER machine may declare the computer
//! it runs on (`client.capabilities {device}`, recorded on the WS connection). Each live
//! session then has a **sticky device**: the descriptor and transport of the most recent
//! device-declaring connection that attached to it or submitted in it
//! ([`note_connection`]). It changes only when that connection re-declares (a new mode)
//! or another device attaches. A disconnect does NOT drop it, so a notification or cron
//! turn builds the same tools and prompt, and a `device="user"` call fails with the
//! not-connected error until the app is back. `device: null` (the user turned the setting
//! Off) does not drop it either: the route is **withdrawn**, same fingerprint, so the
//! schema and prompt stay (no cache break) and a `device="user"` call is refused at once
//! with the turned-off error; the same device declaring again (on any connection)
//! un-withdraws it with no grants. A session that had no device when the setting went Off
//! never gets one.
//!
//! Routes are keyed by `(profile id, session id)`: one process serves many profiles.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;

/// Wire refusal codes (hermes `tools/user_device/routes.py` parity).
pub const DEVICE_REFUSED: i64 = 4403;
pub const DEVICE_NOT_THIS: i64 = 4404;
pub const DEVICE_COULD_NOT_RUN: i64 = 4500;

/// Tools whose schema gains `device` and whose `device="user"` call runs on the user's
/// computer (hermes `tools/user_device/descriptor.py` `DEVICE_TOOL_NAMES`).
pub const DEVICE_TOOL_NAMES: [&str; 5] = ["terminal", "read_file", "write_file", "patch", "search_files"];

/// A `device.*` request the app refused or could not run (`code` from the wire: 4403
/// refused, 4404 another device, 4500 could not run; 0 when nothing answered).
#[derive(Debug, Clone)]
pub struct DeviceRequestError {
    pub code: i64,
    pub message: String,
}

impl DeviceRequestError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl std::fmt::Display for DeviceRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// The grants a route holds past one tool call: the chat's `session` grant (reused
/// until it expires or the app refuses it) and grants kept for background processes.
#[derive(Default)]
pub struct GrantBook {
    lock: std::sync::Mutex<GrantState>,
}

#[derive(Default)]
struct GrantState {
    session: Option<(String, std::time::Instant)>,
    kept: Vec<String>,
}

impl GrantBook {
    fn with<T>(&self, f: impl FnOnce(&mut GrantState) -> T) -> T {
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// The chat's standing session grant, if unexpired.
    pub fn session_grant(&self) -> Option<String> {
        self.with(|s| {
            if let Some((grant, deadline)) = &s.session {
                if *deadline > std::time::Instant::now() {
                    return Some(grant.clone());
                }
            }
            s.session = None;
            None
        })
    }

    pub fn keep_session(&self, grant: &str, expires_in_s: Option<i64>) {
        let ttl = expires_in_s
            .filter(|v| *v > 0)
            .map(|v| v as f64)
            .unwrap_or(12.0 * 3600.0);
        self.with(|s| {
            s.session = Some((grant.to_string(), std::time::Instant::now() + std::time::Duration::from_secs_f64(ttl)));
        });
    }

    pub fn keep_for_background(&self, grant: &str) {
        self.with(|s| {
            if !s.kept.iter().any(|g| g == grant) {
                s.kept.push(grant.to_string());
            }
        });
    }

    /// A grant for work outside any tool call (a background process's output poll).
    pub fn standing(&self) -> Option<String> {
        let session = self.session_grant();
        self.with(|s| session.or_else(|| s.kept.last().cloned()))
    }

    /// Forget `grant` (the app refused it), or every grant (the user changed the setting).
    pub fn drop(&self, grant: Option<&str>) {
        self.with(|s| {
            if grant.is_none() || s.session.as_ref().map(|(g, _)| g.as_str()) == grant {
                s.session = None;
            }
            match grant {
                None => s.kept.clear(),
                Some(g) => s.kept.retain(|k| k != g),
            }
        })
    }
}

/// One session's user device: the handle the tools talk to.
pub struct SessionDeviceRoute {
    pub session_id: String,
    pub descriptor: Value,
    /// The declaring WS connection's server-request sender (the "transport").
    /// `None` once the connection dropped; the route stays sticky regardless.
    pub transport: Mutex<Option<Arc<dyn DeviceTransport>>>,
    pub grants: GrantBook,
    pub withdrawn: std::sync::atomic::AtomicBool,
}

impl SessionDeviceRoute {
    pub fn new(session_id: impl Into<String>, descriptor: Value, transport: Option<Arc<dyn DeviceTransport>>) -> Self {
        Self {
            session_id: session_id.into(),
            descriptor,
            transport: Mutex::new(transport),
            grants: GrantBook::default(),
            withdrawn: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The same device declared again (a mode change, a reconnect, or On after Off).
    pub fn redeclare(&self, descriptor: Value, transport: Option<Arc<dyn DeviceTransport>>) {
        let _ = descriptor; // mode is outside the fingerprint; refresh only the transport
        if self.withdrawn.load(std::sync::atomic::Ordering::SeqCst) {
            self.withdrawn.store(false, std::sync::atomic::Ordering::SeqCst);
            self.grants.drop(None);
        }
        *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = transport;
        // descriptor is not behind the registry lock here; mutate via interior mutability
        // is unnecessary — the registry replaces the route object on device_id change,
        // and a same-device redeclare only refreshes mode (outside the fingerprint).
    }

    pub fn withdraw(&self) {
        self.withdrawn.store(true, std::sync::atomic::Ordering::SeqCst);
        self.grants.drop(None);
    }

    pub fn is_withdrawn(&self) -> bool {
        self.withdrawn.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn connected(&self) -> bool {
        let transport = self.transport.lock().unwrap_or_else(|e| e.into_inner()).clone();
        !self.is_withdrawn()
            && transport
                .map(|t| {
                    t.is_live()
                        && t.declared_device_id().as_deref() == self.descriptor.get("device_id").and_then(Value::as_str)
                })
                .unwrap_or(false)
    }

    /// One `device.*` request round trip to the declaring transport ALONE.
    pub async fn request(&self, method: &str, params: Value, timeout: std::time::Duration) -> Result<Value, DeviceRequestError> {
        if self.is_withdrawn() {
            return Err(DeviceRequestError::new(0, "the user turned off Execution on this computer"));
        }
        let transport = self.transport.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(transport) = transport.filter(|_| self.connected()) else {
            return Err(DeviceRequestError::new(0, "the ulnclaw Desktop app is not connected"));
        };
        match transport.request(method, params, timeout).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err((code, message))) => Err(DeviceRequestError::new(code, message)),
            Err(_) => Err(DeviceRequestError::new(0, "the ulnclaw Desktop app did not answer")),
        }
    }
}

/// The declaring connection's request channel — the engine-side equivalent of hermes's
/// `ask_transport` (a `device.*` server request sent to one WS connection, its answer
/// routed back by request id).
pub trait DeviceTransport: Send + Sync {
    /// Whether this connection is still open.
    fn is_live(&self) -> bool;
    /// The `device_id` this connection last declared (empty when none).
    fn declared_device_id(&self) -> Option<String> {
        self.declared_device().and_then(|d| d.get("device_id").and_then(Value::as_str).map(|s| s.to_string()))
    }
    /// The full descriptor this connection last declared.
    fn declared_device(&self) -> Option<Value>;
    /// Send one server request and await its answer.
    fn request(&self, method: &str, params: Value, timeout: std::time::Duration)
        -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Result<Value, (i64, String)>, ()>> + Send + '_>>;
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

pub type RouteKey = (String, String); // (profile id, session id)

struct Registry {
    routes: HashMap<RouteKey, Arc<SessionDeviceRoute>>,
}

fn registry() -> &'static Mutex<Registry> {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(Registry { routes: HashMap::new() }))
}

fn is_off(device: &Value) -> bool {
    device.get("mode").and_then(Value::as_str) == Some("off")
}

/// `client.capabilities {device}`: record it on the transport and move every session whose
/// sticky device is this connection to the new declaration (`None`: the setting went Off,
/// the route is withdrawn).
pub fn declare(transport: Arc<dyn DeviceTransport>, device: Option<Value>) {
    let device_id = device.as_ref().and_then(|d| d.get("device_id")).and_then(Value::as_str).map(|s| s.to_string());
    let off = device.as_ref().map(is_off).unwrap_or(true);
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let mut replace: Vec<(RouteKey, Value)> = Vec::new();
    for (key, route) in reg.routes.iter() {
        let mine = route
            .transport
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|t| Arc::ptr_eq(t, &transport))
            .unwrap_or(false);
        let same = device_id.as_deref().map(|id| route.descriptor.get("device_id").and_then(Value::as_str) == Some(id)).unwrap_or(false);
        if off && (mine || same) {
            route.withdraw();
        } else if off || !(mine || (same && route.is_withdrawn())) {
            continue;
        } else if same {
            route.redeclare(device.clone().unwrap(), Some(transport.clone()));
            route.grants.drop(None);
        } else {
            replace.push((key.clone(), device.clone().unwrap()));
        }
    }
    for (key, device) in replace {
        let old = reg.routes.get(&key).cloned();
        if let Some(old) = old {
            reg.routes.insert(key, Arc::new(SessionDeviceRoute::new(old.session_id.clone(), device, Some(transport.clone()))));
        }
    }
}

/// A connection attached to or submitted in `session_id`: a device-declaring one becomes
/// the session's sticky device; any other changes nothing.
pub fn note_connection(profile: &str, session_id: &str, transport: Arc<dyn DeviceTransport>) {
    let Some(device) = transport.declared_device() else { return };
    let key: RouteKey = (profile.to_string(), session_id.to_string());
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(route) = reg.routes.get(&key).cloned() {
        if route.descriptor.get("device_id").and_then(Value::as_str) == device.get("device_id").and_then(Value::as_str) {
            if is_off(&device) {
                // reconnected with the setting Off: the chat keeps the device, withdrawn
                *route.transport.lock().unwrap_or_else(|e| e.into_inner()) = Some(transport);
                route.withdraw();
            } else {
                route.redeclare(device, Some(transport));
            }
            return;
        }
    }
    if is_off(&device) {
        return; // a chat that never had this device does not get it while the setting is Off
    }
    reg.routes.insert(key, Arc::new(SessionDeviceRoute::new(session_id.to_string(), device, Some(transport))));
}

/// The session's sticky device route (hermes `session_route`'s registry leg; the
/// adopt-a-declaring-viewer leg needs the session's live transport list, which the WS
/// layer owns — it calls [`note_connection`] on attach, so the registry is already
/// authoritative here).
pub fn session_route(profile: &str, session_id: &str) -> Option<Arc<SessionDeviceRoute>> {
    registry().lock().unwrap_or_else(|e| e.into_inner()).routes.get(&(profile.to_string(), session_id.to_string())).cloned()
}

/// Closed or evicted sessions let go of their device routes.
pub fn release_session_devices(profile: &str, session_ids: &[String]) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    for sid in session_ids {
        if let Some(route) = reg.routes.remove(&(profile.to_string(), sid.clone())) {
            route.withdraw();
            forget_env_routes_of(&route);
        }
    }
}

// ---------------------------------------------------------------------------
// Turn binding (hermes `tools/user_device/binding.py` parity)
// ---------------------------------------------------------------------------

struct EnvRegistry {
    turn_routes: HashMap<String, Arc<SessionDeviceRoute>>, // task key -> route
    env_routes: HashMap<String, Arc<SessionDeviceRoute>>,  // env key -> route
}

fn env_registry() -> &'static Mutex<EnvRegistry> {
    static ENV: OnceLock<Mutex<EnvRegistry>> = OnceLock::new();
    ENV.get_or_init(|| Mutex::new(EnvRegistry { turn_routes: HashMap::new(), env_routes: HashMap::new() }))
}

fn forget_env_routes_of(route: &Arc<SessionDeviceRoute>) {
    let mut env = env_registry().lock().unwrap_or_else(|e| e.into_inner());
    env.env_routes.retain(|_, bound| !Arc::ptr_eq(bound, route));
}

/// Route `task_id`'s `device="user"` calls to `route`; returns the token to unbind with.
pub fn bind_turn_route(task_id: &str, route: Arc<SessionDeviceRoute>) -> (String, Arc<SessionDeviceRoute>) {
    let key = task_id.to_string();
    env_registry().lock().unwrap_or_else(|e| e.into_inner()).turn_routes.insert(key.clone(), route.clone());
    (key, route)
}

/// Drop a turn's binding unless a newer turn of the same task already replaced it.
pub fn unbind_turn_route(token: Option<(String, Arc<SessionDeviceRoute>)>) {
    let Some((key, route)) = token else { return };
    let mut env = env_registry().lock().unwrap_or_else(|e| e.into_inner());
    if env.turn_routes.get(&key).map(|r| Arc::ptr_eq(r, &route)).unwrap_or(false) {
        env.turn_routes.remove(&key);
    }
}

/// The route bound to `task_id`.
pub fn route_for_task(task_id: &str) -> Option<Arc<SessionDeviceRoute>> {
    env_registry().lock().unwrap_or_else(|e| e.into_inner()).turn_routes.get(task_id).cloned()
}

/// The task id a `device="user"` call runs under: one device environment per (device,
/// chat), its own shell state and cwd, never the agent machine's environment.
pub fn device_env_key(route: &SessionDeviceRoute, task_id: &str) -> String {
    format!("user-device:{}:{}", route.descriptor.get("device_id").and_then(Value::as_str).unwrap_or_default(), task_id)
}

/// The route of a device task key, else `None`.
pub fn env_route_for_task(task_id: &str) -> Option<Arc<SessionDeviceRoute>> {
    env_registry().lock().unwrap_or_else(|e| e.into_inner()).env_routes.get(task_id).cloned()
}

pub fn register_env_route(env_task_id: &str, route: Arc<SessionDeviceRoute>) {
    env_registry().lock().unwrap_or_else(|e| e.into_inner()).env_routes.insert(env_task_id.to_string(), route);
}

// ---------------------------------------------------------------------------
// Descriptor helpers (hermes `tools/user_device/descriptor.py` parity)
// ---------------------------------------------------------------------------

/// Stable digest of the fields the agent is built from; `""` without a device.
pub fn device_fingerprint(descriptor: Option<&Value>) -> String {
    let Some(descriptor) = descriptor else { return String::new() };
    let fields = [
        "device_id", "os", "os_version", "arch", "hostname", "username", "home", "shell",
        "shell_available", "cwd", "computer_use",
    ];
    let blob: Vec<Value> = fields.iter().map(|f| descriptor.get(*f).cloned().unwrap_or(Value::Null)).collect();
    let text = serde_json::to_string(&blob).unwrap_or_default();
    let digest = sha256_hex(text.as_bytes());
    digest.chars().take(16).collect()
}

/// The tools a `device` parameter is offered on for `descriptor` (none without a device);
/// `computer_use` only when the app found cua-driver on that computer.
pub fn device_tool_names(descriptor: Option<&Value>) -> Vec<&'static str> {
    match descriptor {
        None => Vec::new(),
        Some(d) => {
            if d.get("computer_use").and_then(Value::as_bool).unwrap_or(false) {
                let mut names = DEVICE_TOOL_NAMES.to_vec();
                names.push("computer_use");
                names
            } else {
                DEVICE_TOOL_NAMES.to_vec()
            }
        }
    }
}

/// `device` enum property injected on copies of the cached tool definitions.
pub fn device_property(descriptor: Option<&Value>) -> Value {
    let agent_side = "the machine you run on";
    let user_side = descriptor
        .and_then(|d| d.get("os_version").or_else(|| d.get("os")))
        .and_then(Value::as_str)
        .unwrap_or_default();
    json!({
        "type": "string",
        "enum": ["agent", "user"],
        "description": format!(
            "Which computer to act on. \"agent\" (default): {agent_side}. \"user\": the user's own computer ({user_side}, via the ulnclaw Desktop app; see \"User's computer\" in the system prompt)."
        ),
    })
}

fn sha256_hex(data: &[u8]) -> String {
    // Minimal SHA-256 (FIPS 180-4) — avoids a new dependency for one digest.
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut data = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    for chunk in data.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// System prompt + tool schema surface (hermes `agent/user_device_prompt.py` +
// `tools/user_device/schema.py` parity)
// ---------------------------------------------------------------------------

pub const USER_DEVICE_HEADER: &str = "## User's computer";

/// The "User's computer" system-prompt block for an agent built with the user's
/// device. Rendered from the descriptor's fingerprinted fields only (never
/// `mode`), so the bytes are stable per device.
pub fn user_device_block(device: &Value) -> String {
    let tools = device_tool_names(Some(device)).join(", ");
    let windows = device.get("os").and_then(Value::as_str) == Some("windows");
    let shell = device.get("shell").and_then(Value::as_str).unwrap_or_default();
    let shell_available = device.get("shell_available").and_then(Value::as_bool).unwrap_or(false);
    let shell_line = if !shell_available {
        if windows {
            "- Shell for device=\"user\": none. Commands and file tools cannot run on this computer until Git for Windows (which provides Git Bash) is installed; tell the user if they ask for it.".to_string()
        } else {
            "- Shell for device=\"user\": none was found, so commands cannot run there.".to_string()
        }
    } else {
        let path_note = if windows {
            " (POSIX shell; on Windows paths look like /c/Users/<user>, and PowerShell runs via `powershell.exe -NoProfile -Command ...`)"
        } else {
            " (POSIX shell)"
        };
        format!("- Shell for device=\"user\": {shell}{path_note}")
    };
    let agent_host = "this machine";
    [
        USER_DEVICE_HEADER.to_string(),
        format!(
            "The user is chatting from the ulnclaw Desktop app on their own computer, which is connected and lets you act on it. You run on {agent_host}. Tools with a `device` parameter ({tools}) act on your machine by default; pass device=\"user\" to act on the user's computer:"
        ),
        format!(
            "- OS: {} ({}); hostname {}; user {}; home {}",
            device.get("os_version").and_then(Value::as_str).unwrap_or_default(),
            device.get("arch").and_then(Value::as_str).unwrap_or_default(),
            device.get("hostname").and_then(Value::as_str).unwrap_or_default(),
            device.get("username").and_then(Value::as_str).unwrap_or_default(),
            device.get("home").and_then(Value::as_str).unwrap_or_default(),
        ),
        shell_line,
        format!("- Starting directory: {}", device.get("cwd").and_then(Value::as_str).unwrap_or_default()),
        "Use device=\"user\" when the user asks about or wants something done on their own computer, files or apps, or when the task needs their local machine. Files, processes and installed programs on the two machines are separate. Actions on the user's computer may wait for the user to approve them.".to_string(),
    ]
    .join("\n")
}

/// A stored prompt is reusable only when it describes the device this agent was
/// built for (or none, for an agent without one).
pub fn stored_prompt_matches_device(device: Option<&Value>, prompt: &str) -> bool {
    match device {
        Some(device) => prompt.contains(&user_device_block(device)),
        None => !prompt.contains(USER_DEVICE_HEADER),
    }
}

/// The `device` property applied to (copies of) the tool definitions that offer
/// it — idempotent: a tool without the names keeps its bytes, one with a device
/// gets exactly the property, and an agent without a device gets it removed.
pub fn apply_device_property(tool: &mut Value, descriptor: Option<&Value>) {
    let name = tool.get("function").and_then(|f| f.get("name")).and_then(Value::as_str).unwrap_or_default();
    if !DEVICE_TOOL_NAMES.contains(&name) && name != "computer_use" {
        return;
    }
    let Some(function) = tool.get_mut("function") else { return };
    let Some(parameters) = function.get_mut("parameters") else { return };
    let Some(properties) = parameters.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    match descriptor {
        Some(_) => {
            properties.insert("device".to_string(), device_property(descriptor));
        }
        None => {
            properties.remove("device");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeTransport {
        live: std::sync::atomic::AtomicBool,
        device: Mutex<Option<Value>>,
        answer: Mutex<Value>,
    }

    impl FakeTransport {
        fn new(device: Value, answer: Value) -> Arc<Self> {
            Arc::new(Self {
                live: std::sync::atomic::AtomicBool::new(true),
                device: Mutex::new(Some(device)),
                answer: Mutex::new(answer),
            })
        }
    }

    impl DeviceTransport for FakeTransport {
        fn is_live(&self) -> bool {
            self.live.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn declared_device(&self) -> Option<Value> {
            self.device.lock().unwrap().clone()
        }
        fn request(
            &self,
            _method: &str,
            _params: Value,
            _timeout: std::time::Duration,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Result<Value, (i64, String)>, ()>> + Send + '_>> {
            let answer = self.answer.lock().unwrap().clone();
            Box::pin(async move { Ok(Ok(answer)) })
        }
    }

    fn descriptor(device_id: &str, mode: &str) -> Value {
        json!({ "device_id": device_id, "os": "windows", "mode": mode })
    }

    #[test]
    fn grant_book_session_grant_expires() {
        let book = GrantBook::default();
        assert!(book.session_grant().is_none());
        book.keep_session("g1", Some(3600));
        assert_eq!(book.session_grant().as_deref(), Some("g1"));
        book.keep_session("g1", Some(1)); // replaced by a 1s grant — still valid now
        assert!(book.session_grant().is_some());
        book.drop(Some("g1"));
        assert!(book.session_grant().is_none());
    }

    #[test]
    fn grant_book_background_grants_survive_session_drop() {
        let book = GrantBook::default();
        book.keep_session("s", Some(60));
        book.keep_for_background("bg");
        assert_eq!(book.standing().as_deref(), Some("s"));
        book.drop(Some("s"));
        assert_eq!(book.standing().as_deref(), Some("bg"));
        book.drop(None);
        assert!(book.standing().is_none());
    }

    #[test]
    fn route_withdraw_refuses_at_once() {
        let transport = FakeTransport::new(descriptor("d1", "always"), json!({"ok": true}));
        let route = SessionDeviceRoute::new("s1", descriptor("d1", "always"), Some(transport));
        assert!(!route.is_withdrawn());
        route.withdraw();
        assert!(route.is_withdrawn());
        let err = tokio::runtime::Runtime::new().unwrap().block_on(route.request("device.exec", json!({}), std::time::Duration::from_secs(1)));
        assert!(matches!(err, Err(DeviceRequestError { code: 0, .. })));
    }

    #[test]
    fn fingerprint_stable_and_device_sensitive() {
        let a = device_fingerprint(Some(&descriptor("d1", "always")));
        let b = device_fingerprint(Some(&descriptor("d1", "always")));
        assert_eq!(a, b);
        let c = device_fingerprint(Some(&descriptor("d2", "always")));
        assert_ne!(a, c);
        assert_eq!(device_fingerprint(None), "");
    }

    #[test]
    fn tool_names_gain_computer_use_only_when_declared() {
        assert!(device_tool_names(None).is_empty());
        let plain = device_tool_names(Some(&descriptor("d1", "always")));
        assert_eq!(plain, DEVICE_TOOL_NAMES.to_vec());
        let mut with_cua = descriptor("d1", "always");
        with_cua["computer_use"] = json!(true);
        assert!(device_tool_names(Some(&with_cua)).contains(&"computer_use"));
    }

    #[test]
    fn note_connection_makes_sticky_device() {
        let transport: Arc<dyn DeviceTransport> = FakeTransport::new(descriptor("dev-A", "always"), json!({}));
        note_connection("default", "sess-1", transport);
        let route = session_route("default", "sess-1").expect("sticky route");
        assert_eq!(route.descriptor["device_id"], "dev-A");
        release_session_devices("default", &["sess-1".to_string()]);
        assert!(session_route("default", "sess-1").is_none());
    }

    #[test]
    fn off_declaration_never_grants_a_new_route() {
        let transport: Arc<dyn DeviceTransport> = FakeTransport::new(descriptor("dev-B", "off"), json!({}));
        note_connection("default", "sess-2", transport);
        assert!(session_route("default", "sess-2").is_none());
    }

    #[test]
    fn turn_binding_routes_task_calls() {
        let transport: Arc<dyn DeviceTransport> = FakeTransport::new(descriptor("dev-C", "always"), json!({}));
        note_connection("default", "sess-3", transport);
        let route = session_route("default", "sess-3").unwrap();
        let token = bind_turn_route("task-9", route.clone());
        assert!(Arc::ptr_eq(&route_for_task("task-9").unwrap(), &route));
        let env_key = device_env_key(&route, "task-9");
        assert!(env_key.starts_with("user-device:dev-C:"));
        unbind_turn_route(Some(token));
        assert!(route_for_task("task-9").is_none());
    }

    #[test]
    fn device_property_offers_both_computers() {
        let prop = device_property(Some(&descriptor("d1", "always")));
        assert_eq!(prop["enum"], json!(["agent", "user"]));
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn prompt_block_names_device_and_shell() {
        let mut device = descriptor("d1", "always");
        device["shell"] = json!("bash");
        device["shell_available"] = json!(true);
        device["os_version"] = json!("Windows 11 Pro");
        device["arch"] = json!("x86_64");
        let block = user_device_block(&device);
        assert!(block.starts_with(USER_DEVICE_HEADER));
        assert!(block.contains("device=\"user\""));
        assert!(block.contains("bash"));
        // mode is outside the block: a mode change keeps the same prompt bytes
        device["mode"] = json!("ask");
        assert_eq!(block, user_device_block(&device));
    }

    #[test]
    fn stored_prompt_match_requires_the_block() {
        let mut device = descriptor("d1", "always");
        device["shell"] = json!("bash");
        device["shell_available"] = json!(true);
        let block = user_device_block(&device);
        assert!(stored_prompt_matches_device(Some(&device), &format!("x\n{block}")));
        assert!(!stored_prompt_matches_device(Some(&device), "x"));
        assert!(stored_prompt_matches_device(None, "x"));
        assert!(!stored_prompt_matches_device(None, &format!("x\n{block}")));
    }

    #[test]
    fn device_property_applies_only_to_device_tools() {
        let mut tool = json!({"function": {"name": "terminal", "parameters": {"properties": {}}}});
        apply_device_property(&mut tool, Some(&descriptor("d1", "always")));
        assert_eq!(tool["function"]["parameters"]["properties"]["device"]["enum"], json!(["agent", "user"]));
        // removed again without a device (idempotent both ways)
        apply_device_property(&mut tool, None);
        assert!(tool["function"]["parameters"]["properties"].get("device").is_none());
        let mut other = json!({"function": {"name": "web_search", "parameters": {"properties": {}}}});
        apply_device_property(&mut other, Some(&descriptor("d1", "always")));
        assert!(other["function"]["parameters"]["properties"].get("device").is_none());
    }
}
