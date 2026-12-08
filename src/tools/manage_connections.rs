//! `manage_connections` tool — the ulnclaw port of hermes
//! `tools/connectors/tool.py` + `targets.py` + `mcp.py`.
//!
//! Two kinds of target:
//! - **Hosted connector accounts** (Gmail, Notion, ... served through the
//!   Nous tool gateway). ulnclaw has no hosted-connector backend, so
//!   hosted actions return the no-card result shape with an explicit
//!   explanation (never a fabricated connect_url).
//! - **MCP servers** already configured in `mcp_servers`: `status` lists
//!   them with enabled/authorized state, `enable` re-enables a disabled
//!   server (same write path as the dashboard's toggle route), `authorize`
//!   runs its OAuth flow.
//!
//! Disconnecting accounts remains a user-only decision (portal/desktop) —
//! this tool can NOT disconnect, delete, or revoke an account.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::tools::context::ToolContext;
use crate::tools::{tool, ToolRegistry};

const ALIAS_PATTERN: &str = "^[a-z0-9][a-z0-9-]{0,31}$";
const ALIAS_FORMAT: &str = "1-32 lowercase letters, digits or '-', starting with a letter or digit";

/// A hosted connector target (name + optional account alias).
#[derive(Debug, Clone)]
struct HostedTarget {
    name: String,
    #[allow(dead_code)]
    alias: Option<String>,
    #[allow(dead_code)]
    to: Option<String>,
}

/// Parse the `connectors` argument (hermes `normalize_targets`).
fn normalize_targets(raw: Option<&Value>) -> Result<(Vec<HostedTarget>, Vec<String>), String> {
    let mut managed = Vec::new();
    let mut mcp = Vec::new();
    let Some(raw) = raw else {
        return Ok((managed, mcp));
    };
    let items: Vec<Value> = match raw {
        Value::String(_) | Value::Object(_) => vec![raw.clone()],
        Value::Array(items) => items.clone(),
        _ => return Err("'connectors' must be a list of names or {name, mcp} objects.".into()),
    };
    for item in items {
        match &item {
            Value::Object(map) => {
                const TARGET_FIELDS: [&str; 4] = ["name", "mcp", "alias", "to"];
                let unknown: Vec<String> = map
                    .keys()
                    .filter(|k| !TARGET_FIELDS.contains(&k.as_str()))
                    .cloned()
                    .collect();
                if !unknown.is_empty() {
                    return Err(format!(
                        "unknown target field(s) {}: a target is {{\"name\": \"<slug>\"}} or {{\"name\": \"<server>\", \"mcp\": true}}. Transport, URLs and credentials come from the server's mcp_servers entry, never from the call.",
                        unknown.join(", ")
                    ));
                }
                let name = map
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_lowercase();
                let is_mcp = map.get("mcp").and_then(Value::as_bool).unwrap_or(false);
                if is_mcp && (map.contains_key("alias") || map.contains_key("to")) {
                    return Err("'alias' and 'to' name hosted connector accounts; an MCP target takes neither.".into());
                }
                if name.is_empty() {
                    return Err("every target needs a non-empty 'name'.".into());
                }
                if is_mcp {
                    if !mcp.contains(&name) {
                        mcp.push(name);
                    }
                    continue;
                }
                let alias = map.get("alias").and_then(Value::as_str).map(|s| s.trim().to_string());
                if let Some(alias) = alias.as_deref() {
                    if !valid_alias(alias) {
                        return Err(format!("'alias' {alias:?} is not a valid account name: use {ALIAS_FORMAT}."));
                    }
                }
                let to = map.get("to").and_then(Value::as_str).map(|s| s.trim().to_string());
                if let Some(to) = to.as_deref() {
                    if !valid_alias(to) {
                        return Err(format!("'to' {to:?} is not a valid account name: use {ALIAS_FORMAT}."));
                    }
                }
                if !managed.iter().any(|t| t.name == name && t.alias == alias) {
                    managed.push(HostedTarget { name, alias, to });
                }
            }
            other => {
                let name = other.as_str().unwrap_or("").trim().to_lowercase();
                if name.is_empty() {
                    return Err("every target needs a non-empty 'name'.".into());
                }
                managed.push(HostedTarget { name, alias: None, to: None });
            }
        }
    }
    Ok((managed, mcp))
}

