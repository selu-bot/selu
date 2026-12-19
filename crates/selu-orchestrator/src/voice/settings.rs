//! Which voice service this Selu uses, if any.
//!
//! One setting for the whole Selu, chosen by its administrator beside the
//! main and image models. The key is the one already stored for the model
//! provider of the same name (`llm_providers`); nothing new is asked for.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

/// The kind of voice conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// No voice service: the phone recognises and speaks by itself.
    Off,
    /// A realtime speech model listens, speaks and thinks.
    SpeechToSpeech,
    /// A voice model listens and speaks; the Selu's own turn thinks.
    VoiceFront,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SpeechToSpeech => "speech_to_speech",
            Self::VoiceFront => "voice_front",
        }
    }

    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "off" => Some(Self::Off),
            "speech_to_speech" => Some(Self::SpeechToSpeech),
            "voice_front" => Some(Self::VoiceFront),
            _ => None,
        }
    }
}

pub const OPENAI: &str = "openai";
pub const BEDROCK: &str = "bedrock";

/// What is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceSettings {
    pub kind: Kind,
    pub provider_id: String,
    pub model_id: String,
    /// The voice a Selu speaks with unless its person chose another.
    pub voice: String,
    /// The model that thinks in a voice-front conversation. Both empty:
    /// the main model.
    pub thinking_provider_id: String,
    pub thinking_model_id: String,
    /// A conversation ends after this many seconds in which nobody spoke.
    pub silence_seconds: i64,
}

pub const MIN_SILENCE: i64 = 10;
pub const MAX_SILENCE: i64 = 600;

/// A voice a service offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceChoice {
    pub id: &'static str,
    /// Languages it was made for; empty means it speaks all the service does.
    pub languages: &'static [&'static str],
}

/// One combination of kind and provider that can be chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offering {
    pub kind: Kind,
    pub provider_id: &'static str,
    /// Known model ids, the recommended one first. Another id may be
    /// typed in: these services change theirs often.
    pub models: &'static [&'static str],
    pub voices: Vec<VoiceChoice>,
    pub default_voice: &'static str,
}

fn voices(all: &[&'static str], german: &[&'static str]) -> Vec<VoiceChoice> {
    german
        .iter()
        .map(|id| VoiceChoice {
            id,
            languages: &["de"],
        })
        .chain(
            all.iter()
                .filter(|id| !german.contains(id))
                .map(|id| VoiceChoice { id, languages: &[] }),
        )
        .collect()
}

/// What can be chosen, as read in the providers' documentation on
/// 2026-12-19.
pub fn offerings() -> Vec<Offering> {
    vec![
        Offering {
            kind: Kind::SpeechToSpeech,
            provider_id: OPENAI,
            models: &[
                "gpt-realtime-2.1",
                "gpt-realtime-2.1-mini",
                "gpt-realtime-1.5",
            ],
            voices: voices(
                &[
                    "marin", "cedar", "alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer",
                    "verse",
                ],
                &[],
            ),
            default_voice: "marin",
        },
        Offering {
            kind: Kind::SpeechToSpeech,
            provider_id: BEDROCK,
            models: &["amazon.nova-2-5-sonic", "amazon.nova-2-sonic-v1:0"],
            // German voices first, then the two that speak every language
            // the model does (tiffany, matthew), then the rest.
            voices: voices(
                &[
                    "tiffany", "matthew", "amy", "olivia", "kiara", "arjun", "ambre", "florian",
                    "beatrice", "lorenzo", "lupe", "carlos", "carolina", "leo",
                ],
                &["tina", "lennart"],
            ),
            default_voice: "tiffany",
        },
        Offering {
            kind: Kind::VoiceFront,
            provider_id: OPENAI,
            models: &["gpt-live-1.2", "gpt-live-1.1"],
            voices: voices(
                &[
                    "marin",
                    "cedar",
                    "alloy",
                    "ash",
                    "ballad",
                    "coral",
                    "echo",
                    "sage",
                    "shimmer",
                    "verse",
                    "aabha",
                    "bailin",
                    "beacon",
                    "bossa",
                    "brise",
                    "calandria",
                    "cinder",
                    "compas",
                    "delta",
                    "destello",
                    "gleam",
                    "halo",
                    "harema",
                    "hornero",
                    "lino",
                    "luciernaga",
                    "meridian",
                    "nader",
                    "nira",
                    "noeul",
                    "orkun",
                    "pearl",
                    "quartz",
                    "ripple",
                    "sandeul",
                    "senda",
                    "shida",
                    "sillage",
                    "stone",
                    "tanyang",
                    "tempo",
                    "vesper",
                    "willow",
                    "yaz",
                    "yomna",
                ],
                &["nuri", "juni", "flitz"],
            ),
            default_voice: "marin",
        },
    ]
}

