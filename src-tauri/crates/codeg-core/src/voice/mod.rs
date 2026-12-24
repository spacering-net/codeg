//! Voice input: turning what somebody says into text for a composer.
//!
//! [`session::VoiceService`] is what the commands and HTTP handlers call. It
//! takes the audio in pieces and has it recognized by the engine the settings
//! name:
//!
//! - on this machine ([`engine`]): a child process, `codeg-speech`, running a
//!   model the user downloaded ([`models`]);
//! - in the cloud ([`cloud`]): an OpenAI-compatible `/audio/transcriptions`
//!   of one of the user's model providers.
//!
//! Audio stays in memory, and neither audio nor recognized text is logged.
//! The rule-based cleanup of the text is the page's (`src/lib/voice/text`);
//! the optional rewrite by an agent is `codeg_work::voice_polish`.

pub mod cloud;
pub mod engine;
pub mod models;
pub mod session;
pub mod settings;
pub mod types;

pub use session::VoiceService;
pub use types::*;