fn valid_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `status` for MCP servers: name, enabled, authorized (token on disk).
fn mcp_status_rows(config: &crate::config::UlncLawConfig, filter: &[String]) -> Vec<Value> {
    let home = crate::config::ulnclaw_home();
    config
        .mcp
        .servers
        .iter()
        .filter(|server| filter.is_empty() || filter.contains(&server.name))
        .map(|server| {
            let authorized = crate::mcp::oauth::load_tokens(&home, &server.name)
                .map(|tokens| tokens.is_valid())
                .unwrap_or(false);
            json!({
                "name": server.name,
                "mcp": true,
                "enabled": server.enabled,
                "authorized": authorized,
                "transport": if server.url.is_some() { "remote" } else { "stdio" },
            })
        })
        .collect()
}

/// `enable` for MCP servers (hermes `_McpBackend.enable`): the same
/// read-modify-write path as the dashboard toggle route
/// (`PUT /api/mcp/servers/{name}/enabled`).
fn mcp_enable(name: &str) -> Result<(), String> {
    let path = crate::config_cmd::config_path();
    let mut root = crate::config_cmd::load_toml(&path).map_err(|e| e.to_string())?;
    let servers = root
        .get_mut("mcp_servers")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| "no [mcp_servers] table in config".to_string())?;
    let entry = servers
        .get_mut(name)
        .ok_or_else(|| format!("no MCP server named '{name}'"))?;
    if let Some(table) = entry.as_table_mut() {
        table.insert("enabled".to_string(), toml::Value::Boolean(true));
    }
    crate::config_cmd::save_toml(&path, &root).map_err(|e| e.to_string())
}

/// `authorize` for MCP servers: run the OAuth flow for a configured server.
async fn mcp_authorize(name: &str) -> Result<Value, String> {
    let config = crate::config::UlncLawConfig::load(Some(&crate::config_cmd::config_path()))
        .map_err(|e| e.to_string())?;
    let server = config
        .mcp
        .servers
        .iter()
        .find(|server| server.name == name)
        .cloned()
        .ok_or_else(|| format!("no MCP server named '{name}'"))?;
    let server_url = server
        .url
        .clone()
        .unwrap_or_else(|| format!("stdio://{}", server.name));
    let oauth_cfg = server.oauth.clone();
    let home = crate::config::ulnclaw_home();
    match crate::mcp::oauth::get_access_token(&home, &name, &server_url, &oauth_cfg, true).await {
        Ok(token) => {
            let _ = token; // the token value itself never reaches the result
            Ok(json!({
                "name": name,
                "state": "connected",
                "authorized": true,
            }))
        }
        Err(e) => Ok(json!({
            "name": name,
            "state": "not_connected",
            "authorized": false,
            "error": e.to_string(),
        })),
    }
}

/// Hosted connector actions: ulnclaw has no hosted-connector backend, so the
/// result explains that instead of fabricating a connect flow. Shape follows
/// hermes' no-card result (one row per target), with `connect_url: null`.
fn hosted_result(action: &str, targets: &[HostedTarget]) -> Value {
    let rows: Vec<Value> = targets
        .iter()
        .map(|target| {
            json!({
                "name": target.name,
                "alias": target.alias,
                "state": "unavailable",
                "connect_url": Value::Null,
            })
        })
        .collect();
    json!({
        "ok": false,
        "action": action,
        "targets": rows,
        "note": "Hosted connector accounts are served through the Nous tool gateway, which this ulnclaw build does not have. Connect those accounts in the Nous Portal (your org's Connectors page) or the desktop app; this tool cannot start a hosted authorization here.",
    })
}

