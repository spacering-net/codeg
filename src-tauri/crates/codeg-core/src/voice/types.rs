//! The voice feature's settings, states and errors, as the page sees them.
//! Mirrored field by field in `src/lib/voice/types.ts`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::models::AssistantAgentConfig;

pub use codeg_protocol::speech::SAMPLE_RATE;

/// Global event: a model's download moved. Payload: the [`VoiceModel`].
pub const VOICE_MODEL_EVENT: &str = "voice://model";

/// Global event: the settings were saved. Payload: none (`null`); read them
/// again.
pub const VOICE_SETTINGS_EVENT: &str = "voice://settings";

/// The most audio one piece may carry: 5 seconds.
pub const MAX_CHUNK_SAMPLES: usize = 5 * SAMPLE_RATE;

/// The longest recording: 10 minutes, and a little for the tail.
pub const MAX_RECORDING_SAMPLES: usize = (10 * 60 + 5) * SAMPLE_RATE;

// ── settings ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEngineKind {
    Local,
    Cloud,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VoiceSettings {
    /// Off: no microphone buttons at all. The rest is kept as it was.
    pub enabled: bool,
    /// `None`: never chosen. The buttons show, and the first press asks.
    pub engine: Option<VoiceEngineKind>,
    pub local: LocalSettings,
    pub cloud: CloudSettings,
    /// Lowercase ISO 639-1 (`zh`, `en`), plus `yue`; `None`: automatic.
    pub language: Option<String>,
    /// Drop "um", "呃" and the like.
    pub remove_fillers: bool,
    /// Words to spell right.
    pub terms: Vec<VoiceTerm>,
    pub polish: PolishSettings,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: None,
            local: LocalSettings::default(),
            cloud: CloudSettings::default(),
            language: None,
            remove_fillers: true,
            terms: settings_default_terms(),
            polish: PolishSettings::default(),
        }
    }
}

impl VoiceSettings {
    /// What recognizes now: nothing while voice input is off.
    pub fn active_engine(&self) -> Option<VoiceEngineKind> {
        self.engine.filter(|_| self.enabled)
    }
}

/// The terms a fresh install starts with: words of the trade that
/// recognizers get wrong.
fn settings_default_terms() -> Vec<VoiceTerm> {
    [
        ("Codeg", &[][..]),
        ("worktree", &["work tree", "word tree"][..]),
        ("pnpm", &["p n p m"][..]),
        ("TypeScript", &[][..]),
        ("JSON", &["jason"][..]),
        ("SQLite", &["sequel lite", "sql light"][..]),
        ("WebSocket", &[][..]),
        ("Tauri", &["towery", "tory"][..]),
        ("clippy", &[][..]),
        ("rebase", &["re base"][..]),
    ]
    .into_iter()
    .map(|(word, heard)| VoiceTerm {
        word: word.to_string(),
        heard: heard.iter().map(|h| h.to_string()).collect(),
    })
    .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalSettings {
    /// A [`crate::voice::models`] catalog id; `None`: none chosen yet.
    pub model_id: Option<String>,
    /// Use the graphics card where there is one.
    pub gpu: bool,
    /// Let the model go after this many idle minutes; 0 keeps it.
    pub idle_minutes: u32,
}

impl Default for LocalSettings {
    fn default() -> Self {
        Self {
            model_id: None,
            gpu: true,
            idle_minutes: 15,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CloudSettings {
    /// The model provider whose OpenAI address and key are used.
    pub provider_id: Option<i32>,
    /// The transcription model, e.g. `gpt-4o-mini-transcribe`.
    pub model: String,
}

/// A word and how it has been misheard, e.g. `worktree` / `word tree`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VoiceTerm {
    pub word: String,
    pub heard: Vec<String>,
}

pub const MAX_TERMS: usize = 100;
pub const MAX_TERM_CHARS: usize = 50;
pub const MAX_TERM_HEARD: usize = 8;

/// The optional rewrite by an agent (`codeg_work::voice_polish`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PolishSettings {
    pub enabled: bool,
    /// The agent and model that do it. One that no longer reads (its agent is
    /// gone) reads back as `None`, and nothing is polished.
    #[serde(deserialize_with = "lenient_agent_config")]
    pub agent: Option<AssistantAgentConfig>,
    /// The user's own additions to the rules.
    pub instructions: String,
    /// The agent the user agreed to send their words through, as an
    /// [`AgentPick`](crate::models::AgentPick) reads: its wire name for by the
    /// rules, whichever of its sources they pick. Another agent, or a source
    /// fixed for it, needs a new yes.
    pub consented_agent: Option<String>,
}

fn lenient_agent_config<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AssistantAgentConfig>, D::Error> {
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|value| serde_json::from_value(value).ok()))
}

