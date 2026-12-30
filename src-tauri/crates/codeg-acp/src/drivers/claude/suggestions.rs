//! claude driver: `suggestions` (task D8).
//!
//! The predicted next prompt (DESIGN §3.3, v3.3): with `promptSuggestions`
//! in `initialize` (D6 sends it), the CLI writes a `prompt_suggestion`
//! message after a root turn's `result`. It goes out as the
//! `session.patch` `prompt_suggestion` (the composer's gray text) and is
//! cleared once a new prompt starts: Codeg sends one
//! ([`super::options::Options::prompt_started`]), its echo comes back, a
//! turn starts (`system/init`), or the conversation is reset.
//!
//! A suggestion is shown only after the result it follows: one that comes
//! late, once another prompt is on its way, is dropped.

use std::sync::Mutex;

use serde_json::Value;

use super::lock;
use super::transport::{MessageKind, StreamMessage, SystemMessage};

#[derive(Debug, Default)]
struct State {
    /// A root turn ended and nothing started since: its suggestion counts.
    expected: bool,
    /// The suggestion shown now.
    shown: Option<String>,
}

/// The session's predicted next prompt.
#[derive(Debug, Default)]
pub struct Suggestions {
    state: Mutex<State>,
}

impl Suggestions {
    pub fn new() -> Self {
        Self::default()
    }

    /// The suggestion shown now.
    pub fn current(&self) -> Option<String> {
        lock(&self.state).shown.clone()
    }

    /// Follow `message`: the new `prompt_suggestion` patch value when the
    /// suggestion changes (`Some(None)` clears it).
    pub fn observe(&self, message: &StreamMessage) -> Option<Option<String>> {
        let mut state = lock(&self.state);
        match &message.kind {
            MessageKind::Result(result) if result.parent_tool_use_id.is_none() => {
                state.expected = true;
                None
            }
            MessageKind::PromptSuggestion => {
                if !state.expected {
                    return None;
                }
                state.expected = false;
                let text = message
                    .raw
                    .get("suggestion")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string);
                show(&mut state, text)
            }
            MessageKind::User(user) if user.is_replay && user.parent_tool_use_id.is_none() => {
                state.expected = false;
                show(&mut state, None)
            }
            MessageKind::ConversationReset => {
                state.expected = false;
                show(&mut state, None)
            }
            MessageKind::System(system) if matches!(**system, SystemMessage::Init(_)) => {
                state.expected = false;
                show(&mut state, None)
            }
            _ => None,
        }
    }

    /// A prompt was sent: the clearing patch value, if one was shown.
    pub fn clear(&self) -> Option<Option<String>> {
        let mut state = lock(&self.state);
        state.expected = false;
        show(&mut state, None)
    }
}

fn show(state: &mut State, text: Option<String>) -> Option<Option<String>> {
    if state.shown == text {
        return None;
    }
    state.shown = text.clone();
    Some(text)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(raw: Value) -> StreamMessage {
        StreamMessage::parse(raw)
    }

    fn result(parent: Option<&str>) -> StreamMessage {
        message(json!({
            "type": "result", "subtype": "success", "session_id": "s",
            "is_error": false, "result": "Done.", "parent_tool_use_id": parent,
        }))
    }

    fn suggestion(text: &str) -> StreamMessage {
        message(json!({ "type": "prompt_suggestion", "suggestion": text, "session_id": "s" }))
    }

    #[test]
    fn a_suggestion_after_a_root_result_is_shown_and_a_prompt_clears_it() {
        let suggestions = Suggestions::new();
        assert_eq!(suggestions.observe(&result(None)), None);
        assert_eq!(
            suggestions.observe(&suggestion("  Run the tests  ")),
            Some(Some("Run the tests".to_string()))
        );
        assert_eq!(suggestions.current().as_deref(), Some("Run the tests"));
        assert_eq!(suggestions.clear(), Some(None));
        assert_eq!(suggestions.clear(), None, "cleared once");
    }

    #[test]
    fn a_suggestion_nobody_waits_for_is_dropped() {
        let suggestions = Suggestions::new();
        assert_eq!(suggestions.observe(&suggestion("Early")), None);
        // A subagent's result is not the turn's.
        suggestions.observe(&result(Some("toolu_1")));
        assert_eq!(suggestions.observe(&suggestion("Child")), None);
        // A prompt went out between the result and its suggestion.
        suggestions.observe(&result(None));
        suggestions.clear();
        assert_eq!(suggestions.observe(&suggestion("Late")), None);
        // Only one per result.
        suggestions.observe(&result(None));
        assert!(suggestions.observe(&suggestion("First")).is_some());
        assert_eq!(suggestions.observe(&suggestion("Second")), None);
    }

    #[test]
    fn the_echo_a_turn_start_and_a_reset_clear_it() {
        let shown = || {
            let suggestions = Suggestions::new();
            suggestions.observe(&result(None));
            suggestions.observe(&suggestion("Next"));
            suggestions
        };
        let echo = message(json!({
            "type": "user", "isReplay": true, "uuid": "u1", "session_id": "s",
            "parent_tool_use_id": null, "message": { "role": "user", "content": "hi" },
        }));
        let init = message(json!({
            "type": "system", "subtype": "init", "session_id": "s", "model": "claude-haiku-5-5",
        }));
        let reset = message(json!({ "type": "conversation_reset", "session_id": "s" }));
        for clearing in [echo, init, reset] {
            let suggestions = shown();
            assert_eq!(suggestions.observe(&clearing), Some(None), "{:?}", clearing.raw);
            assert_eq!(suggestions.current(), None);
        }
        // An empty suggestion clears too.
        let suggestions = shown();
        suggestions.observe(&result(None));
        assert_eq!(suggestions.observe(&suggestion("   ")), Some(None));
    }
}