pub fn register(registry: &mut ToolRegistry) {
    registry.register(
        tool("manage_connections")
            .description(
                "Connect the user's app accounts and install MCP servers. Two kinds: a hosted connector account \
                 (Gmail, Notion, ...) served through the tool gateway, and an MCP server already configured in \
                 mcp_servers. Many names exist on both sides, so the user's own words decide: a target is MCP only \
                 when the user asks for an MCP server or a local server, or when the name exists only in \
                 mcp_servers; otherwise it is hosted. A target the other side owns is refused with the call that \
                 does work. Hosted: 'status' lists connectors, their accounts and whether each is connected. \
                 'display' (desktop only; elsewhere returns status) shows every connector and waits for Continue \
                 (300 s); put slugs to suggest in 'connectors'. Returns connected/newly_connected (+timed_out); \
                 the user saw the list, so do not repeat it. 'connect' starts an authorization for apps the user \
                 names; use it when a hosted connector tool call returns CONNECTION_REQUIRED. 'reconnect' checks \
                 each one and repairs only what is not connected. 'rename' names or renames an account. Pass \
                 SEVERAL slugs in one call. In the desktop app, the terminal UI and the interactive CLI the call \
                 shows the user a card and blocks until every app is connected, skipped, or the deadline passes; \
                 the result lists each target as connected / skipped / not_connected and never carries a link. \
                 Where no card exists (a one-shot run, a scheduled job, a messaging platform) the result carries \
                 a connect_url per app for the USER to open in a browser (never open it yourself); ask them to \
                 say when they are done, then use 'status'. MCP: 'enable' re-enables a disabled configured \
                 server, 'authorize' runs its OAuth. A new MCP server is added by the user with `ulnclaw mcp \
                 add`. They show the user an approval card and block until it settles; where no card exists the \
                 target runs at once and the result says what happened, with a link for the user to open when \
                 one is needed. A connected server's tools are named in the result and are callable at once \
                 through tool_describe/tool_call. Never hand-edit mcp_servers config — always use this tool. \
                 After a skip or a timeout, do not re-ask on your own: continue without the app or ask in chat. \
                 A later request from the USER for that same app is not a re-ask — run it. This tool can NOT \
                 disconnect, delete, or revoke an account — that is deliberately user-only. When asked, say so \
                 and direct the user to the Nous Portal (their org's Connectors page) or the desktop app.",
            )
            .parameters(json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["display", "status", "connect", "reconnect", "rename", "enable", "authorize"],
                        "description": "connect, reconnect and rename take hosted connector slugs only; enable and authorize take mcp:true targets only.",
                        "default": "status"
                    },
                    "connectors": {
                        "type": "array",
                        "items": {
                            "anyOf": [
                                { "type": "string" },
                                {
                                    "type": "object",
                                    "properties": {
                                        "name": { "type": "string" },
                                        "mcp": {
                                            "type": "boolean",
                                            "description": "true = an MCP server configured in mcp_servers; absent, false or a bare slug = a hosted connector account."
                                        },
                                        "alias": {
                                            "type": "string",
                                            "description": "Hosted only: the account's name. connect: a new name adds another account of the app (pick a short lowercase name from the user's words, e.g. 'work'; ask the user if unsure); reconnect: repairs that account; rename: its current name (or its label when unnamed). One aliased target per call."
                                        },
                                        "to": {
                                            "type": "string",
                                            "pattern": ALIAS_PATTERN,
                                            "description": "rename only: the new name."
                                        }
                                    },
                                    "required": ["name"],
                                    "additionalProperties": false
                                }
                            ]
                        },
                        "description": "Targets. REQUIRED for every action but status and display (e.g. [\"gmail\", {\"name\": \"linear\", \"mcp\": true}]); optional filter for status."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "reconnect only: restart the authorization even if the app is connected (account switch)."
                    }
                },
                "required": []
            }))
            .handler(move |args, ctx| {
                let args = args.clone();
                async move { run(args, &ctx).await }
            })
            .toolset("connections")
            .emoji("🔗")
            .build()
            .unwrap_or_else(|_| panic!("{} builds", "manage_connections")),
    );
}