pub fn offering(kind: Kind, provider_id: &str) -> Option<Offering> {
    offerings()
        .into_iter()
        .find(|offering| offering.kind == kind && offering.provider_id == provider_id)
}

pub async fn load(db: &SqlitePool) -> Result<VoiceSettings> {
    let row = sqlx::query!(
        "SELECT kind, provider_id, model_id, voice, thinking_provider_id, thinking_model_id,
                silence_seconds
         FROM voice_settings WHERE id = 'global'"
    )
    .fetch_optional(db)
    .await
    .context("read the voice settings")?;
    Ok(match row {
        Some(row) => VoiceSettings {
            kind: Kind::parse(&row.kind).unwrap_or(Kind::Off),
            provider_id: row.provider_id,
            model_id: row.model_id,
            voice: row.voice,
            thinking_provider_id: row.thinking_provider_id,
            thinking_model_id: row.thinking_model_id,
            silence_seconds: row.silence_seconds.clamp(MIN_SILENCE, MAX_SILENCE),
        },
        None => VoiceSettings {
            kind: Kind::Off,
            provider_id: String::new(),
            model_id: String::new(),
            voice: String::new(),
            thinking_provider_id: String::new(),
            thinking_model_id: String::new(),
            silence_seconds: 60,
        },
    })
}

/// What an administrator sends to change the setting.
#[derive(Debug, Clone, Deserialize)]
pub struct VoiceSettingsInput {
    pub kind: Kind,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub voice: String,
    #[serde(default)]
    pub thinking_provider_id: String,
    #[serde(default)]
    pub thinking_model_id: String,
    pub silence_seconds: Option<i64>,
}

/// Why a setting was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// This provider has no voice of this kind.
    NotOffered,
    /// The provider has no key yet (under the model providers).
    ProviderNotSetUp,
    /// The thinking model needs both a provider and a model, or neither.
    ThinkingModelHalfSet,
    Invalid,
}

fn plain(value: &str) -> bool {
    value.len() <= 120 && !value.chars().any(char::is_control)
}

/// Whether the provider is set up under the model providers with a key.
pub async fn provider_ready(db: &SqlitePool, provider_id: &str) -> Result<bool> {
    let ready: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM llm_providers
         WHERE id = ? AND active = 1 AND COALESCE(api_key_encrypted, '') != ''",
    )
    .bind(provider_id)
    .fetch_optional(db)
    .await
    .context("look for the voice provider's key")?;
    Ok(ready.is_some())
}

