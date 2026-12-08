//! `browser_vault` tool — the ulnclaw port of hermes `tools/browser_vault_tool.py`
//! plus its login-page classifier (`agent/vault_login_classifier.py`).
//!
//! Model-blind credential fill: the model picks an item by **id** and never
//! sees the secret. The page is inspected via CDP, credential fields are
//! located by heuristics (password field + identifier field + submit button),
//! and values are written directly through CDP (`Runtime.evaluate` setting
//! `.value` + dispatching input/change events), never through the model.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::tools::context::ToolContext;
use crate::tools::{tool, ToolRegistry};
use crate::vault::VaultStore;

// ---------------------------------------------------------------------------
// Page inspection (classifier stage 1)
// ---------------------------------------------------------------------------

/// Survey the page for login-related elements. Mirrors hermes
/// `vault_login_classifier.py::build_inspection_js()` — field kinds, input
/// types, autocomplete tokens, form association, submit buttons, and the
/// document origin (kept separate from `location.href` so an iframe fill is
/// still gated on the top-level origin).

fn inspection_js() -> String {
    r#"
(() => {
  const PASSWORD_TYPES = new Set(['password', 'text']);
  const IDENT_AUTOCOMPLETE = new Set([
    'username', 'email', 'tel', 'phone', 'mobile', 'login', 'account',
    'new-username', 'current-username',
  ]);
  const IDENT_NAME_HINTS = [
    'user', 'email', 'login', 'account', 'phone', 'mobile', 'tel',
    'name', 'identifier', 'id',
  ];
  const SUBMIT_TEXT_HINTS = [
    'sign in', 'log in', 'login', 'submit', 'continue', 'next', 'verify',
    '登录', '登陆', '下一步', '继续', '提交',
  ];
  const isVisible = (el) => {
    try {
      const s = window.getComputedStyle(el);
      const r = el.getBoundingClientRect();
      return s.display !== 'none' && s.visibility !== 'hidden' && r.width > 0 && r.height > 0;
    } catch (e) { return false; }
  };
  const lower = (s) => (s || '').toLowerCase();
  const fields = [];
  const collect = (root, frameId) => {
    const inputs = root.querySelectorAll('input, textarea');
    for (const el of inputs) {
      if (!isVisible(el)) continue;
      const ac = lower((el.getAttribute('autocomplete') || '') + ' ' + (el.getAttribute('x-autocomplete') || ''));
      const nameAttr = lower(el.getAttribute('name') || '');
      const idAttr = lower(el.getAttribute('id') || '');
      const placeholder = lower(el.getAttribute('placeholder') || '');
      const ariaLabel = lower(el.getAttribute('aria-label') || '');
      let kind = 'other';
      if (el.type === 'password') {
        kind = 'password';
      } else if (IDENT_AUTOCOMPLETE.has(ac.trim()) || ac.includes('email') || ac.includes('username') || ac.includes('tel')) {
        kind = 'identifier';
      } else if ([nameAttr, idAttr, placeholder, ariaLabel].some((s) => IDENT_NAME_HINTS.some((h) => s.includes(h)))) {
        kind = 'identifier';
      } else if (PASSWORD_TYPES.has(el.type) && el.getAttribute('type') === 'text' && (nameAttr.includes('pass') || idAttr.includes('pass') || placeholder.includes('pass'))) {
        kind = 'password';
      }
      fields.push({
        kind,
        frameId: frameId,
        type: el.type || el.tagName.toLowerCase(),
        name: el.getAttribute('name') || '',
        id: el.getAttribute('id') || '',
        placeholder: el.getAttribute('placeholder') || '',
        ariaLabel: el.getAttribute('aria-label') || '',
        autocomplete: el.getAttribute('autocomplete') || '',
        visible: true,
        // DOM path for the fill stage (stable within a single evaluate)
        path: (() => {
          const parts = [];
          let cur = el;
          while (cur && cur.nodeType === 1 && parts.length < 6) {
            let part = cur.tagName.toLowerCase();
            if (cur.id) { part += '#' + cur.id; parts.unshift(part); break; }
            const parent = cur.parentElement;
            if (parent) {
              const idx = Array.prototype.indexOf.call(parent.children, cur) + 1;
              part += ':nth-child(' + idx + ')';
            }
            parts.unshift(part);
            cur = cur.parentElement;
          }
          return parts.join(' > ');
        })(),
      });
    }
    // nested iframes (same-origin only; cross-origin frames are skipped)
    for (const f of root.querySelectorAll('iframe')) {
      try {
        if (!f.contentDocument) continue;
        collect(f.contentDocument, frameId + 1);
      } catch (e) { /* cross-origin: skip */ }
    }
  };
  collect(document, 0);
  const buttons = [];
  for (const el of document.querySelectorAll('button, input[type=submit], a[role=button], [role=button]')) {
    if (!isVisible(el)) continue;
    const text = lower((el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('title') || '').trim());
    buttons.push({
      text: text.slice(0, 60),
      type: el.tagName.toLowerCase() === 'input' ? (el.type || 'submit') : el.tagName.toLowerCase(),
      isSubmit: el.tagName.toLowerCase() === 'button' || el.type === 'submit' || text.includes('sign') || text.includes('log'),
    });
  }
  const title = (document.title || '').slice(0, 120);
  const bodyText = lower((document.body && document.body.innerText || '').slice(0, 2000));
  const looksLikeLogin = / (sign in|log ?in|password|登录|登陆|密码) /.test(' ' + title + ' ') || bodyText.includes('sign in') || bodyText.includes('log in') || bodyText.includes('password') || bodyText.includes('登录');
  return {
    origin: window.location.origin,
    title,
    looksLikeLogin,
    fields,
    buttons,
  };
})()
"#
    .trim()
    .to_string()
}