async fn run(args: Value, _ctx: &ToolContext) -> crate::error::Result<Value> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_lowercase();

    // Retired action (hermes INSTALL_RETIRED): a session whose cached schema
    // predates the MCP catalog's removal can still send install.
    if action == "install" {
        return Ok(json!({
            "error": "'install' is no longer an action: there is no bundled MCP catalog. A server already in mcp_servers uses enable or authorize (targets {\"name\": ..., \"mcp\": true}); a new one is added by the user with `ulnclaw mcp add <name> --url <url>` (or --command for a local server)."
        }));
    }

    let (managed, mcp_targets) = normalize_targets(args.get("connectors")).map_err(crate::error::AgentError::Tool)?;

    // Validate the action against the target kinds (hermes validate_action).
    let mcp_actions = ["enable", "authorize"];
    if mcp_actions.contains(&action.as_str()) && mcp_targets.is_empty() {
        return Ok(json!({
            "error": format!("{action} takes mcp:true targets only (servers already configured in mcp_servers).")
        }));
    }
    if mcp_actions.contains(&action.as_str()) && !managed.is_empty() {
        return Ok(json!({
            "error": format!(
                "{} takes mcp:true targets only; {} {} hosted connector account(s): use connect/reconnect/rename for {}.",
                action,
                managed.len(),
                if managed.len() == 1 { "is a" } else { "are" },
                managed.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(", ")
            )
        }));
    }

    match action.as_str() {
        "status" => {
            let config = crate::config::UlncLawConfig::load(Some(&crate::config_cmd::config_path()))
                .map_err(|e| crate::error::AgentError::Config(e.to_string()))?;
            let mut rows = Vec::new();
            let filter: Vec<String> = mcp_targets.clone();
            rows.extend(mcp_status_rows(&config, &filter));
            // Hosted rows when no MCP filter narrowed the view.
            if !managed.is_empty() || mcp_targets.is_empty() {
                for target in &managed {
                    rows.push(json!({
                        "name": target.name,
                        "alias": target.alias,
                        "mcp": false,
                        "state": "unavailable",
                    }));
                }
            }
            Ok(json!({
                "ok": true,
                "action": "status",
                "targets": rows,
                "note": "MCP servers are listed with their enabled/authorized state. Hosted connector accounts need the Nous Portal or the desktop app.",
            }))
        }
        "enable" => {
            let mut results = Vec::new();
            let mut errors = Vec::new();
            for name in &mcp_targets {
                match mcp_enable(name) {
                    Ok(()) => results.push(json!({ "name": name, "state": "enabled" })),
                    Err(e) => errors.push(format!("{name}: {e}")),
                }
            }
            let mut out = json!({ "ok": errors.is_empty(), "action": "enable", "targets": results });
            if !errors.is_empty() {
                out["errors"] = json!(errors);
            }
            Ok(out)
        }
        "authorize" => {
            let mut results = Vec::new();
            for name in &mcp_targets {
                match mcp_authorize(name).await {
                    Ok(row) => results.push(row),
                    Err(e) => results.push(json!({ "name": name, "state": "not_connected", "error": e })),
                }
            }
            Ok(json!({ "ok": true, "action": "authorize", "targets": results }))
        }
        // Hosted actions: no hosted-connector backend in this build.
        other => Ok(hosted_result(other, &managed)),
    }
}

/// Config snapshot helper for the gateway RPC (`connections.status`).
pub fn status_snapshot() -> HashMap<String, Value> {
    let mut out = HashMap::new();
    match crate::config::UlncLawConfig::load(Some(&crate::config_cmd::config_path())) {
        Ok(config) => {
            out.insert("mcp".to_string(), json!(mcp_status_rows(&config, &[])));
        }
        Err(e) => {
            out.insert("error".to_string(), json!(e.to_string()));
        }
    }
    out
}
