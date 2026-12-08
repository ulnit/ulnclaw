//! Local encrypted vault for browser autofill secrets — the ulnclaw port of
//! hermes `agent/vault_store.py`.
//!
//! Profile-scoped, model-blind credential store. Metadata (kind, label, origin,
//! timestamps) lives alongside an encrypted secret payload; the payload is
//! encrypted at rest with a locally generated key (Fernet-compatible:
//! AES-128-CBC + HMAC-SHA256, so a vault written by hermes opens here and vice
//! versa). The model only ever sees opaque handles + metadata — secret values
//! are resolved server-side by the browser fill path and never enter tool
//! results, logs, or the session DB.
//!
//! Design notes (upstream parity):
//! - "default frictionless, 0600 files OK": the key file and vault file are
//!   created 0600 under `<HOME>/vault/`.
//! - Three item kinds: `login` (password-only secret + optional TOTP seed),
//!   `payment` (card fields) and `address`; `PAYMENT_FIELDS` /
//!   `ADDRESS_FIELDS` are the canonical payload names.
//! - Keychain storage (`vault.key_storage: keychain`) is opt-in upstream; this
//!   port keeps the file layout only (documented difference).
//!
//! Wire format (hermes `VaultStore._read_all` / `_write_all`):
//! `vault.json.enc` = Fernet(key).encrypt(json({"version": 1, "items":[...]}))
//! where each item is `{"id": "vault_<12hex>", "kind", "label", "origin",
//! "identifier_type", "identifier", "created_at", "secret": {...}}`.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use hmac::Mac;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{AgentError, Result};

pub const VAULT_KINDS: [&str; 3] = ["login", "payment", "address"];
pub const LOGIN_IDENTIFIER_TYPES: [&str; 3] = ["email", "phone", "username"];

/// Canonical secret-payload fields per non-login kind. Each maps to the WHATWG
/// autocomplete token the browser fill targets (see `vault_classifier`).
pub const PAYMENT_FIELDS: [(&str, &str); 6] = [
    ("card_number", "cc-number"),
    ("cardholder_name", "cc-name"),
    ("exp_month", "cc-exp-month"),
    ("exp_year", "cc-exp-year"),
    ("cvc", "cc-csc"),
    ("billing_postal_code", "postal-code"),
];

pub const ADDRESS_FIELDS: [(&str, &str); 6] = [
    ("address_line1", "address-line1"),
    ("address_line2", "address-line2"),
    ("city", "address-level2"),
    ("state", "address-level1"),
    ("postal_code", "postal-code"),
    ("country", "country-name"),
];

fn required_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "payment" => &["card_number", "exp_month", "exp_year", "cvc"],
        "address" => &["address_line1", "city", "postal_code", "country"],
        _ => &[],
    }
}

// ---------------------------------------------------------------------------
// Fernet (AES-128-CBC + HMAC-SHA256), compatible with the `cryptography` package
// so a hermes-written vault decrypts here and vice versa.
// ---------------------------------------------------------------------------

const FERNET_PREFIX: [u8; 1] = [0x80];

/// A Fernet key is 32 bytes: 16 bytes signing + 16 bytes encryption, url-safe
/// base64-encoded (44 chars).
pub struct Fernet {
    signing: [u8; 16],
    encryption: [u8; 16],
}

fn b64_urlsafe() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

impl Fernet {
    pub fn new(key_b64: &str) -> Result<Self> {
        let raw = b64_urlsafe()
            .decode(key_b64.trim())
            .map_err(|_| AgentError::Config("vault key is not valid base64".into()))?;
        if raw.len() != 32 {
            return Err(AgentError::Config(
                "vault key must be 32 bytes (Fernet)".into(),
            ));
        }
        let mut signing = [0u8; 16];
        let mut encryption = [0u8; 16];
        signing.copy_from_slice(&raw[..16]);
        encryption.copy_from_slice(&raw[16..]);
        Ok(Self {
            signing,
            encryption,
        })
    }

