//! `ulnclaw vault` — manage the local encrypted autofill vault
//! (the ulnclaw port of hermes `hermes_cli/vault.py`).
//!
//! Subcommands:
//! - `vault add`   interactive wizard; the password is read masked
//!   (never echoed, never accepted as argv). The login identifier is
//!   visible metadata and prompted normally.
//! - `vault list`  metadata only — labels, kinds, identifiers, origins,
//!   handles. Passwords are never shown.
//! - `vault rm`    remove an item by handle/id.
//! - `vault key`   where the vault key lives.
//! - `vault sources`  detected external password managers (1Password /
//!   Bitwarden CLI) — informational in this port.
//!
//! The vault backs the password-blind browser autofill tool
//! (`browser_vault` list / fill): the agent sees handles and login
//! identifiers, types the identifier itself, and the password is filled
//! through CDP without the model ever seeing it.

use std::collections::HashMap;

use clap::Subcommand;

use crate::secrets_cmd::{prompt, prompt_masked};
use crate::vault::{VaultItemMeta, VaultStore};

#[derive(Subcommand)]
pub enum VaultAction {
    /// Save a login, card or address ahead of time (optional: the agent asks you on the page when it needs one)
    Add {
        /// Item kind (interactive prompt when omitted)
        #[arg(long, value_name = "KIND")]
        kind: Option<String>,
    },
    /// List vault items (metadata only, never values)
    List,
    /// Remove a vault item by handle
    Rm { handle: String },
    /// Show where the local vault key is stored (vault.key file or OS keychain)
    Key,
    /// Show detected password managers (1Password, Bitwarden); they are on automatically
    Sources,
}

/// CLI entry point (`ulnclaw vault ...`).
pub fn vault_cmd(action: VaultAction) -> Result<(), String> {
    vault_command(action)
}

fn vault_command(action: VaultAction) -> Result<(), String> {
    let store = VaultStore::new(None);
    match action {
        VaultAction::Add { kind } => cmd_add(&store, kind.as_deref()),
        VaultAction::List => cmd_list(&store),
        VaultAction::Rm { handle } => cmd_rm(&store, &handle),
        VaultAction::Key => cmd_key(&store),
        VaultAction::Sources => cmd_sources(),
    }
}

fn cmd_add(store: &VaultStore, kind_arg: Option<&str>) -> Result<(), String> {
    println!(
        "Add a vault item (the password is encrypted at rest and the agent never sees it; \
         the identifier is visible metadata the agent can type itself)"
    );

    let mut kind = kind_arg.unwrap_or("").trim().to_lowercase();
    if kind.is_empty() {
        kind = "login".to_string();
    }
    while !["login", "payment", "address"].contains(&kind.as_str()) {
        kind = prompt("Kind (login/payment/address) [login]: ")?;
        if kind.is_empty() {
            kind = "login".to_string();
        }
        if !["login", "payment", "address"].contains(&kind.as_str()) {
            println!("Unknown kind {kind:?}");
            kind = String::new();
        }
    }

    let mut label = String::new();
    while label.is_empty() {
        label = prompt("Label (e.g. 'GitHub work account'): ")?;
    }

    let mut secret: HashMap<String, String> = HashMap::new();
    let origin;

    if kind == "login" {
        let mut origin_input = String::new();
        while origin_input.is_empty() {
            origin_input = prompt("Site origin (e.g. https://github.com): ")?;
        }
        origin = origin_input;

        let mut id_type = String::new();
        while !["email", "username", "phone"].contains(&id_type.as_str()) {
            id_type = prompt("Identifier type (email/username/phone) [email]: ")?;
            if id_type.is_empty() {
                id_type = "email".to_string();
            }
            if !["email", "username", "phone"].contains(&id_type.as_str()) {
                println!("Unknown identifier type {id_type:?}");
                id_type = String::new();
            }
        }

        let mut identifier = String::new();
        while identifier.is_empty() {
            let prompt_label = format!("{}: ", capitalize(&id_type));
            identifier = prompt(&prompt_label)?;
        }

        let mut password = String::new();
        while password.is_empty() {
            password = prompt_masked("Password (hidden): ")?;
        }

        let otp_secret = prompt_masked(
            "Authenticator key (optional, hidden; the 2FA \"setup key\" or otpauth:// link — Enter to skip): ",
        )?;

        secret.insert("identifier_type".to_string(), id_type);
        secret.insert("identifier".to_string(), identifier);
        secret.insert("password".to_string(), password);
        if !otp_secret.trim().is_empty() {
            secret.insert("otp_secret".to_string(), otp_secret);
        }
    } else {
        let fields: &[&str] = if kind == "payment" {
            &["card_number", "expiry", "cvv"]
        } else {
            &["full_name", "street", "city", "region", "postal_code", "country"]
        };
        let required: &[&str] = if kind == "payment" {
            &["card_number", "expiry", "cvv"]
        } else {
            &["full_name", "street", "city", "country"]
        };

        let mut origin_input = String::new();
        while origin_input.is_empty() {
            origin_input = prompt("Site origin the item may be filled on (e.g. https://shop.example.com): ")?;
        }
        origin = origin_input;
        println!("{kind} fields are filled only on that origin; card values are read hidden.");

        for field in fields {
            let is_required = required.contains(field);
            let field_name = field.replace('_', " ");
            let prompt_label = if is_required {
                format!("{field_name}: ")
            } else {
                format!("{field_name} (optional): ")
            };
            let read = |label: &str| {
                if kind == "payment" {
                    prompt_masked(label)
                } else {
                    prompt(label)
                }
            };
            let mut value = read(&prompt_label)?;
            while is_required && value.is_empty() {
                value = read(&prompt_label)?;
            }
            if !value.is_empty() {
                secret.insert(field.to_string(), value);
            }
        }
    }

    let meta = store
        .add_item(&kind, &label, &secret, Some(&origin))
        .map_err(|e| format!("Error: {e}"))?;

    println!(
        "Stored. handle={} kind={} origin={}",
        meta.id,
        meta.kind,
        meta.origin.unwrap_or_else(|| "-".to_string())
    );
    Ok(())
}