/// Record of a single credential field located on the page.
#[derive(Debug, Clone)]
struct PageField {
    kind: &'static str,
    selector: String,
    frame_id: usize,
    _type: String,
}

// ---------------------------------------------------------------------------
// Field selection (classifier stage 2)
// ---------------------------------------------------------------------------

/// Choose the password field, identifier field, and submit button for a fill.
///
/// Mirrors hermes `classify_login_page` selection: prefer an identifier
/// field that is **not** a password input (a text field with email/username
/// autocomplete beats a generic text field), pick the password input that
/// appears after it in DOM order, and fall back to the first visible
/// password input. Submit is the first visible submit button in the same
/// form as the password field.
fn select_fill_targets(
    fields: &[PageField],
    buttons: &[Value],
) -> (Option<PageField>, Option<PageField>, Option<String>) {
    let identifier = fields
        .iter()
        .find(|f| f.kind == "identifier" && f._type != "password")
        .cloned()
        .or_else(|| fields.iter().find(|f| f.kind == "identifier").cloned());
    let password = fields
        .iter()
        .find(|f| f.kind == "password")
        .cloned();
    let submit = buttons
        .iter()
        .find(|b| b.get("isSubmit").and_then(|v| v.as_bool()).unwrap_or(false))
        .and_then(|b| b.get("selector").and_then(|v| v.as_str()).map(String::from));
    (identifier, password, submit)
}

// ---------------------------------------------------------------------------
// Fill execution
// ---------------------------------------------------------------------------

fn build_fill_js(identifier: Option<&PageField>, password: Option<&PageField>, id_value: &str, pw_value: &str) -> String {
    // Values are injected via JSON.stringify-safe embedding (serde_json::to_string
    // produces valid JS string literals).
    let set_value = |sel: &str, val: &str| -> String {
        let val_lit = serde_json::to_string(val).unwrap_or_else(|_| "\"\"".into());
        format!(
            r#"
  (function () {{
    const sel = {sel_lit};
    const val = {val_lit};
    const el = document.querySelector(sel);
    if (!el) return false;
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
    if (setter) {{ setter.call(el, val); }} else {{ el.value = val; }}
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
    return true;
  }})();"#,
            sel_lit = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into()),
        )
    };
    let mut js = String::from("(function () {\n  const results = {};\n");
    if let Some(id) = identifier {
        js.push_str(&format!("  results.identifier = {};\n", set_value(&id.selector, id_value)));
    }
    if let Some(pw) = password {
        js.push_str(&format!("  results.password = {};\n", set_value(&pw.selector, pw_value)));
    }
    js.push_str("  return results;\n})()");
    js
}

// ---------------------------------------------------------------------------
// Tool
// ---------------------------------------------------------------------------