    pub fn generate_key() -> String {
        use rand::RngCore;
        let mut raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut raw);
        b64_urlsafe().encode(raw)
    }

    /// Encrypt: `0x80 || ts(8 BE) || IV(16) || ciphertext || HMAC(32)`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Vec<u8> {
        use aes::cipher::{BlockEncryptMut, KeyIvInit};
        use rand::RngCore;
        type Enc = cbc::Encryptor<aes::Aes128>;
        let mut iv = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut iv);

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // PKCS#7 pad to the 16-byte block size, then CBC-encrypt (the `cipher`
        // crate's `_vec_mut` helpers need its `alloc` feature). The Encryptor
        // carries the chaining state across `encrypt_block_mut` calls.
        let block = 16usize;
        let pad = block - (plaintext.len() % block);
        let mut buffer = plaintext.to_vec();
        buffer.extend(std::iter::repeat(pad as u8).take(pad));
        let mut encryptor = Enc::new((&self.encryption).into(), (&iv).into());
        for chunk in buffer.chunks_mut(block) {
            let mut b = aes::cipher::Block::<aes::Aes128>::clone_from_slice(chunk);
            encryptor.encrypt_block_mut(&mut b);
            chunk.copy_from_slice(&b);
        }
        let ciphertext = buffer;

        let mut body = Vec::with_capacity(1 + 8 + 16 + ciphertext.len());
        body.push(0x80);
        body.extend_from_slice(&ts.to_be_bytes());
        body.extend_from_slice(&iv);
        body.extend_from_slice(&ciphertext);

        let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(&self.signing)
            .expect("HMAC accepts any key length");
        mac.update(&body);
        let tag = mac.finalize().into_bytes();
        body.extend_from_slice(&tag);
        body
    }

    /// Decrypt; returns `None` on ANY failure (bad key, corruption, tampering)
    /// — never a partial value.
    pub fn decrypt(&self, blob: &[u8]) -> Option<Vec<u8>> {
        if blob.len() < 1 + 8 + 16 + 32 {
            return None;
        }
        if blob[0] != 0x80 {
            return None;
        }
        let (body, tag) = blob.split_at(blob.len() - 32);
        let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(&self.signing)
            .expect("HMAC accepts any key length");
        mac.update(body);
        if mac.verify_slice(tag).is_err() {
            return None;
        }
        let iv = &body[9..25];
        let ciphertext = &body[25..];
        type Dec = cbc::Decryptor<aes::Aes128>;
        use aes::cipher::{BlockDecryptMut, KeyIvInit};
        if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
            return None;
        }
        // Block-by-block CBC decrypt (the `cipher` crate's `_vec_mut` helpers
        // need its `alloc` feature); the Decryptor carries the chaining state.
        let mut buffer = ciphertext.to_vec();
        let mut decryptor = Dec::new((&self.encryption).into(), (iv).into());
        for chunk in buffer.chunks_mut(16) {
            let mut b = aes::cipher::Block::<aes::Aes128>::clone_from_slice(chunk);
            decryptor.decrypt_block_mut(&mut b);
            chunk.copy_from_slice(&b);
        }
        // PKCS#7 unpad
        let pad = *buffer.last()? as usize;
        if pad == 0 || pad > 16 || buffer.len() < pad {
            return None;
        }
        if !buffer[buffer.len() - pad..].iter().all(|&b| b as usize == pad) {
            return None;
        }
        buffer.truncate(buffer.len() - pad);
        Some(buffer)
    }
}

// ---------------------------------------------------------------------------
// Origin normalization (hermes `normalize_origin`)
// ---------------------------------------------------------------------------
/// Normalize a URL or origin to `scheme://host[:port]`. Default ports (80 for
/// http, 443 for https) are stripped so `https://example.com` and
/// `https://example.com:443` compare equal.
pub fn normalize_origin(url_or_origin: &str) -> Result<String> {
    let value = url_or_origin.trim();
    if value.is_empty() {
        return Err(AgentError::Config("origin is required".into()));
    }
    if !value.contains("://") {
        return Err(AgentError::Config(format!(
            "origin must include a scheme (got {value:?})"
        )));
    }
    let parsed = url::Url::parse(value)
        .map_err(|_| AgentError::Config(format!("could not parse origin from {value:?}")))?;
    let scheme = parsed.scheme().to_lowercase();
    let host = parsed
        .host_str()
        .map(|h| h.to_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| AgentError::Config(format!("could not parse origin from {value:?}")))?;
    if scheme.is_empty() || host.is_empty() {
        return Err(AgentError::Config(format!(
            "could not parse origin from {value:?}"
        )));
    }
    // Put the brackets back on an IPv6 host the way a browser serializes it
    // (`location.origin`); `Url::host_str` strips them.
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    match parsed.port() {
        None => Ok(format!("{scheme}://{host}")),
        Some(80) if scheme == "http" => Ok(format!("{scheme}://{host}")),
        Some(443) if scheme == "https" => Ok(format!("{scheme}://{host}")),
        Some(port) => Ok(format!("{scheme}://{host}:{port}")),
    }
}

// ---------------------------------------------------------------------------
// TOTP (RFC 6238), hermes `normalize_otp_secret` + `totp_now`
// ---------------------------------------------------------------------------

const OTP_ALGOS: [&str; 3] = ["SHA1", "SHA256", "SHA512"];