// ── status ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceStatus {
    pub engine: Option<VoiceEngineKind>,
    /// A recording made now would be recognized.
    pub ready: bool,
    /// Why not, when `ready` is false.
    pub problem: Option<VoiceErrorCode>,
    /// This installation carries the engine program.
    pub engine_installed: bool,
    /// This machine is expected to run models on a graphics card. Known for
    /// certain only once a model was loaded (`loaded`).
    pub gpu_expected: bool,
    pub loaded: Option<LoadedModel>,
    pub models: Vec<VoiceModel>,
    pub cloud: Option<CloudStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedModel {
    pub model_id: String,
    /// As the engine names it: `cpu`, `metal`, `vulkan`.
    pub backend: String,
    pub version: String,
    pub load_ms: u64,
}

/// Where the cloud engine sends audio, for the page to say so.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudStatus {
    pub provider_name: String,
    /// Host of the address, without credentials.
    pub host: String,
    pub model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    Absent,
    Downloading,
    /// All bytes are here and their checksum is being worked out.
    Verifying,
    Ready,
    /// The last download ended in `error`; what came stays for the next try.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModel {
    pub id: String,
    pub name: String,
    /// Bytes to download in all.
    pub size: u64,
    /// ISO 639-1 codes (and `yue`) to offer for it.
    pub languages: Vec<String>,
    /// Takes the user's terms while recognizing.
    pub hotwords: bool,
    pub license: String,
    pub source_url: String,
    pub state: ModelState,
    /// Bytes on disk so far.
    pub received: u64,
    pub error: Option<VoiceErrorCode>,
}

