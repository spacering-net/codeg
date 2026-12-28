//! ACP `session/fork` support.
//!
//! The request is the schema's typed `ForkSessionRequest` (behind
//! `unstable_session_fork`). It goes out untyped for the one reason
//! `session/new` and `session/resume` do: grok's top-level `models` has no field
//! on the typed response, so [`send_capturing_models`] reads it off the raw
//! reply first.

pub use codeg_history::acp::fork::*;

use agent_client_protocol::schema::v1::{
    ForkSessionRequest, ForkSessionResponse, Meta, SessionId, SystemPrompt, AGENT_METHOD_NAMES,
};
use agent_client_protocol::{Agent, ConnectionTo};
use codeg_protocol::agent::ForkSupport;

use crate::acp::connection::send_capturing_models;

use crate::acp::error::AcpError;
use crate::models::agent::AgentType;
use crate::models::message::{ContentBlock, MessageTurn, TurnRole};

/// Where in the history to fork, for the agents that can honour it.
///
/// Rides as `_meta.jetbrains.air.fork` on `session/fork`. Every adapter that
/// implements it reads the same block and they all fall back to forking at the
/// TAIL when it is absent, so omitting this is always the old behaviour.
///
/// They resolve it differently, which is why all three halves exist:
///
/// * **deepseek-acp 0.8.0** can use both halves. Its id side accepts
///   either the wire id it stamps on message
///   chunks (`<turn>:<step>`) or the session log's own `message.id`, and
///   `crate::parsers::deepseek` records the latter. Its fingerprint side hashes
///   the history TWICE — once per assistant message, once per whole turn — and
///   refuses (`invalid_params`) when the two land on different turns; codeg
///   renders one bubble per log turn, so the per-turn reading is the one that
///   matches, and the id is what keeps the ambiguous case from ever being
///   reached.
///
/// * **agy acp 1.5.28** reads only `message_id` (the fingerprint and the
///   occurrence are ignored, and a `:segment:<n>` suffix is NOT stripped):
///   `step-<idx>`, the trajectory step it stamps on its message chunks, which
///   `crate::parsers::antigravity` records as the bubble's last step. It forks
///   after the turn that holds that step, and answers `invalid_params` for an
///   id that is not `step-<n>` or names no step. A conversation that has
///   invoked a sub-agent refuses every fork point (`-32603`) while its tail
///   fork still works, so the tail is always forked bare
///   ([`requested_fork_point`]). 1.5.27 and before ignore the block and fork
///   at the tail.
///
/// deepseek-acp strips a trailing `:segment:<n>` before matching, so ids must
/// not carry one.
#[derive(Debug, Clone)]
pub struct ForkPoint {
    pub message_id: String,
    pub message_fingerprint: Option<String>,
    /// 1-based index among agent messages sharing the same fingerprint.
    pub message_occurrence: Option<u32>,
}