/// Accept a raw base32 seed or an `otpauth://totp/...` URI. Returns the
/// canonical stored form: the bare uppercase base32 seed, followed by
/// `|digits|period|algo` ONLY when the URI departs from the RFC 6238 defaults
/// (6 / 30 / SHA1), so a plain seed stays a plain seed. The canonical form
/// itself is accepted too (idempotent).
pub fn normalize_otp_secret(value: &str) -> Result<String> {
    let mut value = value.trim().to_string();
    if value.is_empty() {
        return Ok(String::new());
    }
    let (mut digits, mut period, mut algo) = (6u32, 30u32, "SHA1".to_string());
    if value.contains('|') {
        let (seed_part, digits_part, period_part, algo_part) = match value.splitn(4, '|').collect::<Vec<&str>>()[..] {
            [a, b, c, d] => (a.to_string(), b.to_string(), c.to_string(), d.to_string()),
            _ => return Err(AgentError::Config(
                "authenticator key must be a base32 secret or an otpauth:// URI".into(),
            )),
        };
        let canonical_ok = seed_part.chars().all(|c| c.is_ascii_alphanumeric())
            && digits_part.chars().all(|c| c.is_ascii_digit())
            && period_part.chars().all(|c| c.is_ascii_digit());
        if !canonical_ok {
            return Err(AgentError::Config(
                "authenticator key must be a base32 secret or an otpauth:// URI".into(),
            ));
        }
        digits = digits_part.parse().unwrap_or(6);
        period = period_part.parse().unwrap_or(30);
        algo = algo_part.to_uppercase();
        value = seed_part;
        if ![6, 7, 8].contains(&digits) || period == 0 || !OTP_ALGOS.contains(&algo.as_str()) {
            return Err(AgentError::Config(
                "unsupported authenticator parameters (digits 6-8, period > 0, SHA1/SHA256/SHA512)"
                    .into(),
            ));
        }
    } else if value.to_lowercase().starts_with("otpauth://") {
        let parsed = url::Url::parse(&value)
            .map_err(|_| AgentError::Config("invalid otpauth:// URI".into()))?;
        if parsed.host_str().map(|h| h.to_lowercase()).as_deref() != Some("totp") {
            return Err(AgentError::Config(
                "only otpauth://totp links are supported (counter-based HOTP is not)".into(),
            ));
        }
        let mut qs: HashMap<String, String> = HashMap::new();
        for (k, v) in parsed.query_pairs() {
            qs.entry(k.to_lowercase()).or_insert_with(|| v.to_string());
        }
        value = qs.get("secret").cloned().unwrap_or_default();
        digits = qs
            .get("digits")
            .and_then(|d| d.parse().ok())
            .unwrap_or(6);
        period = qs
            .get("period")
            .and_then(|p| p.parse().ok())
            .unwrap_or(30);
        algo = qs
            .get("algorithm")
            .map(|a| a.to_uppercase().replace('-', ""))
            .unwrap_or_else(|| "SHA1".to_string());
        if ![6, 7, 8].contains(&digits) || period == 0 || !OTP_ALGOS.contains(&algo.as_str()) {
            return Err(AgentError::Config(
                "unsupported otpauth:// parameters (digits 6-8, period > 0, SHA1/SHA256/SHA512)"
                    .into(),
            ));
        }
    }
    let seed: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_uppercase()
        .trim_end_matches('=')
        .to_string();
    if seed.is_empty() || seed.chars().any(|c| !(c.is_ascii_uppercase() || c.is_ascii_digit())) {
        return Err(AgentError::Config(
            "authenticator key must be a base32 secret or an otpauth:// URI".into(),
        ));
    }
    // base32 alphabet is A-Z2-7; reject 0/1/8/9 like upstream
    if seed.chars().any(|c| matches!(c, '0' | '1' | '8' | '9')) {
        return Err(AgentError::Config(
            "authenticator key must be a base32 secret or an otpauth:// URI".into(),
        ));
    }
    if (digits, period, algo.as_str()) == (6, 30, "SHA1") {
        Ok(seed)
    } else {
        Ok(format!("{seed}|{digits}|{period}|{algo}"))
    }
}

