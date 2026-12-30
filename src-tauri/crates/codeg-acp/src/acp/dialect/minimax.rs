//! ACP dialect for MiniMax Code (`mcode acp`).
//!
//! What it changes from plain ACP:
//!
//! * **Questions.** Form elicitation is advertised, and an `elicitation/create`
//!   is read as MiniMax's `ask_user` questionnaire
//!   ([`ElicitationPeer::MiniMax`]).
//! * **Permission cards.** MiniMax names a permission request after its own
//!   permission record, so the card is pointed at the call it gates
//!   ([`gated_tool_call_id`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::Value;

use super::{AcpDialect, BoxFuture, ClientCapabilityExtras, SharedState};
use crate::acp::question::ElicitationPeer;
use crate::acp::session_state::ToolCallState;

pub struct MiniMax;

impl AcpDialect for MiniMax {
    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        // MiniMax Code (`mcode acp`, same code in 0.7.2 and main) puts its
        // `ask_user` questionnaire to the client as one form, a field per step
        // plus an `<id>__other` text companion
        // (`packages/tui/src/acp/interactions.ts`). Its permission fallback
        // answers only a first step that allows no typed answer, and
        // `ask_user` allows one on every step, so without the bit each
        // questionnaire is dismissed unseen and the turn ends on the tool's
        // "waiting for the local user" result (#1110). Questionnaires are its
        // only form.
        extras.elicitation_form = true;
    }

    fn elicitation_peer(&self) -> Option<ElicitationPeer> {
        Some(ElicitationPeer::MiniMax)
    }

    fn permission_tool_call<'a>(
        &'a self,
        state: &'a SharedState,
        tool_call: &'a mut Value,
    ) -> Option<BoxFuture<'a, ()>> {
        // Point the card at the call it gates, not at the agent's own
        // permission id.
        Some(Box::pin(async move {
            let gated = claim_gated_tool_call_id(state, tool_call.get("rawInput")).await;
            if let (Some(id), Some(obj)) = (gated, tool_call.as_object_mut()) {
                obj.insert("toolCallId".to_string(), Value::String(id));
            }
        }))
    }
}

/// The in-flight tool call a MiniMax Code permission request gates.
///
/// MiniMax Code names the request after its own permission record
/// (`perm_<hex>`), never after the call it gates. That call was already
/// announced under its own id (`call_<n>`) and is in progress with the same
/// `rawInput` (verified against 0.7.0). Left alone, the card names an id no
/// row carries: the live view grows a second, never-settling row for the call,
/// and the approval chip is stored under an id the transcript never shows.
///
/// Only a single unsettled call whose input equals the request's counts. The
/// `_start_line` codeg adds to a live edit's input is ignored. A call in
/// `matched` (one an earlier card this turn was already matched to) is never a
/// candidate: an agent asks about a call once, so a second request with the
/// same input is about a newer call, whose announcement may still be queued
/// behind the earlier one's completion. `None` (keep the agent's id) when
/// nothing matches, or when two identical calls are in flight and there is no
/// telling which one is asking.
///
/// Still a heuristic: two identical calls run in parallel, asked about in the
/// reverse of their announcement order while only the first is applied, swap
/// cards. Their rows show the same input, so only the approval chips swap.
pub fn gated_tool_call_id(
    active: &BTreeMap<String, ToolCallState>,
    matched: &BTreeSet<String>,
    raw_input: Option<&Value>,
) -> Option<String> {
    use crate::acp::session_state::ToolCallStatus;

    fn without_start_line(value: &Value) -> Value {
        let mut value = value.clone();
        if let Some(obj) = value.as_object_mut() {
            obj.remove("_start_line");
        }
        value
    }

    let requested = without_start_line(raw_input?);
    let mut gated = active.values().filter(|call| {
        matches!(
            call.status,
            ToolCallStatus::Pending | ToolCallStatus::InProgress
        ) && !matched.contains(&call.id)
            && call
                .input
                .as_ref()
                .is_some_and(|input| without_start_line(input) == requested)
    });
    let only = gated.next()?;
    gated.next().is_none().then(|| only.id.clone())
}

/// How long a MiniMax Code permission request waits for the call it gates to
/// show up in the session state. The agent sends the call's `in_progress`
/// update before the request, but the turn loop applies updates on its own
/// task while the request is handled inline by the dispatch loop, so the
/// request can get here first. The update is already queued by then, so the
/// wait is normally a scheduling slice; past it the card keeps the agent's id.
pub const GATED_CALL_WAIT: Duration = Duration::from_millis(250);