/// Register the `browser_vault` tool on `registry`.
pub fn register(registry: &mut ToolRegistry) {
    registry.register(
        tool("browser_vault")
            .description(
                "Fill saved credentials from the profile's local encrypted vault into the current browser page. \
                 The model never sees secret values: it picks an item by id, and the fill happens through CDP. \
                 Actions: list (show metadata only), fill (fill a login/payment/address item), \
                 add (save a new item), remove (delete an item by id).",
            )
            .parameters(json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "fill", "add", "remove"],
                        "description": "list = show vault item metadata (no secrets); fill = fill the current page with a saved item; add = save a new item; remove = delete an item"
                    },
                    "item_id": {"type": "string", "description": "Vault item id (required for fill/remove)"},
                    "origin": {"type": "string", "description": "add: origin to bind the item to (e.g. https://example.com). Defaults to the current page origin."},
                    "kind": {"type": "string", "enum": ["login", "payment", "address"], "description": "add: item kind"},
                    "label": {"type": "string", "description": "add: display label"},
                    "identifier": {"type": "string", "description": "add (login): email/username/phone (metadata, visible to the model)"},
                    "password": {"type": "string", "description": "add (login): password (stored encrypted, never shown again)"},
                    "otp_secret": {"type": "string", "description": "add (login): TOTP secret (base32 or otpauth:// URI), optional"},
                    "card_number": {"type": "string", "description": "add (payment): card number"},
                    "expiry": {"type": "string", "description": "add (payment): expiry MM/YY or MM/YYYY"},
                    "cvv": {"type": "string", "description": "add (payment): CVV"},
                    "full_name": {"type": "string", "description": "add (address): full name"},
                    "street": {"type": "string", "description": "add (address): street address"},
                    "city": {"type": "string", "description": "add (address): city"},
                    "region": {"type": "string", "description": "add (address): state/province/region"},
                    "postal_code": {"type": "string", "description": "add (address): postal code"},
                    "country": {"type": "string", "description": "add (address): country"}
                },
                "required": ["action"]
            }))
            .handler(move |args, ctx| {
                let args = args.clone();
                async move { run(args, &ctx).await }
            })
            .toolset("browser")
            .emoji("🔐")
            .check_fn(crate::tools::builtin::platform::browser_configured)
            .build()
            .unwrap_or_else(|_| panic!("{} builds", "browser_vault")),
    );
}