/// RFC 6238 TOTP for a stored seed (see `normalize_otp_secret` for the
/// `seed|digits|period|algo` form). Stdlib only.
pub fn totp_now(seed: &str, at: Option<u64>) -> String {
    let (seed, digits, period, algo) = if seed.contains('|') {
        let parts: Vec<&str> = seed.splitn(4, '|').collect();
        (
            parts[0].to_string(),
            parts[1].parse().unwrap_or(6),
            parts[2].parse().unwrap_or(30),
            parts[3].to_uppercase(),
        )
    } else {
        (seed.to_string(), 6, 30, "SHA1".to_string())
    };
    let counter = at.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }) / period.max(1);
    let key = match base32_decode(&seed) {
        Some(k) => k,
        None => return String::new(),
    };
    let msg = counter.to_be_bytes();
    let digest: Vec<u8> = match algo.as_str() {
        "SHA256" => {
            let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(&key)
                .expect("HMAC accepts any key length");
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
        "SHA512" => {
            let mut mac = <hmac::Hmac<sha2::Sha512> as hmac::Mac>::new_from_slice(&key)
                .expect("HMAC accepts any key length");
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
        _ => {
            let mut mac = <hmac::Hmac<sha1::Sha1> as hmac::Mac>::new_from_slice(&key)
                .expect("HMAC accepts any key length");
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
    };
    let offset = (digest.last().copied().unwrap_or(0) & 0x0F) as usize;
    let code = u32::from_be_bytes([
        digest[offset],
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) & 0x7FFF_FFFF;
    format!("{:0width$}", code % 10u32.pow(digits), width = digits as usize)
}

/// Minimal RFC 4648 base32 decode (A-Z, 2-7), no padding required.
pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut buf = 0u64;
    let mut bits = 0u32;
    let mut out = Vec::new();
    for c in input.chars() {
        if c == '=' || c.is_whitespace() {
            continue;
        }
        let v = match c.to_ascii_uppercase() {
            'A'..='Z' => c as u8 - b'A',
            '2'..='7' => c as u8 - b'2' + 26,
            _ => return None,
        } as u64;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Item metadata + store
// ---------------------------------------------------------------------------

/// Metadata-only view of a vault item. Never contains secret values.
///
/// For `kind = "login"` the identifier (email/username/phone) is metadata, not
/// a secret: the agent may see it and type it itself. Only the password is
/// vault-secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VaultItemMeta {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub origin: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// A TOTP seed is stored: 2FA codes can be minted without asking the user.
    #[serde(default)]
    pub has_otp: bool,
}

impl VaultItemMeta {
    /// hermes `VaultItemMeta.to_dict`.
    pub fn to_dict(&self) -> Value {
        let mut out = json!({
            "id": self.id,
            "kind": self.kind,
            "label": self.label,
            "origin": self.origin,
            "created_at": self.created_at,
        });
        if let Some(identifier) = &self.identifier {
            out["identifier"] = Value::String(identifier.clone());
            out["identifier_type"] = Value::String(self.identifier_type.clone().unwrap_or_default());
        }
        if self.has_otp {
            out["has_otp"] = Value::Bool(true);
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultRecord {
    id: String,
    kind: String,
    label: String,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    identifier_type: Option<String>,
    #[serde(default)]
    identifier: Option<String>,
    created_at: String,
    #[serde(default)]
    updated_at: Option<String>,
    secret: HashMap<String, String>,
}

/// The stored fields for a full item (the one validation path `add_item` and
/// `update_item` share).
#[derive(Debug, Clone)]
struct Validated {
    label: String,
    origin: Option<String>,
    identifier_type: Option<String>,
    identifier: Option<String>,
    secret: HashMap<String, String>,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn new_item_id() -> String {
    format!("vault_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// Encrypted, profile-scoped vault under `<HOME>/vault/`.
pub struct VaultStore {
    base: PathBuf,
    lock: Mutex<()>,
}

impl std::fmt::Debug for VaultStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultStore").field("base", &self.base).finish()
    }
}

fn vault_error(msg: impl Into<String>) -> AgentError {
    AgentError::Tool(msg.into())
}

impl VaultStore {
    pub fn new(base: Option<PathBuf>) -> Self {
        let base = base.unwrap_or_else(|| crate::config::ulnclaw_home().join("vault"));
        Self {
            base,
            lock: Mutex::new(()),
        }
    }

    pub fn base_dir(&self) -> &Path {
        &self.base
    }

    fn vault_path(&self) -> PathBuf {
        self.base.join("vault.json.enc")
    }

    fn key_path(&self) -> PathBuf {
        self.base.join("vault.key")
    }

    fn ensure_dir(&self) -> Result<()> {
        if !self.base.exists() {
            fs::create_dir_all(&self.base).map_err(|e| vault_error(format!("vault dir: {e}")))?;
        }
        Ok(())
    }

    /// Atomic + durable write: an interrupted write must never leave a partial
    /// key/vault file.
    fn atomic_write(&self, path: &Path, data: &[u8]) -> Result<()> {
        let tmp = path.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp).map_err(|e| vault_error(format!("vault write: {e}")))?;
            f.write_all(data).map_err(|e| vault_error(format!("vault write: {e}")))?;
            f.sync_all().map_err(|e| vault_error(format!("vault fsync: {e}")))?;
        }
        // 0600 on unix (the upstream policy: frictionless, 0600 files OK)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, path).map_err(|e| vault_error(format!("vault rename: {e}")))?;
        Ok(())
    }

    fn load_key(&self) -> Result<Fernet> {
        let key_b64 = fs::read_to_string(self.key_path())
            .map_err(|_| vault_error("The vault key could not be found (vault.key missing)."))?;
        Fernet::new(&key_b64)
    }

    /// Read the key, creating it (and the vault dir) on first use.
    fn load_or_create_key(&self) -> Result<Fernet> {
        if self.key_path().exists() {
            return self.load_key();
        }
        self.ensure_dir()?;
        let key = Fernet::generate_key();
        self.atomic_write(&self.key_path(), key.as_bytes())?;
        Fernet::new(&key)
    }

    /// Decrypt the whole vault into records (hermes `_read_all`).
    fn read_all(&self, fernet: &Fernet) -> Result<Vec<VaultRecord>> {
        let path = self.vault_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let blob = fs::read(&path).map_err(|e| vault_error(format!("vault read: {e}")))?;
        if blob.is_empty() {
            return Ok(Vec::new());
        }
        let raw = fernet.decrypt(&blob).ok_or_else(|| {
            vault_error("vault file could not be decrypted (key mismatch or corruption)")
        })?;
        let parsed: Value = serde_json::from_slice(&raw)
            .map_err(|_| vault_error("vault file is corrupted (invalid JSON)"))?;
        let items = parsed
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match serde_json::from_value::<VaultRecord>(item.clone()) {
                Ok(rec) => out.push(rec),
                Err(_) => return Err(vault_error("vault file is corrupted (unexpected shape)")),
            }
        }
        Ok(out)
    }

    fn write_all(&self, fernet: &Fernet, items: &[VaultRecord]) -> Result<()> {
        self.ensure_dir()?;
        let payload = serde_json::to_vec(&json!({ "version": 1, "items": items }))
            .map_err(|e| vault_error(format!("vault serialize: {e}")))?;
        let blob = fernet.encrypt(&payload);
        self.atomic_write(&self.vault_path(), &blob)
    }

    fn meta_of(rec: &VaultRecord) -> VaultItemMeta {
        VaultItemMeta {
            id: rec.id.clone(),
            kind: rec.kind.clone(),
            label: rec.label.clone(),
            origin: rec.origin.clone(),
            created_at: rec.created_at.clone(),
            identifier_type: rec.identifier_type.clone().filter(|_| rec.identifier.is_some()),
            identifier: rec.identifier.clone().filter(|s| !s.is_empty()),
            has_otp: rec.secret.get("otp_secret").map(|s| !s.is_empty()).unwrap_or(false),
        }
    }

    /// The one validation path `add_item` and `update_item` share.
    fn validate(kind: &str, label: &str, secret: &HashMap<String, String>, origin: Option<&str>) -> Result<Validated> {
        if !VAULT_KINDS.contains(&kind) {
            return Err(vault_error(format!(
                "unknown vault kind {kind:?} (expected one of login/payment/address)"
            )));
        }
        let label = label.trim();
        if label.is_empty() {
            return Err(vault_error("label is required"));
        }
        let mut secret = secret.clone();
        let norm_origin: Option<String>;
        let mut identifier: Option<String> = None;
        let mut identifier_type: Option<String> = None;
        if kind == "login" {
            let origin = origin.filter(|o| !o.trim().is_empty())
                .ok_or_else(|| vault_error("origin is required for login items"))?;
            norm_origin = Some(normalize_origin(origin)?);
            let id_type = secret
                .remove("identifier_type")
                .filter(|s| !s.is_empty());
            let id_type = match id_type {
                Some(t) if LOGIN_IDENTIFIER_TYPES.contains(&t.as_str()) => t,
                _ => return Err(vault_error(format!(
                    "identifier_type must be one of {LOGIN_IDENTIFIER_TYPES:?}"
                ))),
            };
            let id = secret
                .remove("identifier")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| vault_error("login items require identifier and password"))?;
            let password = secret
                .get("password")
                .cloned()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| vault_error("login items require identifier and password"))?;
            identifier = Some(id);
            identifier_type = Some(id_type);
            // Login secret payload is password (+ optional TOTP seed); identifier
            // lives in metadata and any stray origin echo is dropped.
            let otp_secret = normalize_otp_secret(secret.get("otp_secret").map(|s| s.as_str()).unwrap_or(""))?;
            let mut payload = HashMap::new();
            payload.insert("password".to_string(), password);
            if !otp_secret.is_empty() {
                payload.insert("otp_secret".to_string(), otp_secret);
            }
            secret = payload;
        } else {
            let allowed: &[(&str, &str)] = if kind == "payment" { &PAYMENT_FIELDS } else { &ADDRESS_FIELDS };
            secret.retain(|k, v| allowed.iter().any(|(name, _)| name == k) && !v.trim().is_empty());
            let missing: Vec<&str> = required_fields(kind)
                .iter()
                .copied()
                .filter(|f| !secret.contains_key(*f))
                .collect();
            if !missing.is_empty() {
                return Err(vault_error(format!(
                    "{kind} items require {}",
                    missing.join(", ")
                )));
            }
            norm_origin = match origin.filter(|o| !o.trim().is_empty()) {
                Some(o) => Some(normalize_origin(o)?),
                None => None,
            };
        }
        Ok(Validated {
            label: label.to_string(),
            origin: norm_origin,
            identifier_type,
            identifier,
            secret,
        })
    }

    /// Add an item. `secret` is the sensitive payload (encrypted at rest).
    ///
    /// For `kind = "login"`, `origin` is required and the payload must contain
    /// `identifier_type`, `identifier` and `password`. The identifier fields are
    /// NOT secret — they are moved into item metadata; only `password` (and the
    /// optional `otp_secret`) stays in the encrypted secret payload.
    pub fn add_item(
        &self,
        kind: &str,
        label: &str,
        secret: &HashMap<String, String>,
        origin: Option<&str>,
    ) -> Result<VaultItemMeta> {
        let validated = Self::validate(kind, label, secret, origin)?;
        let record = VaultRecord {
            id: new_item_id(),
            kind: kind.to_string(),
            label: validated.label,
            origin: validated.origin,
            identifier_type: validated.identifier_type,
            identifier: validated.identifier,
            created_at: now_iso(),
            updated_at: None,
            secret: validated.secret,
        };
        let _guard = self.lock.lock().map_err(|_| vault_error("vault lock poisoned"))?;
        let fernet = self.load_or_create_key()?;
        let mut items = self.read_all(&fernet)?;
        items.push(record.clone());
        self.write_all(&fernet, &items)?;
        Ok(Self::meta_of(&record))
    }

    /// Edit an item in place. `None` keeps the stored value; an empty value
    /// removes an optional field. The merged item is re-validated exactly as
    /// `add_item` validates a new one.
    pub fn update_item(
        &self,
        item_id: &str,
        label: Option<&str>,
        origin: Option<&str>,
        secret: Option<&HashMap<String, String>>,
    ) -> Result<VaultItemMeta> {
        let _guard = self.lock.lock().map_err(|_| vault_error("vault lock poisoned"))?;
        let fernet = self.load_or_create_key()?;
        let mut items = self.read_all(&fernet)?;
        let index = items
            .iter()
            .position(|r| r.id == item_id)
            .ok_or_else(|| vault_error(format!("no vault item with id {item_id:?}")))?;
        let rec = items[index].clone();
        let kind = rec.kind.clone();
        let mut merged: HashMap<String, String> = rec.secret.clone();
        if kind == "login" {
            merged.insert("identifier_type".into(), rec.identifier_type.clone().unwrap_or_default());
            merged.insert("identifier".into(), rec.identifier.clone().unwrap_or_default());
        }
        for (key, value) in secret.unwrap_or(&HashMap::new()) {
            if value.is_empty() {
                if key == "identifier" || key == "password" {
                    merged.insert(key.clone(), String::new()); // re-validation rejects it
                } else {
                    merged.remove(key);
                }
            } else {
                merged.insert(key.clone(), value.clone());
            }
        }
        let validated = Self::validate(
            &kind,
            label.unwrap_or(&rec.label),
            &merged,
            origin.or(rec.origin.as_deref()),
        )?;
        let updated = VaultRecord {
            id: rec.id,
            kind,
            label: validated.label,
            origin: validated.origin,
            identifier_type: validated.identifier_type,
            identifier: validated.identifier,
            created_at: rec.created_at,
            updated_at: Some(now_iso()),
            secret: validated.secret,
        };
        items[index] = updated.clone();
        self.write_all(&fernet, &items)?;
        Ok(Self::meta_of(&updated))
    }

    /// Metadata-only listing. Secret payloads are never included.
    pub fn list_items(&self) -> Result<Vec<VaultItemMeta>> {
        let _guard = self.lock.lock().map_err(|_| vault_error("vault lock poisoned"))?;
        let fernet = self.load_or_create_key()?;
        Ok(self.read_all(&fernet)?.iter().map(Self::meta_of).collect())
    }

    pub fn has_items(&self) -> bool {
        self.list_items().map(|i| !i.is_empty()).unwrap_or(false)
    }

    pub fn remove_item(&self, item_id: &str) -> Result<bool> {
        let _guard = self.lock.lock().map_err(|_| vault_error("vault lock poisoned"))?;
        let fernet = self.load_or_create_key()?;
        let items = self.read_all(&fernet)?;
        let before = items.len();
        let remaining: Vec<VaultRecord> = items.into_iter().filter(|r| r.id != item_id).collect();
        if remaining.len() == before {
            return Ok(false);
        }
        self.write_all(&fernet, &remaining)?;
        Ok(true)
    }

    pub fn get_meta(&self, item_id: &str) -> Result<Option<VaultItemMeta>> {
        Ok(self.list_items()?.into_iter().find(|m| m.id == item_id))
    }

    /// Every item's metadata and secret payload from ONE locked read, by id
    /// (server-side only, like `resolve_secret`): a fill checks the origin and
    /// resolves the secret from the same edit.
    pub fn snapshot(&self) -> Result<HashMap<String, (VaultItemMeta, HashMap<String, String>)>> {
        let _guard = self.lock.lock().map_err(|_| vault_error("vault lock poisoned"))?;
        let fernet = self.load_or_create_key()?;
        let mut out = HashMap::new();
        for rec in self.read_all(&fernet)? {
            let meta = Self::meta_of(&rec);
            out.insert(rec.id.clone(), (meta, rec.secret));
        }
        Ok(out)
    }

    /// Resolve the decrypted secret payload for server-side use ONLY.
    ///
    /// Callers must never place the returned values into tool results, logs,
    /// exceptions, or any string that reaches the session DB.
    pub fn resolve_secret(&self, item_id: &str) -> Result<HashMap<String, String>> {
        let _guard = self.lock.lock().map_err(|_| vault_error("vault lock poisoned"))?;
        let fernet = self.load_or_create_key()?;
        for rec in self.read_all(&fernet)? {
            if rec.id == item_id {
                return Ok(rec.secret);
            }
        }
        Err(vault_error(format!("no vault item with id {item_id:?}")))
    }

    /// Where this vault's key lives (never the key itself), for `vault key`.
    pub fn key_location(&self) -> Value {
        if self.key_path().exists() {
            json!({"storage": "file", "path": self.key_path()})
        } else {
            json!({"storage": "none", "path": self.key_path()})
        }
    }
}

/// Defensively strip any secret values from a string (e.g. an exception
/// message) before it can be surfaced. Case-sensitive exact substring scrub.
pub fn scrub_secret_from_text(text: &str, secret: &HashMap<String, String>) -> String {
    let mut scrubbed = text.to_string();
    for value in secret.values() {
        if value.len() >= 3 && scrubbed.contains(value.as_str()) {
            scrubbed = scrubbed.replace(value.as_str(), "[REDACTED]");
        }
    }
    // Also collapse anything that looks like a leaked password-ish token in
    // common key=value echoes.
    let re = regex::Regex::new(r#"(password['"]?\s*[:=]\s*)\S+"#).expect("static regex");
    re.replace_all(&scrubbed, "${1}[REDACTED]").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (VaultStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (VaultStore::new(Some(dir.path().to_path_buf())), dir)
    }

    fn login_secret() -> HashMap<String, String> {
        let mut s = HashMap::new();
        s.insert("identifier_type".into(), "email".into());
        s.insert("identifier".into(), "user@example.com".into());
        s.insert("password".into(), "hunter2secret".into());
        s
    }

    #[test]
    fn fernet_roundtrip() {
        let key = Fernet::generate_key();
        let f = Fernet::new(&key).unwrap();
        let blob = f.encrypt(b"hello vault");
        assert_eq!(f.decrypt(&blob).unwrap(), b"hello vault");
        // tampering breaks the HMAC
        let mut bad = blob.clone();
        bad[30] ^= 0xFF;
        assert!(f.decrypt(&bad).is_none());
        // wrong key fails
        let f2 = Fernet::new(&Fernet::generate_key()).unwrap();
        assert!(f2.decrypt(&blob).is_none());
    }

    #[test]
    fn normalize_origin_strips_default_ports() {
        assert_eq!(normalize_origin("https://github.com").unwrap(), "https://github.com");
        assert_eq!(normalize_origin("https://github.com:443").unwrap(), "https://github.com");
        assert_eq!(normalize_origin("http://localhost:8080").unwrap(), "http://localhost:8080");
        assert_eq!(normalize_origin("HTTP://Example.COM").unwrap(), "http://example.com");
        assert!(normalize_origin("github.com").is_err(), "scheme required");
        assert!(normalize_origin("").is_err());
    }

    #[test]
    fn totp_rfc6238_vector() {
        // RFC 6238 Appendix B, SHA1, 8 digits — the classic test vector.
        let seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"; // "12345678901234567890"
        assert_eq!(totp_now(&format!("{seed}|8|30|SHA1"), Some(59)), "94287082");
        assert_eq!(totp_now(&format!("{seed}|8|30|SHA1"), Some(1111111109)), "07081804");
    }

    #[test]
    fn totp_default_shape_is_six_digits() {
        let seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let code = totp_now(seed, Some(1234567));
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn otp_secret_normalization() {
        assert_eq!(normalize_otp_secret("gezd gnbv gy3t qojq").unwrap(), "GEZDGNBVGY3TQOJQ");
        assert_eq!(
            normalize_otp_secret("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ&digits=8&period=60&algorithm=SHA256").unwrap(),
            "GEZDGNBVGY3TQOJQ|8|60|SHA256"
        );
        // default parameters collapse to the bare seed
        assert_eq!(
            normalize_otp_secret("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQ").unwrap(),
            "GEZDGNBVGY3TQOJQ"
        );
        // idempotent on the canonical form
        assert_eq!(
            normalize_otp_secret("GEZDGNBVGY3TQOJQ|8|60|SHA256").unwrap(),
            "GEZDGNBVGY3TQOJQ|8|60|SHA256"
        );
        assert!(normalize_otp_secret("otpauth://hotp/x?secret=ABC").is_err());
        assert!(normalize_otp_secret("not a seed!!").is_err());
        assert!(normalize_otp_secret("").unwrap().is_empty());
    }

    #[test]
    fn add_list_remove_roundtrip() {
        let (store, _dir) = temp_store();
        let meta = store
            .add_item("login", "GitHub", &login_secret(), Some("https://github.com"))
            .unwrap();
        assert!(meta.id.starts_with("vault_"));
        assert_eq!(meta.origin.as_deref(), Some("https://github.com"));
        assert_eq!(meta.identifier.as_deref(), Some("user@example.com"));
        assert!(!meta.has_otp);

        let listed = store.list_items().unwrap();
        assert_eq!(listed.len(), 1);
        // metadata never carries the password
        let serialized = serde_json::to_string(&listed[0].to_dict()).unwrap();
        assert!(!serialized.contains("hunter2secret"));

        // server-side resolve sees it
        let secret = store.resolve_secret(&meta.id).unwrap();
        assert_eq!(secret.get("password").map(String::as_str), Some("hunter2secret"));

        assert!(store.remove_item(&meta.id).unwrap());
        assert!(!store.remove_item(&meta.id).unwrap());
        assert!(store.list_items().unwrap().is_empty());
    }

    #[test]
    fn login_requires_identifier_and_password() {
        let (store, _dir) = temp_store();
        let mut s = login_secret();
        s.remove("password");
        let err = store.add_item("login", "X", &s, Some("https://x.com")).unwrap_err();
        assert!(err.to_string().contains("identifier and password"));

        let err = store
            .add_item("login", "X", &login_secret(), None)
            .unwrap_err();
        assert!(err.to_string().contains("origin is required"));

        let err = store
            .add_item("login", "", &login_secret(), Some("https://x.com"))
            .unwrap_err();
        assert!(err.to_string().contains("label is required"));
    }

    #[test]
    fn payment_and_address_required_fields() {
        let (store, _dir) = temp_store();
        let mut card = HashMap::new();
        card.insert("card_number".into(), "4111111111111111".into());
        let err = store.add_item("payment", "Card", &card, None).unwrap_err();
        assert!(err.to_string().contains("payment items require"));

        card.insert("exp_month".into(), "12".into());
        card.insert("exp_year".into(), "2029".into());
        card.insert("cvc".into(), "123".into());
        card.insert("stray_field".into(), "dropped".into());
        let meta = store.add_item("payment", "Card", &card, None).unwrap();
        let secret = store.resolve_secret(&meta.id).unwrap();
        assert!(!secret.contains_key("stray_field"), "non-canonical fields are dropped");

        let mut addr = HashMap::new();
        addr.insert("address_line1".into(), "1 Main St".into());
        addr.insert("city".into(), "Springfield".into());
        addr.insert("postal_code".into(), "12345".into());
        addr.insert("country".into(), "US".into());
        assert!(store.add_item("address", "Home", &addr, None).is_ok());
    }

    #[test]
    fn update_item_merges_and_revalidates() {
        let (store, _dir) = temp_store();
        let meta = store
            .add_item("login", "GitHub", &login_secret(), Some("https://github.com"))
            .unwrap();
        let mut patch = HashMap::new();
        patch.insert("password".into(), "newpassword".into());
        let updated = store.update_item(&meta.id, Some("GitHub work"), None, Some(&patch)).unwrap();
        assert_eq!(updated.label, "GitHub work");
        let secret = store.resolve_secret(&meta.id).unwrap();
        assert_eq!(secret.get("password").map(String::as_str), Some("newpassword"));
        // identifier is preserved from the record
        assert_eq!(updated.identifier.as_deref(), Some("user@example.com"));
        // clearing the password is rejected
        let mut bad = HashMap::new();
        bad.insert("password".into(), String::new());
        assert!(store.update_item(&meta.id, None, None, Some(&bad)).is_err());
    }

    #[test]
    fn vault_file_is_encrypted_at_rest() {
        let (store, dir) = temp_store();
        store
            .add_item("login", "GitHub", &login_secret(), Some("https://github.com"))
            .unwrap();
        let blob = fs::read(dir.path().join("vault.json.enc")).unwrap();
        assert!(!blob.windows(13).any(|w| w == b"hunter2secret"));
        assert_eq!(blob[0], 0x80, "Fernet v0x80 prefix");
    }

    #[test]
    fn scrub_secret_strips_values() {
        let mut secret = HashMap::new();
        secret.insert("password".into(), "hunter2secret".into());
        let out = scrub_secret_from_text("login failed for password=hunter2secret", &secret);
        assert!(!out.contains("hunter2secret"));
        let out2 = scrub_secret_from_text("error: password=hunter2secret", &secret);
        assert!(!out2.contains("hunter2secret"));
    }

    #[test]
    fn base32_decode_known_vector() {
        assert_eq!(base32_decode("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap(), b"12345678901234567890");
        // Trailing partial groups drop leftover bits (RFC 4648: GEZDG= -> "123")
        assert_eq!(base32_decode("GEZDG").unwrap(), b"123");
        assert_eq!(base32_decode("GEZDGNBV").unwrap(), b"12345");
    }
}