pub async fn save(
    db: &SqlitePool,
    input: VoiceSettingsInput,
) -> Result<Result<VoiceSettings, Refused>> {
    let provider_id = input.provider_id.trim().to_string();
    let mut model_id = input.model_id.trim().to_string();
    let mut voice = input.voice.trim().to_string();
    let thinking_provider_id = input.thinking_provider_id.trim().to_string();
    let thinking_model_id = input.thinking_model_id.trim().to_string();
    if ![
        &provider_id,
        &model_id,
        &voice,
        &thinking_provider_id,
        &thinking_model_id,
    ]
    .iter()
    .all(|value| plain(value))
    {
        return Ok(Err(Refused::Invalid));
    }
    if thinking_provider_id.is_empty() != thinking_model_id.is_empty() {
        return Ok(Err(Refused::ThinkingModelHalfSet));
    }
    if input.kind != Kind::Off {
        let Some(offering) = offering(input.kind, &provider_id) else {
            return Ok(Err(Refused::NotOffered));
        };
        if !provider_ready(db, &provider_id).await? {
            return Ok(Err(Refused::ProviderNotSetUp));
        }
        if model_id.is_empty() {
            model_id = offering.models[0].to_string();
        }
        if voice.is_empty() {
            voice = offering.default_voice.to_string();
        }
    }
    let silence_seconds = input
        .silence_seconds
        .unwrap_or(60)
        .clamp(MIN_SILENCE, MAX_SILENCE);
    let kind = input.kind.as_str();
    sqlx::query!(
        "INSERT INTO voice_settings
            (id, kind, provider_id, model_id, voice, thinking_provider_id, thinking_model_id,
             silence_seconds, updated_at)
         VALUES ('global', ?, ?, ?, ?, ?, ?, ?, datetime('now'))
         ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, provider_id = excluded.provider_id,
            model_id = excluded.model_id, voice = excluded.voice,
            thinking_provider_id = excluded.thinking_provider_id,
            thinking_model_id = excluded.thinking_model_id,
            silence_seconds = excluded.silence_seconds, updated_at = excluded.updated_at",
        kind,
        provider_id,
        model_id,
        voice,
        thinking_provider_id,
        thinking_model_id,
        silence_seconds
    )
    .execute(db)
    .await
    .context("save the voice settings")?;
    Ok(Ok(load(db).await?))
}

/// How a person's voice conversations are held right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mode {
    /// `speech_to_speech`, `voice_front`, or `on_device`: no voice service
    /// is set up (or its key is gone), so the device recognises and speaks
    /// by itself and sends what was said as an ordinary message.
    pub mode: &'static str,
    /// Why it is `on_device`, when it is: `not_set_up` or
    /// `provider_not_ready`.
    pub reason: Option<&'static str>,
    /// The voice this person's Selu speaks with, when a service is used.
    pub voice: Option<String>,
    pub silence_seconds: i64,
}

pub const ON_DEVICE: &str = "on_device";

/// The voice this person's Selu speaks with: the one they chose for it
/// (`voice.server_voice` of their Selu), or the Selu-wide one.
pub async fn voice_of(db: &SqlitePool, user_id: &str, settings: &VoiceSettings) -> String {
    let persona = crate::persona::load_or_default(db, user_id).await;
    let chosen = serde_json::from_str::<serde_json::Value>(&persona.voice_json)
        .ok()
        .and_then(|voice| voice.get("server_voice")?.as_str().map(str::to_string))
        .filter(|voice| !voice.trim().is_empty() && plain(voice));
    let offered = offering(settings.kind, &settings.provider_id);
    match (chosen, offered) {
        // A voice the service in use does not have is not asked for.
        (Some(voice), Some(offering)) if offering.voices.iter().any(|v| v.id == voice) => voice,
        _ => settings.voice.clone(),
    }
}

pub async fn mode_for(db: &SqlitePool, user_id: &str) -> Result<Mode> {
    let settings = load(db).await?;
    let on_device = |reason| Mode {
        mode: ON_DEVICE,
        reason: Some(reason),
        voice: None,
        silence_seconds: settings.silence_seconds,
    };
    if settings.kind == Kind::Off {
        return Ok(on_device("not_set_up"));
    }
    if !provider_ready(db, &settings.provider_id).await? {
        return Ok(on_device("provider_not_ready"));
    }
    Ok(Mode {
        mode: settings.kind.as_str(),
        reason: None,
        voice: Some(voice_of(db, user_id, &settings).await),
        silence_seconds: settings.silence_seconds,
    })
}
