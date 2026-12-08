//! Client-direct voice configuration (hermes `speech/voice/client_config.py`
//! parity): resolve the active profile's STT/TTS provider config so the
//! desktop can skip the audio relay hop — mic audio goes straight to the
//! STT provider and reply text is synthesized client-side; the
//! desktop↔gateway link carries only text.
//!
//! Wire shapes the desktop knows how to speak (anything else → relay):
//!   openai-multipart : POST {base_url}/audio/transcriptions (multipart, Bearer)
//!   xai-stt          : POST {base_url}/stt (multipart, Bearer, model, format=true)
//!   elevenlabs-stt   : POST {base_url}/speech-to-text (multipart, xi-api-key)
//!   openai-speech    : POST {base_url}/audio/speech (JSON, Bearer) → audio bytes
//!   elevenlabs-tts   : POST {base_url}/text-to-speech/{voice_id} (JSON, xi-api-key)
//!
//! Trust boundary: same as every REST route — the caller is an authenticated
//! client that can already drive the agent. Keys ride the response body and
//! are held in client memory only, never persisted client-side. Relay is the
//! floor, never an error: server-host-only providers and resolution failures
//! answer `{"mode": "relay"}` and the desktop keeps the /api/audio/* relay
//! endpoints. Gate: `voice.client_direct` (default true).

use serde_json::{json, Value};

/// Hermes `voice.client_direct` (default true). ulnclaw's config has no
/// `[voice]` table yet, so the gate defaults to enabled — same verdict the
/// hermes resolver gives an absent config key.
fn client_direct_enabled() -> bool {
    true
}

/// Relay verdict telling the client WHY, without secrets.
fn relay(reason: &str) -> Value {
    json!({ "mode": "relay", "reason": reason })
}

fn direct(wire: &str, provider: &str, base_url: &str, api_key: &str, model: Option<&str>, extra: Value) -> Value {
    let mut out = json!({
        "mode": "direct",
        "wire": wire,
        "provider": provider,
        "base_url": base_url,
        "api_key": api_key,
        "model": model,
    });
    if let (Value::Object(out_map), Value::Object(extra_map)) = (&mut out, extra) {
        for (key, value) in extra_map {
            out_map.insert(key, value);
        }
    }
    out
}

/// Hermes `tts.streaming.min_len` default — the shortest first sentence
/// (chars) the client-direct cutter speaks on its own.
const STREAMING_MIN_LEN: u64 = 18;

/// Whisper-silence hallucination contract the relay path applies, shipped to
/// the client so a client-direct transcription agrees with a relayed one
/// instead of submitting "thank you" on silence as a real turn.
fn stt_hallucination_filter() -> Value {
    json!({
        "phrases": WHISPER_HALLUCINATIONS.to_vec(),
        "repeat_regex": "^(?:thank you|thanks|bye|you|ok|okay|the end|[.,!\\s])+$",
    })
}

/// The transcript strings whisper emits on silence (hermes
/// `speech.voice_mode_transcript.WHISPER_HALLUCINATIONS`).
pub const WHISPER_HALLUCINATIONS: &[&str] = &[
    "Thank you.",
    "Thanks for watching!",
    "Thank you for watching!",
    "Bye bye.",
    "You",
    "OK.",
    "Okay.",
    "The end.",
    "Subscribe!",
];

/// `GET /api/audio/voice-config` — the client-direct resolver for both
/// directions of the CURRENT profile scope.
pub async fn resolve_client_voice_config() -> Value {
    if !client_direct_enabled() {
        return json!({
            "stt": relay("voice.client_direct disabled"),
            "tts": relay("voice.client_direct disabled"),
        });
    }
    let config = crate::config::UlncLawConfig::load(None).unwrap_or_default();
    let mut stt = resolve_stt_client_config(&config.stt);
    // Live dictation always goes through the host's transcribe-stream socket
    // (keys stay server-side), independent of client_direct; the verdict
    // above remains the blob fallback.
    if let Some(obj) = stt.as_object_mut() {
        obj.insert(
            "streaming".into(),
            json!(streaming_available(&config.stt)),
        );
    }
    let tts = resolve_tts_client_config(&config.tts);
    json!({ "stt": stt, "tts": tts })
}

fn streaming_available(stt: &crate::stt::SttConfig) -> bool {
    // hermes `speech.transcription.streaming.streaming_available`: a live
    // STT session exists only for providers with a streaming wire. The
    // static binary has no embedded whisper runtime; the command escape
    // hatches run whole-blob and are not streaming.
    matches!(
        stt.provider.trim().to_lowercase().as_str(),
        "openai" | "groq" | "mistral"
    )
}