fn cmd_list(store: &VaultStore) -> Result<(), String> {
    let items = store.list_items().map_err(|e| format!("Error: {e}"))?;
    if items.is_empty() {
        println!("Vault is empty. Add an item with `ulnclaw vault add`.");
        return Ok(());
    }

    // Plain-text table (hermes uses rich.Table; a fixed-width layout keeps
    // the CLI dependency-free).
    let rows: Vec<(String, String, String, String, String, String)> = items
        .iter()
        .map(|VaultItemMeta { id, kind, label, identifier, origin, .. }| {
            (
                id.clone(),
                "local".to_string(),
                kind.clone(),
                label.clone(),
                identifier.clone().unwrap_or_else(|| "-".to_string()),
                origin.clone().unwrap_or_else(|| "-".to_string()),
            )
        })
        .collect();

    let w_handle = rows.iter().map(|r| r.0.len()).max().unwrap_or(7).max(7);
    let w_kind = rows.iter().map(|r| r.2.len()).max().unwrap_or(4).max(4);
    let w_label = rows.iter().map(|r| r.3.len()).max().unwrap_or(5).max(5);
    let w_ident = rows.iter().map(|r| r.4.len()).max().unwrap_or(10).max(10);

    println!(
        "{:<h$}  {:<7}  {:<k$}  {:<l$}  {:<i$}  Origin",
        "Handle",
        "Source",
        "Kind",
        "Label",
        "Identifier",
        h = w_handle,
        k = w_kind,
        l = w_label,
        i = w_ident
    );
    for (handle, source, kind, label, identifier, origin) in &rows {
        println!(
            "{handle:<h$}  {source:<7}  {kind:<k$}  {label:<l$}  {identifier:<i$}  {origin}",
            h = w_handle,
            k = w_kind,
            l = w_label,
            i = w_ident
        );
    }
    println!("Passwords are never shown; the agent fills them server-side from the handle.");
    Ok(())
}

fn cmd_rm(store: &VaultStore, handle: &str) -> Result<(), String> {
    let removed = store
        .remove_item(handle)
        .map_err(|e| format!("Error: {e}"))?;
    if removed {
        println!("Removed {handle}");
    } else {
        println!("No vault item with handle {handle:?}");
    }
    Ok(())
}

fn cmd_key(store: &VaultStore) -> Result<(), String> {
    let loc = store.key_location();
    let storage = loc.get("storage").and_then(|v| v.as_str()).unwrap_or("none");
    let path = loc.get("path").and_then(|v| v.as_str()).unwrap_or("-");
    match storage {
        "file" => println!("Vault key: file ({path})"),
        _ => println!("Vault key: none yet (it is created on first use at {path})"),
    }
    Ok(())
}

fn cmd_sources() -> Result<(), String> {
    // hermes `vault sources`: detected external password managers are on
    // automatically; `--disable`/`--enable` flip the opt-out. This port
    // reports detection only (the opt-out config write is a follow-up).
    let home = crate::config::ulnclaw_home();
    let bws = crate::secrets::find_bws(&home)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "not found".to_string());
    let op = which_op();
    println!("Detected password managers (they are on automatically):");
    println!("  1password: {}", if op.is_empty() { "not found" } else { &op });
    println!("  bitwarden: {bws}");
    Ok(())
}

fn which_op() -> String {
    for dir in std::env::var("PATH").unwrap_or_default().split(':') {
        let candidate = std::path::Path::new(dir).join("op");
        if candidate.is_file() {
            return candidate.display().to_string();
        }
    }
    String::new()
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}
