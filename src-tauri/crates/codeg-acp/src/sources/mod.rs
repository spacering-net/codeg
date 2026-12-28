//! Sources (the interface's 「接入方式」): what an agent can run on, and which
//! one a conversation gets.
//!
//! The rows are `db::service::agent_instance_service`'s. Here is what takes
//! more than the database: what a CLI's own settings hold ([`own`]), whether
//! two sources are the same one ([`route`]), the list settings and menus show
//! ([`list`]), the providers a CLI keeps itself ([`built_in`]), what the
//! interface sees of a key ([`mask`]), and the one place a source is picked
//! ([`picker`]) with what it goes by beside usage and sign-in: services that
//! are down and accounts without balance ([`out`]), sessions open ([`open`]),
//! the same model on another source ([`model_match`]). [`switch`] is the one way
//! a conversation gets another one, and [`before`] what is looked at before
//! each of its messages; the one that takes it to another agent is
//! [`another_agent`]'s. What becomes of a conversation whose source stops
//! working is [`stops`]'; what becomes of work nobody watches that has none to
//! start on, [`start`]'s. [`after_restart`] has the conversations go on that a
//! restart of Codeg cut off. [`terminal`] makes a source what the CLI uses in a
//! terminal.

pub mod after_restart;
pub(crate) mod another_agent;
pub mod before;
pub mod built_in;
pub mod list;
pub mod mask;
pub mod model_match;
pub mod open;
pub mod out;
pub mod own;
pub mod picker;
pub mod route;
pub mod start;
pub mod stops;
pub mod switch;
pub mod terminal;
#[cfg(any(test, feature = "test-utils"))]
pub mod testing;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::web::event_bridge::{emit_event, EventEmitter};
pub use crate::web::event_bridge::{emit_sources_changed as announce, SOURCES_CHANGED_EVENT};

/// Emitted when a conversation got another source, or another one for its
/// next message; payload [`ConversationChanged`].
pub const CONVERSATION_SOURCE_CHANGED_EVENT: &str = "conversation-source-changed";

/// Emitted when a conversation stopped, went on, or its stop was answered;
/// payload [`ConversationChanged`].
pub const CONVERSATION_STOP_CHANGED_EVENT: &str = "conversation-stop-changed";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ConversationChanged {
    pub conversation_id: i32,
}

pub fn announce_conversation_source(emitter: &EventEmitter, conversation_id: i32) {
    emit_event(
        emitter,
        CONVERSATION_SOURCE_CHANGED_EVENT,
        ConversationChanged { conversation_id },
    );
}

pub fn announce_conversation_stop(emitter: &EventEmitter, conversation_id: i32) {
    emit_event(
        emitter,
        CONVERSATION_STOP_CHANGED_EVENT,
        ConversationChanged { conversation_id },
    );
}

/// What tells one key from another without being it: the start of its
/// SHA-256.
pub fn credential_fingerprint(secret: &str) -> String {
    let digest = Sha256::digest(secret.trim().as_bytes());
    digest[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_is_the_same_for_the_same_key_only() {
        let one = credential_fingerprint("sk-test-1");
        assert_eq!(one.len(), 16);
        assert_eq!(one, credential_fingerprint(" sk-test-1\n"));
        assert_ne!(one, credential_fingerprint("sk-test-2"));
        assert!(!one.contains("test"));
    }
}