/// STT resolution chain (hermes `_resolve_stt_client_config`).
fn resolve_stt_client_config(stt: &crate::stt::SttConfig) -> Value {
    if !stt.enabled {
        return relay("stt disabled");
    }
    let provider = stt.provider.trim().to_lowercase();
    let language = crate::stt::resolve_language(&stt.language, &per_provider_language(stt, &provider));
    let timeout_s = 60.0_f64;
    let hallucination = stt_hallucination_filter();

    match provider.as_str() {
        "groq" => {
            let Some(api_key) = crate::config::get_env_value("GROQ_API_KEY") else {
                return relay("no credentials");
            };
            let model = stt_model(stt, &provider);
            direct("openai-multipart", "groq", "https://api.groq.com/openai/v1", &api_key, model.as_deref(), json!({
                "language": language,
                "timeout_s": timeout_s,
                "hallucination_filter": hallucination,
            }))
        }
        "openai" => {
            let Some(api_key) = crate::config::get_env_value("OPENAI_API_KEY") else {
                return relay("no credentials");
            };
            let base = crate::config::get_env_value("OPENAI_BASE_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".into());
            let model = stt_model(stt, &provider);
            direct("openai-multipart", "openai", base.trim_end_matches('/'), &api_key, model.as_deref(), json!({
                "language": language,
                "timeout_s": timeout_s,
                "hallucination_filter": hallucination,
            }))
        }
        "mistral" => {
            let Some(api_key) = crate::config::get_env_value("MISTRAL_API_KEY") else {
                return relay("no credentials");
            };
            let model = stt_model(stt, &provider);
            direct("openai-multipart", "mistral", "https://api.mistral.ai/v1", &api_key, model.as_deref(), json!({
                "language": language,
                "timeout_s": timeout_s,
                "hallucination_filter": hallucination,
            }))
        }
        "xai" => {
            // API key only: an xAI OAuth bearer refreshes server-side
            // mid-session and would strand the client on the first 401.
            let Some(api_key) = crate::config::get_env_value("XAI_API_KEY") else {
                return relay("xai oauth (server-managed) or no credentials");
            };
            let base = crate::config::get_env_value("XAI_STT_BASE_URL")
                .unwrap_or_else(|| "https://api.x.ai/v1".into());
            let model = normalize_xai_stt_model(stt_model(stt, &provider));
            direct("xai-stt", "xai", base.trim_end_matches('/'), &api_key, Some(&model), json!({
                "language": language,
                "timeout_s": timeout_s,
                "hallucination_filter": hallucination,
            }))
        }
        "elevenlabs" => {
            let Some(api_key) = crate::config::get_env_value("ELEVENLABS_API_KEY") else {
                return relay("no credentials");
            };
            let base = crate::config::get_env_value("ELEVENLABS_STT_BASE_URL")
                .unwrap_or_else(|| "https://api.elevenlabs.io/v1".into());
            direct("elevenlabs-stt", "elevenlabs", base.trim_end_matches('/'), &api_key, Some(&stt.elevenlabs.model_id), json!({
                "language": language,
                "timeout_s": timeout_s,
                "hallucination_filter": hallucination,
            }))
        }
        "deepinfra" => {
            let Some(api_key) = crate::config::get_env_value("DEEPINFRA_API_KEY") else {
                return relay("no credentials");
            };
            let Some(model) = deepinfra_stt_model(stt) else {
                return relay("no deepinfra stt model");
            };
            direct("openai-multipart", "deepinfra", "https://api.deepinfra.com/v1/openai", &api_key, Some(&model), json!({
                "language": language,
                "timeout_s": timeout_s,
                "hallucination_filter": hallucination,
            }))
        }
        other => relay(&format!("provider {other:?} has no client wire")),
    }
}

/// Per-provider language override (hermes `_resolve_stt_language` with
/// provider-specific extra keys).
fn per_provider_language(stt: &crate::stt::SttConfig, provider: &str) -> String {
    match provider {
        "groq" => stt.groq.language.clone(),
        "openai" => stt.openai.language.clone(),
        "mistral" => stt.mistral.language.clone(),
        "xai" => stt.xai.language.clone(),
        _ => String::new(),
    }
}

fn stt_model<'a>(stt: &'a crate::stt::SttConfig, provider: &str) -> Option<&'a str> {
    match provider {
        "groq" => Some(stt.groq.model.as_str()),
        "openai" => Some(stt.openai.model.as_str()),
        "mistral" => Some(stt.mistral.model.as_str()),
        "xai" => Some(stt.xai.model.as_str()),
        "elevenlabs" => Some(stt.elevenlabs.model_id.as_str()),
        _ => None,
    }
}

fn deepinfra_stt_model(stt: &crate::stt::SttConfig) -> Option<String> {
    let configured = stt.deepinfra.model.trim();
    if configured.is_empty() {
        Some("openai/whisper-large-v3".into())
    } else {
        Some(configured.to_string())
    }
}

