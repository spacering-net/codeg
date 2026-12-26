//! Reading agents' conversation history: one parser per agent's native
//! session store, codeg's own ACP transcripts and turn-timing journal, the
//! message and conversation models they produce, and the pure pieces of the
//! ACP layer those parsers share with the live connection.
//!
//! Every module keeps the path it had in `codeg_lib` (`parsers::codex`,
//! `models::message`, `acp::agent_mentions`, …), where `codeg_lib` re-exports
//! it, so code there still names it `crate::parsers::…`.

pub mod acp;
pub mod acp_transcript;
pub mod canonical;
pub mod history_events;
pub mod item_ids;
pub mod models;
pub mod parsers;
pub mod reply_stats;
pub mod segments;
pub mod turn_timings;