/// This turn's agent text, as one string — what the agent fingerprints.
fn turn_text(turn: &MessageTurn) -> String {
    turn.blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// 1-based index of `turns[idx]` among the assistant turns sharing its
/// fingerprint — what the agent counts, so an answer
/// repeated verbatim earlier in the session still forks at the right one.
///
/// Assistant turns only: the agent hashes agent messages, so a user turn with
/// identical text must not shift the count.
fn fingerprint_occurrence(turns: &[MessageTurn], idx: usize, fingerprint: &str) -> usize {
    turns[..idx]
        .iter()
        .filter(|t| {
            matches!(t.role, TurnRole::Assistant)
                && fingerprint_agent_message(&turn_text(t)) == fingerprint
        })
        .count()
        + 1
}

/// Build the fork point naming `turn_id`, or `None` when this agent/turn cannot
/// be named. The caller decides whether a tail fork is appropriate.
///
/// Only ASSISTANT turns are fork points: every adapter resolves the point
/// against an agent message, and "continue from my own prompt" is already what
/// a plain fork-send does.
pub fn resolve_fork_point(
    turns: &[MessageTurn],
    turn_id: &str,
    agent_type: AgentType,
) -> Option<ForkPoint> {
    let idx = turns
        .iter()
        .position(|t| t.id == turn_id && matches!(t.role, TurnRole::Assistant))?;
    let turn = &turns[idx];

    match agent_type {
        // Prefer the agent's own item id. Older transcripts may only have
        // assistant text; pass its fingerprint and its one-based occurrence.
        AgentType::DeepSeek => {
            let text = turn_text(turn);
            let fingerprint = (!text.trim().is_empty()).then(|| fingerprint_agent_message(&text));
            // Neither half can name this turn — an assistant bubble opened by a
            // tool result alone, with no message of its own to point at.
            if turn.agent_message_id.is_none() && fingerprint.is_none() {
                return None;
            }
            let occurrence = fingerprint
                .as_ref()
                .map(|fp| fingerprint_occurrence(turns, idx, fp));
            Some(ForkPoint {
                // The field is required, and codeg's own turn id (`turn-<n>`,
                // a position, never a record uuid) is deliberately something
                // the adapter will not find, so it falls through to the fingerprint.
                message_id: turn
                    .agent_message_id
                    .clone()
                    .unwrap_or_else(|| turn_id.to_string()),
                message_fingerprint: fingerprint,
                message_occurrence: occurrence.and_then(|n| u32::try_from(n).ok()),
            })
        }
        // The id alone: agy resolves nothing else.
        AgentType::Antigravity => turn.agent_message_id.clone().map(|id| ForkPoint {
            message_id: id,
            message_fingerprint: None,
            message_occurrence: None,
        }),
        // Every other agent either has no `session/fork` or no fork point in
        // it; forking at the tail is the honest fallback.
        _ => None,
    }
}

/// A missing anchor can describe the tail of a live transcript. For a named
/// historical Antigravity turn, only fall back to the tail if it
/// really is the tail (see [`is_thread_tail`]).
///
/// `fork` is the session's effective fork capability. Forking at a chosen
/// reply is `checkpoint`; a session that forks only at its tail (or not at
/// all) is sent no fork point, so it forks at the tail, the fallback every
/// agent without one has always had. A dialect that names its own
/// (`AcpDialect::fork_point`) goes before the shared reading.
///
/// Antigravity's tail is forked bare even when it is named: the only fork agy
/// allows in a conversation that has invoked a sub-agent, and one every `agy`
/// honours. A tail reply followed by failure lines may also be followed by
/// codeg's hidden continue prompt, a retry that failed before replying; the
/// bare fork keeps that round, as the conversation forked from does, and it
/// adds nothing the user sees.
pub(super) fn requested_fork_point(
    turns: &[MessageTurn],
    turn_id: &str,
    agent_type: AgentType,
    fork: ForkSupport,
) -> Result<Option<ForkPoint>, AcpError> {
    if fork != ForkSupport::Checkpoint {
        return Ok(None);
    }
    if let Some(point) = crate::acp::dialect::dialect_for(agent_type).fork_point(turns, turn_id) {
        return point.map(Some);
    }
    if agent_type == AgentType::Antigravity && is_thread_tail(turns, turn_id) {
        return Ok(None);
    }
    let point = resolve_fork_point(turns, turn_id, agent_type);
    // The ids the history parser gives each agent's turns: one of these that
    // cannot be named (or read) is a historical turn, never the live tail.
    let parsed_id = match agent_type {
        AgentType::Antigravity => turn_id.starts_with("agy-"),
        _ => false,
    };
    if point.is_none() && parsed_id && !is_thread_tail(turns, turn_id) {
        return Err(AcpError::protocol(format!(
            "Cannot locate the selected {agent_type} fork point {turn_id}"
        )));
    }
    Ok(point)
}

/// The oldest `agy` that reads the fork point; an older one ignores it and
/// forks at the tail.
const ANTIGRAVITY_FORK_POINT_MIN: &str = "1.5.28";

/// Refuse a fork point the running agent would silently ignore: an `agy`
/// older than [`ANTIGRAVITY_FORK_POINT_MIN`] (launch may resolve a cached
/// older binary or one on PATH) forks at the tail whatever it is sent, which
/// would copy the replies after the chosen one. Its version comes from
/// `initialize`'s `agentInfo`; one that reports none is refused too. A bare
/// tail fork is always allowed.
pub(super) fn check_fork_point_support(
    agent_type: AgentType,
    agent_version: Option<&str>,
    point: Option<&ForkPoint>,
) -> Result<(), AcpError> {
    if agent_type != AgentType::Antigravity || point.is_none() {
        return Ok(());
    }
    if agent_version.is_some_and(|version| {
        crate::acp::connection::version_at_least(version, ANTIGRAVITY_FORK_POINT_MIN)
    }) {
        return Ok(());
    }
    Err(AcpError::protocol(format!(
        "Forking from an earlier reply needs Antigravity CLI {ANTIGRAVITY_FORK_POINT_MIN} or \
         newer (running {}); fork from the latest reply instead",
        agent_version.unwrap_or("an unknown version")
    )))
}

/// Whether a tail fork lands on `turn_id`: nothing the agent carries on from
/// follows it. Mirrors the UI's `markThreadTail`, which steps over a failed
/// round's closing line and over turns that render nothing, so the reply
/// before them is still offered "fork from here" as the tail.
fn is_thread_tail(turns: &[MessageTurn], turn_id: &str) -> bool {
    let Some(idx) = turns.iter().position(|t| t.id == turn_id) else {
        return false;
    };
    turns[idx + 1..].iter().all(|t| {
        t.blocks.is_empty()
            || (matches!(t.role, TurnRole::System)
                && t.blocks
                    .iter()
                    .all(|b| matches!(b, ContentBlock::TurnError { .. })))
    })
}

impl ForkPoint {
    fn to_meta(&self) -> Meta {
        let mut fork = serde_json::Map::new();
        fork.insert("version".into(), serde_json::json!(1));
        fork.insert("messageId".into(), serde_json::json!(self.message_id));
        if let Some(fp) = &self.message_fingerprint {
            fork.insert("messageFingerprint".into(), serde_json::json!(fp));
        }
        if let Some(n) = self.message_occurrence {
            fork.insert("messageOccurrence".into(), serde_json::json!(n));
        }
        let mut meta = Meta::new();
        meta.insert(
            "jetbrains".into(),
            serde_json::json!({ "air": { "fork": fork } }),
        );
        meta
    }
}

/// Send a `session/fork` request over an existing ACP connection.
///
/// Returns the full `ForkSessionResponse` — what the caller attaches when the
/// agent cannot resume the fork — plus the raw top-level `models` value so the
/// Grok path can parse per-model reasoning-effort data (`None` when the
/// response has none).
///
/// `fork_point` forks at a chosen message instead of the tail; see [`ForkPoint`].
/// An agent that does not implement it ignores the unknown `_meta` key, so this
/// is inert rather than an error wherever it isn't understood. An agent that
/// DOES implement it but cannot resolve the point answers `invalid_params`,
/// which surfaces as a fork failure the user can retry from a different turn.
/// The error is the agent's own: its code says whether it knows the method.
///
/// It names no MCP servers; see [`build_fork_request`].
///
/// `system_prompt` is the fork's own extension instructions (extensions plan
/// §7.2, deltas D69), for an agent that advertised
/// `sessionCapabilities.systemPrompt`: named on the fork whatever the agent,
/// as `handle_fork_or_exit` names it on the resume that follows. `None` (no
/// extension instructions) leaves the request byte-identical.
pub async fn fork_session(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    cwd: &str,
    fork_point: Option<&ForkPoint>,
    system_prompt: Option<&SystemPrompt>,
) -> Result<(ForkSessionResponse, Option<serde_json::Value>), agent_client_protocol::Error> {
    let mut request = build_fork_request(session_id, cwd, fork_point);
    if let Some(system_prompt) = system_prompt {
        request = request.system_prompt(system_prompt.clone());
    }
    send_capturing_models(cx, AGENT_METHOD_NAMES.session_fork, request).await
}

/// The `session/fork` request: the fork point, if any.
///
/// It names no MCP servers, on purpose: `handle_fork_or_exit` resumes the
/// forked session straight away with the connection's, and the agents mount
/// them there (glm-acp-agent connects them on the fork and reconnects on the
/// resume, deepseek-acp mounts them on a session handle the resume replaces),
/// so naming them on the fork too only starts them twice. When there is no
/// resume (the agent does not advertise it, or it fails) the fork is attached
/// as-is, without servers.
fn build_fork_request(
    session_id: &SessionId,
    cwd: &str,
    fork_point: Option<&ForkPoint>,
) -> ForkSessionRequest {
    let req = ForkSessionRequest::new(session_id.clone(), cwd);
    match fork_point {
        Some(point) => req.meta(point.to_meta()),
        None => req,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn turn(id: &str, role: TurnRole, text: &str, agent_message_id: Option<&str>) -> MessageTurn {
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: id.into(),
            role,
            blocks: vec![ContentBlock::Text { text: text.into() }],
            timestamp: Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: agent_message_id.map(str::to_string),
        }
    }

    /// [`requested_fork_point`] for a session that can fork at any reply
    /// (`checkpoint`), which is what the per-agent cases below are about.
    fn requested(
        turns: &[MessageTurn],
        turn_id: &str,
        agent_type: AgentType,
    ) -> Result<Option<ForkPoint>, AcpError> {
        requested_fork_point(turns, turn_id, agent_type, ForkSupport::Checkpoint)
    }

    /// The fork point follows the fork capability, whatever the agent: a
    /// session that can fork at any reply names the one clicked, and one that
    /// forks only at its tail, or not at all, is sent none. That includes a
    /// historical turn its history parser names, which a `checkpoint` session
    /// refuses to tail-fork when it can't be located.
    #[test]
    fn the_fork_point_follows_the_fork_capability() {
        let turns = [
            turn("turn-0", TurnRole::Assistant, "first", Some("msg_00")),
            turn("turn-1", TurnRole::User, "again", None),
            turn("turn-2", TurnRole::Assistant, "second", Some("msg_02")),
        ];
        let unnamed = [
            turn("agy-0", TurnRole::Assistant, "", None),
            turn("agy-1-user", TurnRole::User, "later", None),
        ];
        for agent in [AgentType::DeepSeek, AgentType::Antigravity] {
            let point = requested_fork_point(&turns, "turn-0", agent, ForkSupport::Checkpoint)
                .unwrap()
                .expect("a checkpoint session names the reply");
            assert_eq!(point.message_id, "msg_00", "{agent:?}");
            for fork in [ForkSupport::Tip, ForkSupport::None] {
                assert!(
                    requested_fork_point(&turns, "turn-0", agent, fork)
                        .unwrap()
                        .is_none(),
                    "{agent:?} {fork:?}"
                );
            }
        }
        let agy = AgentType::Antigravity;
        assert!(requested_fork_point(&unnamed, "agy-0", agy, ForkSupport::Checkpoint).is_err());
        for fork in [ForkSupport::Tip, ForkSupport::None] {
            assert!(
                requested_fork_point(&unnamed, "agy-0", agy, fork)
                    .unwrap()
                    .is_none(),
                "{fork:?}"
            );
        }
    }

    /// The shape the adapters parse — version 1, and the id under
    /// `jetbrains.air.fork` — as the request's own top-level `_meta`, which is
    /// where the typed request puts it.
    #[test]
    fn fork_request_carries_the_air_fork_block_as_its_meta() {
        let point = ForkPoint {
            message_id: "msg_01".into(),
            message_fingerprint: Some("sha256:ab".into()),
            message_occurrence: Some(2),
        };
        let wire = serde_json::to_value(build_fork_request(
            &SessionId::new("sess-1"),
            "/work",
            Some(&point),
        ))
        .unwrap();
        assert_eq!(wire["sessionId"], "sess-1");
        assert_eq!(wire["cwd"], "/work");
        assert_eq!(
            wire["_meta"],
            serde_json::json!({"jetbrains": {"air": {"fork": {
                "version": 1,
                "messageId": "msg_01",
                "messageFingerprint": "sha256:ab",
                "messageOccurrence": 2,
            }}}})
        );
    }

    /// A tail fork is the bare request: no fork point, and no MCP servers — the
    /// resume that follows every fork is what mounts them (see
    /// [`build_fork_request`]), so naming them here would start them twice.
    #[test]
    fn a_tail_fork_names_neither_a_fork_point_nor_mcp_servers() {
        let wire =
            serde_json::to_value(build_fork_request(&SessionId::new("sess-1"), "/work", None))
                .unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"sessionId": "sess-1", "cwd": "/work"})
        );
    }

    /// The optional halves stay absent rather than null — every adapter
    /// validates the fingerprint's shape when present, so sending `null` would
    /// be worse than sending nothing.
    #[test]
    fn meta_omits_absent_fingerprint_and_occurrence() {
        let meta = ForkPoint {
            message_id: "msg_01".into(),
            message_fingerprint: None,
            message_occurrence: None,
        }
        .to_meta();
        let fork = &meta["jetbrains"]["air"]["fork"];
        assert!(fork.get("messageFingerprint").is_none());
        assert!(fork.get("messageOccurrence").is_none());
    }

    /// A failed round's closing line (and a turn with nothing to render) is
    /// stepped over by the UI's tail marker, so the text-less reply before it
    /// is still the tail and must still tail-fork, as it did before.
    #[test]
    fn antigravity_tail_forks_an_unnamed_reply_before_a_failed_rounds_closing_line() {
        let failure = MessageTurn {
            role: TurnRole::System,
            blocks: vec![ContentBlock::TurnError {
                message: "API Error: 503".into(),
            }],
            ..turn("agy-1", TurnRole::System, "", None)
        };
        let empty = MessageTurn {
            blocks: vec![],
            ..turn("agy-2", TurnRole::Assistant, "", None)
        };
        let unnamed = turn("agy-0", TurnRole::Assistant, "", None);
        let tail = [unnamed.clone(), failure.clone(), empty];
        assert!(requested(&tail, "agy-0", AgentType::Antigravity)
            .unwrap()
            .is_none());
        let later = [
            unnamed,
            failure,
            turn("agy-2", TurnRole::User, "later", None),
        ];
        assert!(requested(&later, "agy-0", AgentType::Antigravity).is_err());
    }

    /// The agent hashes agent messages only, so a user turn with identical text
    /// must not shift the count.
    #[test]
    fn deepseek_occurrence_ignores_user_turns() {
        let turns = vec![
            turn("turn-0", TurnRole::User, "same", None),
            turn("turn-1", TurnRole::Assistant, "same", None),
        ];
        assert_eq!(
            resolve_fork_point(&turns, "turn-1", AgentType::DeepSeek)
                .unwrap()
                .message_occurrence,
            Some(1)
        );
    }

    /// DeepSeek reads BOTH halves, so both are sent.
    #[test]
    fn deepseek_sends_the_log_id_and_the_fingerprint_together() {
        let turns = vec![
            turn("turn-0", TurnRole::User, "hi", None),
            turn("turn-1", TurnRole::Assistant, "hello", Some("uuid-a2")),
        ];
        let point = resolve_fork_point(&turns, "turn-1", AgentType::DeepSeek).unwrap();
        assert_eq!(point.message_id, "uuid-a2");
        assert_eq!(
            point.message_fingerprint.as_deref(),
            Some(fingerprint_agent_message("hello").as_str())
        );
        assert_eq!(point.message_occurrence, Some(1));
    }

    /// A log that named nothing still forks by content: the id is codeg's own turn id, which DeepSeek cannot match, so it falls through
    /// to the fingerprint instead of failing.
    #[test]
    fn deepseek_falls_back_to_the_fingerprint_with_no_log_id() {
        let turns = vec![turn("turn-1", TurnRole::Assistant, "hello", None)];
        let point = resolve_fork_point(&turns, "turn-1", AgentType::DeepSeek).unwrap();
        assert_eq!(point.message_id, "turn-1");
        assert_eq!(
            point.message_fingerprint.as_deref(),
            Some(fingerprint_agent_message("hello").as_str())
        );
    }

    /// An id with no text is still a fork point on DeepSeek — a bubble whose
    /// whole turn was tool calls names a message the adapter can look up.
    #[test]
    fn deepseek_forks_a_textless_turn_by_its_id_alone() {
        let mut t = turn("turn-1", TurnRole::Assistant, "", Some("uuid-a1"));
        t.blocks = Vec::new();
        let point = resolve_fork_point(&[t], "turn-1", AgentType::DeepSeek).unwrap();
        assert_eq!(point.message_id, "uuid-a1");
        // Nothing to hash, so no fingerprint — and none to count occurrences of.
        assert!(point.message_fingerprint.is_none());
        assert!(point.message_occurrence.is_none());
    }

    /// Neither half available (a bubble opened by a tool result alone) is not a
    /// fork point; the caller degrades to the tail.
    #[test]
    fn deepseek_declines_a_turn_with_neither_id_nor_text() {
        let mut t = turn("turn-1", TurnRole::Assistant, "", None);
        t.blocks = vec![ContentBlock::Text { text: "   ".into() }];
        assert!(resolve_fork_point(&[t], "turn-1", AgentType::DeepSeek).is_none());
    }

    /// The occurrence is what tells a repeated answer apart in a log that named
    /// nothing: the fork still lands on the one clicked.
    #[test]
    fn deepseek_counts_repeated_answers() {
        let turns = vec![
            turn("turn-0", TurnRole::Assistant, "same", None),
            turn("turn-1", TurnRole::User, "again", None),
            turn("turn-2", TurnRole::Assistant, "same", None),
        ];
        assert_eq!(
            resolve_fork_point(&turns, "turn-2", AgentType::DeepSeek)
                .unwrap()
                .message_occurrence,
            Some(2)
        );
    }

    /// Forking "up to" a user turn is what a plain fork-send already does, and
    /// no adapter resolves an id against a user message.
    #[test]
    fn user_turns_are_not_fork_points() {
        let turns = vec![turn("turn-0", TurnRole::User, "hi", Some("msg_01"))];
        assert!(resolve_fork_point(&turns, "turn-0", AgentType::DeepSeek).is_none());
        assert!(resolve_fork_point(&turns, "turn-0", AgentType::Antigravity).is_none());
    }

    /// agy names a reply by its last step and resolves the id alone; its tail
    /// forks bare, which also works in a conversation agy refuses every fork
    /// point in (one that invoked a sub-agent).
    #[test]
    fn antigravity_forks_a_named_reply_by_its_step_and_the_tail_bare() {
        let turns = vec![
            turn("agy-1-user", TurnRole::User, "one", None),
            turn("agy-0", TurnRole::Assistant, "first", Some("step-3")),
            turn("agy-4-user", TurnRole::User, "two", None),
            turn("agy-1", TurnRole::Assistant, "second", Some("step-7")),
        ];
        let point = requested(&turns, "agy-0", AgentType::Antigravity)
            .unwrap()
            .expect("a named historical reply");
        assert_eq!(point.message_id, "step-3");
        assert_eq!(point.message_fingerprint, None);
        assert_eq!(point.message_occurrence, None);
        assert_eq!(
            point.to_meta()["jetbrains"],
            serde_json::json!({"air": {"fork": {"version": 1, "messageId": "step-3"}}})
        );
        assert!(
            requested(&turns, "agy-1", AgentType::Antigravity)
                .unwrap()
                .is_none()
        );
        // A historical reply with no step to name, or a conversation that could
        // not be read, refuses rather than forking a later tail.
        let mut unnamed = turns.clone();
        unnamed[1].agent_message_id = None;
        assert!(requested(&unnamed, "agy-0", AgentType::Antigravity).is_err());
        assert!(requested(&[], "agy-0", AgentType::Antigravity).is_err());
        // A reply followed only by failure lines is still the tail.
        let mut failed = turns.clone();
        failed.push(MessageTurn {
            role: TurnRole::System,
            blocks: vec![ContentBlock::TurnError {
                message: "overloaded".into(),
            }],
            ..turn("agy-9-error", TurnRole::System, "", None)
        });
        assert!(
            requested(&failed, "agy-1", AgentType::Antigravity)
                .unwrap()
                .is_none()
        );
        // A live turn the parse does not know yet is only ever offered as the
        // tail.
        assert!(
            requested(&turns, "live-9", AgentType::Antigravity)
                .unwrap()
                .is_none()
        );
    }

    /// An `agy` older than 1.5.28 ignores the fork point, so one is refused
    /// there rather than silently forking at the tail; a bare fork is not.
    #[test]
    fn antigravity_fork_points_need_agy_1_5_28() {
        let point = ForkPoint {
            message_id: "step-3".into(),
            message_fingerprint: None,
            message_occurrence: None,
        };
        let check = |version: Option<&str>, point: Option<&ForkPoint>| {
            check_fork_point_support(AgentType::Antigravity, version, point).is_ok()
        };
        assert!(check(Some("1.5.28"), Some(&point)));
        assert!(check(Some("1.6.0"), Some(&point)));
        assert!(!check(Some("1.5.27"), Some(&point)));
        assert!(!check(None, Some(&point)));
        assert!(check(Some("1.5.27"), None));
        assert!(check_fork_point_support(AgentType::DeepSeek, None, Some(&point)).is_ok());
    }

    /// Every other agent forks at the tail — advertising a fork point they do
    /// not implement would silently change what their fork means.
    #[test]
    fn other_agents_have_no_fork_point() {
        let turns = vec![turn("turn-1", TurnRole::Assistant, "hello", Some("msg_01"))];
        for agent in [AgentType::Gemini, AgentType::Grok, AgentType::Custom("acme")] {
            assert!(resolve_fork_point(&turns, "turn-1", agent).is_none());
        }
    }

    #[test]
    fn unknown_turn_id_is_not_a_fork_point() {
        let turns = vec![turn("turn-1", TurnRole::Assistant, "hello", Some("msg_01"))];
        assert!(resolve_fork_point(&turns, "turn-9", AgentType::DeepSeek).is_none());
    }

    /// Pinned against a digest computed outside this crate, so a change of hash
    /// or encoding cannot pass by agreeing with itself.
    #[test]
    fn fingerprint_is_sha256_hex() {
        assert_eq!(
            fingerprint_agent_message("abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