// ── recordings ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartParams {
    /// Random, one per page. A new recording of the same page ends the one it
    /// left open; one being recognized goes on.
    pub client_id: String,
    /// Overrides the settings' language for this recording.
    #[serde(default)]
    pub language: Option<String>,
    /// More words to prefer, e.g. the project's name. Never rewritten to.
    #[serde(default)]
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartResult {
    pub session_id: String,
    /// `append` will answer with what was heard so far.
    pub live: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendParams {
    pub session_id: String,
    /// The first sample's place in the recording.
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendResult {
    /// The next sample wanted. Less than what was sent: a piece is missing,
    /// send from here.
    pub expected_offset: u64,
    pub partial: Option<PartialText>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialText {
    /// Settled; only ever grows.
    pub stable: String,
    /// May still change.
    pub tail: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishParams {
    pub session_id: String,
    /// How long the recording is. Refused with
    /// [`VoiceErrorCode::AudioIncomplete`] when less has arrived.
    pub total_samples: u64,
}

/// What was said, as the recognizer wrote it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub text: String,
    /// What the recognizer heard, else what it was told to expect.
    pub language: Option<String>,
    /// The recognizer gave up on a part of it: words may be missing.
    pub cut_short: bool,
}

// ── errors ──────────────────────────────────────────────────────────────────

/// Everything that can go wrong, for the page to word. On the wire the code
/// is the `i18n_key` of the command error, `voice.<code>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceErrorCode {
    /// No engine chosen, no model chosen, or no cloud provider and model.
    NotConfigured,
    /// This installation has no engine program.
    EngineMissing,
    /// The chosen model is not downloaded.
    ModelMissing,
    /// The model is being used; it cannot be deleted now.
    ModelInUse,
    OutOfMemory,
    /// The engine process ended or could not load the model.
    EngineFailed,
    TimedOut,
    /// The recording is unknown here, e.g. after a server restart. Start
    /// again with the audio at hand.
    SessionGone,
    /// `finish` came before all the audio.
    AudioIncomplete,
    AudioTooLong,
    /// The cloud refused the key (401).
    Unauthorized,
    /// Out of quota, or not allowed (402, 403).
    Forbidden,
    /// No such address or model (404).
    CloudNotFound,
    RateLimited,
    /// The cloud took the audio for too large (413).
    AudioTooLarge,
    /// The cloud refused the request (400 and other answers).
    CloudRejected,
    Network,
    DiskFull,
    ChecksumMismatch,
    Cancelled,
    /// Polishing: no agent chosen or agreed to.
    PolishNotConfigured,
    PolishFailed,
    /// Anything else, e.g. a file that cannot be written.
    Internal,
}

impl VoiceErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::EngineMissing => "engine_missing",
            Self::ModelMissing => "model_missing",
            Self::ModelInUse => "model_in_use",
            Self::OutOfMemory => "out_of_memory",
            Self::EngineFailed => "engine_failed",
            Self::TimedOut => "timed_out",
            Self::SessionGone => "session_gone",
            Self::AudioIncomplete => "audio_incomplete",
            Self::AudioTooLong => "audio_too_long",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::CloudNotFound => "cloud_not_found",
            Self::RateLimited => "rate_limited",
            Self::AudioTooLarge => "audio_too_large",
            Self::CloudRejected => "cloud_rejected",
            Self::Network => "network",
            Self::DiskFull => "disk_full",
            Self::ChecksumMismatch => "checksum_mismatch",
            Self::Cancelled => "cancelled",
            Self::PolishNotConfigured => "polish_not_configured",
            Self::PolishFailed => "polish_failed",
            Self::Internal => "internal",
        }
    }

    fn app_code(self) -> AppErrorCode {
        match self {
            Self::NotConfigured | Self::PolishNotConfigured => AppErrorCode::ConfigurationMissing,
            Self::EngineMissing | Self::ModelMissing => AppErrorCode::DependencyMissing,
            Self::SessionGone => AppErrorCode::NotFound,
            Self::ModelInUse => AppErrorCode::AlreadyExists,
            Self::AudioIncomplete | Self::AudioTooLong => AppErrorCode::InvalidInput,
            Self::DiskFull | Self::ChecksumMismatch => AppErrorCode::IoError,
            Self::Network | Self::RateLimited => AppErrorCode::NetworkError,
            // Not `AuthenticationFailed`: that is the page's own sign-in.
            Self::OutOfMemory
            | Self::EngineFailed
            | Self::TimedOut
            | Self::Unauthorized
            | Self::Forbidden
            | Self::CloudNotFound
            | Self::AudioTooLarge
            | Self::CloudRejected
            | Self::Cancelled
            | Self::PolishFailed
            | Self::Internal => AppErrorCode::TaskExecutionFailed,
        }
    }
}

/// `message` is English, for the log and as a fallback. It never holds audio,
/// recognized text or a key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct VoiceError {
    pub code: VoiceErrorCode,
    pub message: String,
}

impl VoiceError {
    pub fn new(code: VoiceErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<VoiceError> for AppCommandError {
    fn from(e: VoiceError) -> Self {
        AppCommandError::new(e.code.app_code(), e.message)
            .with_i18n(format!("voice.{}", e.code.as_str()), BTreeMap::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_errors_key_is_its_wire_name() {
        for code in [VoiceErrorCode::SessionGone, VoiceErrorCode::CloudNotFound] {
            let wire = serde_json::to_value(code).unwrap();
            assert_eq!(wire, code.as_str());
            let error = AppCommandError::from(VoiceError::new(code, "x"));
            assert_eq!(error.i18n_key, Some(format!("voice.{}", code.as_str())));
        }
    }

    #[test]
    fn settings_read_back_from_nothing_and_from_a_lost_agent() {
        let empty: VoiceSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, VoiceSettings::default());
        assert!(empty.enabled && empty.remove_fillers && empty.engine.is_none());
        let lost: VoiceSettings = serde_json::from_str(
            r#"{"engine":"local","polish":{"enabled":true,"agent":{"agent_type":"nope"}}}"#,
        )
        .unwrap();
        assert_eq!(lost.engine, Some(VoiceEngineKind::Local));
        assert!(lost.polish.enabled && lost.polish.agent.is_none());
    }
}