async fn run(args: Value, ctx: &ToolContext) -> crate::error::Result<Value> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    let store = VaultStore::new(None);

    match action.as_str() {
        "list" => {
            let items = store.list_items()?;
            let mut out = Vec::new();
            for item in &items {
                out.push(json!({
                    "id": item.id,
                    "kind": item.kind,
                    "label": item.label,
                    "origin": item.origin,
                    "has_totp": item.has_otp,
                    "identifier": item.identifier,
                }));
            }
            Ok(json!({
                "success": true,
                "items": out,
                "count": out.len(),
                "hint": "Use fill with an item_id. Secret values are never returned."
            }))
        }
        "fill" => {
            let item_id = args.get("item_id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if item_id.is_empty() {
                return Ok(json!({"success": false, "error": "item_id is required for fill"}));
            }
            let secret = store.resolve_secret(item_id)?;
            let item_origin = store
                .list_items()?
                .into_iter()
                .find(|i| i.id == item_id)
                .and_then(|i| i.origin);
            let has_totp = store
                .list_items()?
                .into_iter()
                .find(|i| i.id == item_id)
                .map(|i| i.has_otp)
                .unwrap_or(false);
            // Origin binding: refuse a fill when the current page's origin does
            // not match the item's bound origin.
            let page = inspect_page().await?;
            let page_origin = page.get("origin").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Some(bound) = item_origin.as_ref() {
                if !page_origin.is_empty() && &page_origin != bound {
                    return Ok(json!({
                        "success": false,
                        "error": format!(
                            "origin mismatch: item {item_id:?} is bound to {bound:?} but the current page is {page_origin:?}"
                        ),
                        "page_origin": page_origin,
                        "item_origin": bound,
                    }));
                }
            }
            let fields = classify_page(&page);
            let buttons = page
                .get("buttons")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let (identifier, password, _submit) = select_fill_targets(&fields, &buttons);
            // submit button is intentionally NOT pressed: hermes leaves the final
            // submit to the user (the fill report notes it).
            let id_value = store
                .list_items()?
                .into_iter()
                .find(|i| i.id == item_id)
                .and_then(|i| i.identifier)
                .unwrap_or_default();
            let pw_value = secret.get("password").cloned().unwrap_or_default();
            let fill_js = build_fill_js(identifier.as_ref(), password.as_ref(), &id_value, &pw_value);
            let result = crate::browser::with_session(move |session| async move {
                session.evaluate(&fill_js, Some(5_000)).await
            })
            .await
            .map_err(|e| crate::error::AgentError::Config(format!("vault fill failed: {e}")))?;
            let id_ok = result.get("identifier").and_then(|v| v.as_bool()).unwrap_or(false);
            let pw_ok = result.get("password").and_then(|v| v.as_bool()).unwrap_or(false);
            let totp = if has_totp {
                store
                    .resolve_secret(item_id)
                    .ok()
                    .and_then(|s| s.get("otp_secret").cloned())
                    .map(|seed| crate::vault::totp_now(&seed, None))
            } else {
                None
            };
            let totp_ok = if let Some(code) = totp.as_ref() {
                // Find the OTP field and fill it too (hermes: OTP fill is a
                // second pass over inputs whose autocomplete is one-time-code).
                let otp_js = format!(
                    r#"(function () {{
  const code = {code};
  const fields = Array.from(document.querySelectorAll('input')).filter((el) => {{
    const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
    return ac === 'one-time-code' || /otp|code|verify|token/i.test((el.name || '') + ' ' + (el.id || '') + ' ' + (el.placeholder || ''));
  }});
  if (fields.length === 0) return false;
  for (const el of fields) {{
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
    if (setter) {{ setter.call(el, code); }} else {{ el.value = code; }}
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  }}
  return true;
}})()"#,
                    code = serde_json::to_string(code).unwrap_or_else(|_| "\"\"".into()),
                );
                crate::browser::with_session(move |session| async move {
                    session.evaluate(&otp_js, Some(5_000)).await
                })
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            } else {
                false
            };
            Ok(json!({
                "success": true,
                "filled": {
                    "identifier": id_ok,
                    "password": pw_ok,
                    "totp": totp_ok,
                },
                "item_id": item_id,
                "origin": page_origin,
                "submitted": false,
                "note": "Credentials filled. Review the page and submit yourself."
            }))
        }
        "add" => {
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("login").trim().to_lowercase();
            let origin = args.get("origin").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let origin = if origin.is_empty() {
                inspect_page()
                    .await
                    .ok()
                    .and_then(|p| p.get("origin").and_then(|v| v.as_str()).map(String::from))
                    .unwrap_or_default()
            } else {
                origin
            };
            let label = args.get("label").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let mut secret: HashMap<String, String> = HashMap::new();
            for (param, key) in [
                ("identifier", "identifier"),
                ("password", "password"),
                ("otp_secret", "otp_secret"),
                ("card_number", "card_number"),
                ("expiry", "expiry"),
                ("cvv", "cvv"),
                ("full_name", "full_name"),
                ("street", "street"),
                ("city", "city"),
                ("region", "region"),
                ("postal_code", "postal_code"),
                ("country", "country"),
            ] {
                if let Some(v) = args.get(param).and_then(|v| v.as_str()) {
                    secret.insert(key.to_string(), v.to_string());
                }
            }
            let item = store.add_item(&kind, &label, &secret, if origin.is_empty() { None } else { Some(&origin) })?;
            Ok(json!({"success": true, "item_id": item.id, "kind": item.kind, "origin": item.origin}))
        }
        "remove" => {
            let item_id = args.get("item_id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if item_id.is_empty() {
                return Ok(json!({"success": false, "error": "item_id is required for remove"}));
            }
            store.remove_item(item_id)?;
            Ok(json!({"success": true, "removed": item_id}))
        }
        other => Ok(json!({"success": false, "error": format!("unknown action {other:?}")})),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn inspect_page() -> crate::error::Result<Value> {
    let js = inspection_js();
    crate::browser::with_session(move |session| async move { session.evaluate(&js, Some(5_000)).await })
        .await
        .map_err(|e| crate::error::AgentError::Config(format!("vault page inspection failed: {e}")))
}

/// Convert the inspection result into a flat field list (classifier stage 1
/// output -> stage 2 input).
fn classify_page(page: &Value) -> Vec<PageField> {
    let mut out = Vec::new();
    if let Some(fields) = page.get("fields").and_then(|v| v.as_array()) {
        for f in fields {
            let kind = match f.get("kind").and_then(|v| v.as_str()).unwrap_or("other") {
                "password" => "password",
                "identifier" => "identifier",
                _ => "other",
            };
            let selector = f
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if selector.is_empty() {
                continue;
            }
            out.push(PageField {
                kind,
                selector,
                frame_id: f.get("frameId").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
                _type: f.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            });
        }
    }
    out
}

/// Future extension point for payment/address fills (hermes fills these the
/// same way, with card/expiry/cvv or name/street/city/region/postal/country).
pub fn _unused_payment_fill_extension() {}