/// [`gated_tool_call_id`] against the live session state, waiting up to
/// [`GATED_CALL_WAIT`] for the call to be applied, and recording the match in
/// `SessionState::permission_matched_calls`. The record outlives the card:
/// withdrawn, drained or answered, the call was asked about. A request with no
/// `rawInput` (a question MiniMax Code asks through a permission card) gates
/// no call and does not wait.
///
/// Lookup and record share one write lock, so two requests are never matched
/// to the same call.
pub async fn claim_gated_tool_call_id(
    state: &SharedState,
    raw_input: Option<&Value>,
) -> Option<String> {
    raw_input?;
    let deadline = tokio::time::Instant::now() + GATED_CALL_WAIT;
    loop {
        {
            let mut state = state.write().await;
            let gated = gated_tool_call_id(
                &state.active_tool_calls,
                &state.permission_matched_calls,
                raw_input,
            );
            if let Some(id) = gated {
                state.permission_matched_calls.insert(id.clone());
                return Some(id);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::{dialect_for, Generic};
    use crate::acp::session_state::SessionState;
    use crate::acp::types::AcpEvent;
    use crate::models::agent::AgentType;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[test]
    fn a_minimax_agent_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::MiniMaxCode).name(),
            std::any::type_name::<MiniMax>()
        );
    }

    #[test]
    fn form_elicitation_is_asked_for_and_read_as_minimax() {
        let mut extras = ClientCapabilityExtras::default();
        MiniMax.client_capabilities(&mut extras);
        assert!(extras.elicitation_form);
        assert!(!extras.session_notices && !extras.session_compaction);
        assert!(extras.meta.is_empty());
        assert_eq!(MiniMax.elicitation_peer(), Some(ElicitationPeer::MiniMax));
        assert!(!MiniMax.answers_questions_in_stream());
        assert!(Generic.elicitation_peer().is_none());
    }

    fn minimax_tool_call(id: &str, status: &str, raw_input: &str) -> AcpEvent {
        AcpEvent::ToolCall {
            tool_call_id: id.to_string(),
            title: "write".to_string(),
            kind: "edit".to_string(),
            status: status.to_string(),
            content: None,
            raw_input: Some(raw_input.to_string()),
            raw_output: None,
            locations: None,
            meta: None,
            images: None,
        }
    }

    fn session_state() -> SessionState {
        SessionState::new(
            "conn-test".to_string(),
            AgentType::MiniMaxCode,
            None,
            "win".to_string(),
            None,
        )
    }

    /// Which call a MiniMax Code permission request gates: the one unsettled
    /// call whose input is the request's.
    #[test]
    fn minimax_code_permission_resolves_to_the_unsettled_call_with_its_input() {
        let mut st = session_state();
        let write = r#"{"path":"/w/a.txt","content":"x\n"}"#;
        st.apply_event(&minimax_tool_call("call_1", "completed", write));
        st.apply_event(&minimax_tool_call("call_2", "in_progress", write));
        st.apply_event(&minimax_tool_call(
            "call_3",
            "in_progress",
            r#"{"file_path":"/w/b.txt","old_string":"o","new_string":"n","_start_line":4}"#,
        ));
        let unmatched = BTreeSet::new();
        let call_2_matched = BTreeSet::from(["call_2".to_string()]);
        let gated = |st: &SessionState, matched: &BTreeSet<String>, input: Option<&Value>| {
            gated_tool_call_id(&st.active_tool_calls, matched, input)
        };
        let write_input = serde_json::json!({"path": "/w/a.txt", "content": "x\n"});
        let edit_input =
            serde_json::json!({"file_path": "/w/b.txt", "old_string": "o", "new_string": "n"});
        let other_input = serde_json::json!({"path": "/w/c.txt", "content": "x\n"});

        // The settled call with the same input is not the one asking.
        assert_eq!(
            gated(&st, &unmatched, Some(&write_input)).as_deref(),
            Some("call_2")
        );
        // The `_start_line` codeg adds to a live edit does not hide it.
        assert_eq!(
            gated(&st, &unmatched, Some(&edit_input)).as_deref(),
            Some("call_3")
        );
        // Nothing in flight with that input, or no input at all: keep the
        // agent's own id.
        assert_eq!(gated(&st, &unmatched, Some(&other_input)), None);
        assert_eq!(gated(&st, &unmatched, None), None);
        // A call an earlier card was matched to is not asked about again.
        assert_eq!(gated(&st, &call_2_matched, Some(&write_input)), None);
        // Two identical calls in flight: no telling which one is asking,
        // unless one of them already had its card.
        st.apply_event(&minimax_tool_call("call_4", "in_progress", write));
        assert_eq!(gated(&st, &unmatched, Some(&write_input)), None);
        assert_eq!(
            gated(&st, &call_2_matched, Some(&write_input)).as_deref(),
            Some("call_4")
        );
    }

    /// The request can get here before the turn loop has applied the update
    /// that announces the call it gates; the lookup waits for that call (even
    /// past an earlier, already-matched call with the same input that still
    /// reads as in progress), and gives up, keeping the agent's id, when none
    /// ever shows up.
    #[tokio::test(start_paused = true)]
    async fn a_minimax_code_permission_waits_briefly_for_the_call_it_gates() {
        let state = Arc::new(RwLock::new(session_state()));
        let raw = r#"{"path":"/outside/w.txt","content":"x\n"}"#;
        let input = serde_json::json!({"path": "/outside/w.txt", "content": "x\n"});
        let apply_later = |events: Vec<AcpEvent>| {
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let mut guard = state.write().await;
                for event in &events {
                    guard.apply_event(event);
                }
            })
        };

        let late = apply_later(vec![minimax_tool_call("call_9", "in_progress", raw)]);
        assert_eq!(
            claim_gated_tool_call_id(&state, Some(&input))
                .await
                .as_deref(),
            Some("call_9")
        );
        late.await.unwrap();

        // The same input again, for a newer call. call_9's card may have been
        // answered, withdrawn or drained, so no approval need be on record;
        // its completion and the newer call's announcement are both still
        // queued. call_9 still reads as in progress, but it is not the one
        // asking.
        let late = apply_later(vec![
            minimax_tool_call("call_9", "completed", raw),
            minimax_tool_call("call_10", "in_progress", raw),
        ]);
        assert_eq!(
            claim_gated_tool_call_id(&state, Some(&input))
                .await
                .as_deref(),
            Some("call_10")
        );
        late.await.unwrap();

        let started = tokio::time::Instant::now();
        let other = serde_json::json!({"path": "/elsewhere.txt", "content": "y\n"});
        let gated = claim_gated_tool_call_id(&state, Some(&other)).await;
        assert_eq!(gated, None);
        assert!(started.elapsed() >= GATED_CALL_WAIT);
        // A question asked through a permission card has no input to match.
        let started = tokio::time::Instant::now();
        assert_eq!(claim_gated_tool_call_id(&state, None).await, None);
        assert_eq!(started.elapsed(), Duration::ZERO);

        // The matches are per turn, like the calls they name.
        let mut guard = state.write().await;
        assert_eq!(
            guard.permission_matched_calls,
            BTreeSet::from(["call_9".to_string(), "call_10".to_string()])
        );
        guard.apply_event(&AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "s1".to_string(),
            stop_reason: "end_turn".to_string(),
            agent_type: "minimax_code".to_string(),
        });
        assert!(guard.permission_matched_calls.is_empty());
    }

    /// The hook rewrites the card's `toolCallId` to the gated call and
    /// leaves a request it cannot place as the agent sent it.
    #[tokio::test]
    async fn the_permission_card_is_pointed_at_the_gated_call() {
        let state = Arc::new(RwLock::new(session_state()));
        state.write().await.apply_event(&minimax_tool_call(
            "call_7",
            "in_progress",
            r#"{"path":"/outside/w.txt","content":"x\n"}"#,
        ));
        let mut tool_call = serde_json::json!({
            "toolCallId": "perm_4a0b3f1b",
            "title": "write",
            "rawInput": {"path": "/outside/w.txt", "content": "x\n"},
        });
        match MiniMax.permission_tool_call(&state, &mut tool_call) {
            Some(rewrite) => rewrite.await,
            None => panic!("MiniMax rewrites every permission card"),
        }
        assert_eq!(tool_call["toolCallId"], "call_7");
        assert_eq!(tool_call["rawInput"]["path"], "/outside/w.txt");

        // A question asked through a permission card names no call.
        let mut question = serde_json::json!({"toolCallId": "perm_1", "title": "ask"});
        match MiniMax.permission_tool_call(&state, &mut question) {
            Some(rewrite) => rewrite.await,
            None => panic!("MiniMax rewrites every permission card"),
        }
        assert_eq!(question["toolCallId"], "perm_1");
    }
}