fn normalize_xai_stt_model(model: Option<&str>) -> String {
    let model = model.unwrap_or_default().trim();
    if model.is_empty() {
        return "whisper-1".into();
    }
    model.to_string()
}

/// TTS resolution chain (hermes `_resolve_tts_client_config`).
fn resolve_tts_client_config(tts: &crate::tts::TtsConfig) -> Value {
    match tts.provider.trim().to_lowercase().as_str() {
        "openai" => {
            let Some(api_key) = crate::config::get_env_value("OPENAI_API_KEY") else {
                return relay("no credentials");
            };
            let base = crate::config::get_env_value("OPENAI_BASE_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".into());
            direct("openai-speech", "openai", base.trim_end_matches('/'), &api_key, Some(&tts.openai.model), json!({
                "voice": tts.openai.voice,
                "speed": 1.0,
                "extra_body": {},
                "min_len": STREAMING_MIN_LEN,
            }))
        }
        "elevenlabs" => {
            let Some(api_key) = crate::config::get_env_value("ELEVENLABS_API_KEY") else {
                return relay("no credentials");
            };
            direct("elevenlabs-tts", "elevenlabs", "https://api.elevenlabs.io/v1", &api_key, Some(&tts.elevenlabs.model_id), json!({
                "voice": tts.elevenlabs.voice_id,
                "speed": Value::Null,
                "min_len": STREAMING_MIN_LEN,
            }))
        }
        "deepinfra" => {
            let Some(api_key) = crate::config::get_env_value("DEEPINFRA_API_KEY") else {
                return relay("no credentials");
            };
            direct("openai-speech", "deepinfra", "https://api.deepinfra.com/v1/openai", &api_key, Some("hexgrad/Kokoro-82M"), json!({
                "voice": "af_bella",
                "speed": Value::Null,
                "min_len": STREAMING_MIN_LEN,
            }))
        }
        other => relay(&format!("provider {other:?} has no client wire")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_shape_carries_reason() {
        let value = relay("no credentials");
        assert_eq!(value["mode"], "relay");
        assert_eq!(value["reason"], "no credentials");
    }

    #[test]
    fn hallucination_filter_matches_hermes_contract() {
        let filter = stt_hallucination_filter();
        let phrases = filter["phrases"].as_array().expect("phrases array");
        assert!(phrases.iter().any(|p| p == "Thank you."));
        assert_eq!(
            filter["repeat_regex"].as_str().unwrap(),
            "^(?:thank you|thanks|bye|you|ok|okay|the end|[.,!\\s])+$"
        );
    }

    #[test]
    fn direct_shape_carries_wire_and_credentials() {
        let value = direct(
            "openai-multipart",
            "openai",
            "https://api.openai.com/v1",
            "sk-test",
            Some("whisper-1"),
            json!({ "language": Option::<String>::None, "timeout_s": 60.0 }),
        );
        assert_eq!(value["mode"], "direct");
        assert_eq!(value["wire"], "openai-multipart");
        assert_eq!(value["base_url"], "https://api.openai.com/v1");
        assert_eq!(value["api_key"], "sk-test");
        assert_eq!(value["model"], "whisper-1");
        assert_eq!(value["timeout_s"], 60.0);
    }

    #[tokio::test]
    async fn stt_disabled_relays() {
        // hermes: stt.enabled=false → stt relay regardless of provider.
        let config = crate::config::UlncLawConfig::default();
        let mut stt = config.stt.clone();
        stt.enabled = false;
        let value = resolve_stt_client_config(&stt);
        assert_eq!(value["mode"], "relay");
        assert_eq!(value["reason"], "stt disabled");
    }

    #[tokio::test]
    async fn unknown_provider_relays() {
        let config = crate::config::UlncLawConfig::default();
        let mut stt = config.stt.clone();
        stt.provider = "kittentts".into();
        let value = resolve_stt_client_config(&stt);
        assert_eq!(value["mode"], "relay");
        let reason = value["reason"].as_str().unwrap();
        assert!(reason.contains("no client wire"), "reason: {reason}");
    }

    #[tokio::test]
    async fn tts_edge_relays() {
        // edge is server-host-only: the desktop keeps the relay endpoints.
        let config = crate::config::UlncLawConfig::default();
        let mut tts = config.tts.clone();
        tts.provider = "edge".into();
        let value = resolve_tts_client_config(&tts);
        assert_eq!(value["mode"], "relay");
    }

    #[tokio::test]
    async fn streaming_flag_tracks_provider() {
        let mut stt = crate::stt::SttConfig::default();
        stt.provider = "openai".into();
        assert!(streaming_available(&stt));
        stt.provider = "edge".into();
        assert!(!streaming_available(&stt));
    }
}
