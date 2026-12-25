//! ACP dialect for Kimi Code (`kimi acp`).
//!
//! What it changes from plain ACP:
//!
//! * **Notices.** `session.notices` is advertised, and the one notice Kimi
//!   sends with it, a model request it is about to retry, becomes the retry
//!   banner ([`retry_event`]). Every other notice keeps its toast, links and
//!   all.
//! * **MCP.** Kimi reads the servers in its own `~/.kimi-code/mcp.json`, which
//!   codeg's MCP settings UI manages, so codeg forwards none of the file's.
//! * **Tool titles.** A title-only update is a progress status standing in for
//!   the call's title (the URL to open for an MCP server's sign-in among
//!   them); it shows as sent, and the frame that settles the call brings the
//!   call's own title back ([`KimiToolTitles`]). An answered plan review Kimi
//!   misreports `failed` settles `completed`
//!   ([`plan_review_misreported_failure`]).
//! * **Turns of its own.** Kimi runs turns nobody prompted and streams them
//!   outside any `session/prompt` ([`TurnFrame::IdleOutput`], ended by
//!   [`TurnFrame::TurnEnd`]); a prompt it refuses because such a turn runs
//!   ([`is_turn_busy`]) is sent again once that turn ends, and a turn it was
//!   told to stop keeps streaming its tail.
//! * **Cut-off replies.** A turn whose reply the output token limit cut off is
//!   answered with a bare `end_turn`; the reason is read off Kimi's session log
//!   ([`cut_off_stop`]).

use std::collections::HashMap;

use agent_client_protocol::schema::v1::{ContentBlock, ToolCallContent};
use serde_json::Value;

use super::{
    AcpDialect, BoxFuture, ClientCapabilityExtras, DialectState, HandshakeFlag, InitInfo,
    RawFrame, SharedState, Spawn, ToolEdit, ToolFrame, TurnFlag, TurnFrame,
};
use crate::acp::session_state::SessionState;
use crate::acp::types::{AcpEvent, SessionNotice};
use crate::models::agent::AgentType;

pub struct KimiCode;

impl AcpDialect for KimiCode {
    /// Where this launch keeps its sessions, for [`cut_off_stop`]: the built-in
    /// only, as codeg knows no custom agent's own store.
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        if spawn.agent.is_custom() {
            return false;
        }
        state.kimi_sessions_dir = Some(
            crate::parsers::kimi_code::resolve_kimi_code_home_dir_for_env(
                &crate::parsers::AgentEnv::from_overrides(spawn.runtime_env.clone()),
            )
            .join("sessions"),
        );
        true
    }

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        // Kimi reads `session.notices` alone of `clientCapabilities.session`
        // (2.9.0, `AcpSession`'s `notices` flag), and uses it for a model
        // request it is about to retry (from 2.11.0 also to say that its
        // experimental `auto_review` is unavailable). With it, each retry is a
        // `warning` notice, which `session_notice` turns into the retry
        // banner; without it, the same text is a reply chunk ("Model request
        // failed; retrying (attempt N) · in 1s · rate_limit · 429 · …"),
        // spliced into the live reply and absent from `wire.jsonl`, so gone
        // again on reopen (`retryingToSessionUpdate` in its
        // `acp-server/src/events-map.ts`). Kimi implements no compaction
        // capability.
        extras.session_notices = true;
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        // Kimi loads `~/.kimi-code/mcp.json` (`mcpServers`) at launch, which
        // codeg's MCP settings UI manages, so forwarding the same servers on
        // the wire would register them twice. A custom agent of the family
        // has no file codeg manages for it, so it was sent none either way.
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        let titles = memory.get_or_default::<KimiToolTitles>();
        let edit = if frame.opening {
            if let (Some(title), Some(status)) = (frame.title, frame.status) {
                titles.open(frame.tool_call_id, title, status);
            }
            ToolEdit::default()
        } else {
            update_edit(titles, &frame)
        };
        Some(Box::pin(std::future::ready(edit)))
    }

    fn session_notice(&self, notice: &SessionNotice) -> Option<AcpEvent> {
        retry_event(notice)
    }

    fn turn_frame(&self, frame: &RawFrame<'_>) -> Option<TurnFrame> {
        // Kimi 2.9.0 runs a turn of its own for a background task's
        // notification, a cron job (one missed while it was closed included)
        // or a system trigger, and streams it over ACP outside any
        // `session/prompt`. Nothing marks its start — the first frame is its
        // first output — and it ends with a `usage_update` (`onTurnEnded`), as
        // every turn does. Outside a prompt Kimi streams no other turn's
        // output (`dispatchTurnEvent` drops it), and it finishes a
        // `session/load` replay before answering the load.
        match frame.session_update_kind()? {
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update"
            | "plan" => Some(TurnFrame::IdleOutput),
            "usage_update" => Some(TurnFrame::TurnEnd),
            _ => None,
        }
    }

    fn turn_started(&self, memory: &mut DialectState) {
        // A call the canceled turn never settled is not kept for good; a
        // report of it that still arrives after the next turn started keeps
        // the status it shows.
        memory.get_or_default::<KimiToolTitles>().clear();
    }

    fn unreported_stop<'a>(
        &'a self,
        state: &'a SharedState,
        session_id: &'a str,
        turn_started_at_ms: u64,
    ) -> Option<BoxFuture<'a, Option<&'static str>>> {
        Some(Box::pin(cut_off_stop(state, session_id, turn_started_at_ms)))
    }

    fn refuses_prompt_while_busy(&self, error: &agent_client_protocol::Error) -> bool {
        is_turn_busy(error)
    }

    fn turn_flag(&self, flag: TurnFlag) -> bool {
        // A prompt refused for a turn of Kimi's own goes again once that turn
        // ends; and Kimi does not stop a turn on `session/cancel` until it
        // gets there, so what it streams after a Stop is that turn's tail.
        matches!(flag, TurnFlag::ResendsWhenBusy | TurnFlag::StopLeavesTail)
    }
}

/// How long [`cut_off_stop`] waits for Kimi Code to log the end of a turn it has
/// already answered, and how often it looks. Measured on 2.11.0: under 20 ms.
const TURN_LOG_WAIT: std::time::Duration = std::time::Duration::from_millis(300);
const TURN_LOG_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// `max_tokens` for a turn whose reply the output token limit cut off, else
/// `None`.
///
/// Kimi 2.11.0 answers such a prompt with a bare `end_turn`, so a reply that
/// stops mid-sentence read as a finished one, to the user and to a delegation
/// alike. Its session log has the reason
/// (`parsers::kimi_code::newest_turn_was_cut_off`).
async fn cut_off_stop(
    state: &SharedState,
    session_id: &str,
    turn_started_at_ms: u64,
) -> Option<&'static str> {
    let dir = state.read().await.kimi_sessions_dir.clone()?;
    let since = i64::try_from(turn_started_at_ms)
        .ok()
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)?;
    let session = session_id.to_string();
    let cut_off = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + TURN_LOG_WAIT;
        loop {
            let answer = crate::parsers::kimi_code::newest_turn_was_cut_off(&dir, &session, since);
            if answer.is_some() || std::time::Instant::now() >= deadline {
                return answer;
            }
            std::thread::sleep(TURN_LOG_POLL);
        }
    })
    .await;
    matches!(cut_off, Ok(Some(true))).then_some("max_tokens")
}

/// Kimi Code's refusal of a prompt while another turn runs: -32600 with
/// `data.code: "turn.agent_busy"`. The prompt never reached the model. Since
/// 2.9.0 the other turn can be one Kimi started itself (see
/// [`TurnFrame::IdleOutput`]); a turn codeg stopped but Kimi has not wound
/// down yet counts too.
pub fn is_turn_busy(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|data| data.get("code"))
        .and_then(Value::as_str)
        == Some("turn.agent_busy")
}

/// Kimi Code's retry notice as the shared retry banner
/// ([`AcpEvent::TurnRetrying`]), or `None` for any other notice.
///
/// Kimi (2.9.0) sends one `warning` notice per model request it is about to
/// retry (`retryingToSessionUpdate` in its `acp-server/src/events-map.ts`).
/// Its only other notice, "Tool approval review unavailable" (2.11.0, with
/// the experimental `auto_review` on), stays a toast. Retries as toasts would
/// stack one per attempt, since each title names its attempt; the banner is
/// where every other agent's retry goes, and it clears itself when the step
/// streams again.
/// The notice is built from structured fields, which are recovered here:
///
/// - title `Model request failed; retrying (attempt N)`, `N` being Kimi's
///   `nextAttempt`, which counts the first request as 1 — so the first retry
///   is attempt 2, and the banner, which numbers retries, gets `N - 1`;
/// - description: `" · "`-joined `immediately` or `in Ns` (the delay, rounded
///   up to seconds), then the error's name and HTTP status when it has them,
///   then the provider's message (whitespace collapsed, the whole description
///   cut at 240 characters).
///
/// The title is matched whole, so any other notice keeps its toast.
pub fn retry_event(notice: &SessionNotice) -> Option<AcpEvent> {
    let attempt = notice
        .title
        .trim()
        .strip_prefix("Model request failed; retrying (attempt ")?
        .strip_suffix(')')?
        .parse::<u32>()
        .ok()?;
    let description = notice.description.as_deref().unwrap_or_default();
    let mut parts: Vec<&str> = description.split(" · ").collect();
    let retry_delay_ms = match parts.first().copied() {
        Some("immediately") => Some(0),
        Some(delay) => delay
            .strip_prefix("in ")
            .and_then(|delay| delay.strip_suffix('s'))
            .and_then(|secs| secs.parse::<u64>().ok())
            .map(|secs| secs.saturating_mul(1000)),
        None => None,
    };
    if retry_delay_ms.is_some() {
        parts.remove(0);
    }
    // The error's name (an identifier such as `rate_limit`) and status (an
    // HTTP code), each present only when Kimi has it.
    let is_status = |part: &str| part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit());
    let is_name = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
    };
    let mut name = None;
    if parts.len() > 1 && is_name(parts[0]) && !is_status(parts[0]) {
        name = Some(parts.remove(0));
    }
    let mut error_status = None;
    if parts.len() > 1 && is_status(parts[0]) {
        error_status = parts.remove(0).parse::<i64>().ok();
    }
    let message = parts.join(" · ").trim().to_string();
    let message = if message.is_empty() {
        name.unwrap_or_default().to_string()
    } else {
        message
    };
    Some(AcpEvent::TurnRetrying {
        message,
        error_status,
        attempt: Some(attempt.saturating_sub(1)),
        max_retries: None,
        retry_delay_ms,
        echoed_in_reply: false,
        echoed_text: None,
    })
}

/// The edit of a `tool_call_update`: the plan-review status fix, and the
/// call's own title back on the frame that settles a call a status stood in
/// for.
fn update_edit(titles: &mut KimiToolTitles, frame: &ToolFrame<'_>) -> ToolEdit {
    let mut edit = ToolEdit::default();
    // Read before anything else looks at the frame.
    let status_frame = is_status_frame(frame);
    let mut status = frame.status;
    // An answered plan review settles `failed` whatever the user chose,
    // through 2.7.3; from 2.8.0 only a non-approval does.
    if plan_review_misreported_failure(titles.own(frame.tool_call_id), frame) {
        edit.status = Some("completed");
        status = Some("completed");
    }
    let title = titles.update(
        frame.tool_call_id,
        status_frame,
        frame.title.map(str::to_string),
        status,
    );
    // A frame with a title keeps it (a status shows as sent); only a frame
    // without one is given the call's own back.
    if frame.title.is_none() {
        edit.shown_title = title;
    }
    edit
}

/// Whether a Kimi Code `tool_call_update` reports the call's progress rather
/// than revising the call.
///
/// Kimi's ACP server sends each `status` progress report of a tool as an
/// update that carries a `title` and nothing else, the status text standing in
/// for the call's own title (`toolProgressToSessionUpdate` in its
/// `events-map.ts`, which "refreshes the tool card title"). Every other update
/// it sends for a call carries a status as well, and the one that settles the
/// call carries no title at all. These statuses come from an MCP call that has
/// to reconnect ("MCP connection lost — reconnecting…", which 2.5.2 sends on
/// every call to a tool whose server came back with a changed definition),
/// from an MCP server's `authenticate` tool (the URL to open, then
/// "Authorized — reconnecting <server>…"), and from a `TaskOutput` call that
/// waits for a background task ("Waiting 5s / 20s · 1 background task still
/// running", once a second; 2.11.0, before it `WaitFor` behind a flag).
pub fn is_status_frame(frame: &ToolFrame<'_>) -> bool {
    !frame.opening
        && frame.title.is_some()
        && frame.status.is_none()
        && frame.kind.is_none()
        && frame.name.is_none()
        && frame.content.is_none()
        && frame.locations.is_none()
        && frame.raw_input.is_none()
        && frame.raw_output.is_none()
}

/// A Kimi Code tool call's own title, and whether a status shows on its card
/// in its place.
struct KimiToolTitle {
    own: String,
    status_shown: bool,
}

/// The titles of the Kimi Code tool calls in flight on a connection, kept in
/// the connection's [`DialectState`].
///
/// A status (see [`is_status_frame`]) still shows on the card while the call
/// runs: it can be the only place Kimi says what the call waits for, such as
/// the URL to open for an MCP server's sign-in. But Kimi never puts the call's
/// own title back, so the card would keep the status once the call was done,
/// and the frontend, which tells a live call's tool from its title
/// (`inferLiveToolName`), would stop recognising it: an MCP call that had to
/// reconnect ended as a generic card titled "MCP connection lost —
/// reconnecting…" until the conversation was reopened. So the frame that
/// settles such a call brings its own title back.
///
/// Dropped at a final status, and cleared at turn start, so a call the
/// canceled turn never settled is not kept for good.
#[derive(Default)]
pub struct KimiToolTitles {
    calls: HashMap<String, KimiToolTitle>,
}

impl KimiToolTitles {
    /// The opening `tool_call` of a call: its title is the call's own.
    fn open(&mut self, tool_call_id: &str, title: &str, status: &str) {
        if is_settled_status(Some(status)) {
            self.calls.remove(tool_call_id);
        } else {
            self.calls.insert(
                tool_call_id.to_string(),
                KimiToolTitle {
                    own: title.to_string(),
                    status_shown: false,
                },
            );
        }
    }

    /// The title to send with a call's `tool_call_update`: the frame's own,
    /// except that a frame settling a call whose card shows a status brings
    /// the call's own title back.
    fn update(
        &mut self,
        tool_call_id: &str,
        status_frame: bool,
        title: Option<String>,
        status: Option<&str>,
    ) -> Option<String> {
        let settled = is_settled_status(status);
        let title = match title {
            Some(text) if status_frame => {
                if let Some(call) = self.calls.get_mut(tool_call_id) {
                    call.status_shown = true;
                }
                Some(text)
            }
            Some(own) => {
                if let Some(call) = self.calls.get_mut(tool_call_id) {
                    call.own.clone_from(&own);
                    call.status_shown = false;
                } else if !settled {
                    self.calls.insert(
                        tool_call_id.to_string(),
                        KimiToolTitle {
                            own: own.clone(),
                            status_shown: false,
                        },
                    );
                }
                Some(own)
            }
            None if settled => self
                .calls
                .get(tool_call_id)
                .filter(|call| call.status_shown)
                .map(|call| call.own.clone()),
            None => None,
        };
        if settled {
            self.calls.remove(tool_call_id);
        }
        title
    }

    /// The own title of a Kimi call still in flight.
    fn own(&self, tool_call_id: &str) -> Option<&str> {
        self.calls.get(tool_call_id).map(|call| call.own.as_str())
    }

    fn clear(&mut self) {
        self.calls.clear();
    }

    /// How many calls are tracked.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.calls.len()
    }
}

/// Whether a tool call's (lower-cased) status ends it.
fn is_settled_status(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "failed" | "cancelled" | "error"))
}

/// The title Kimi Code gives an `ExitPlanMode` call once its plan is shown
/// for review (the opening frame is titled with the tool's name).
pub const EXIT_PLAN_MODE_REVIEW_TITLE: &str = "Presenting plan and exiting plan mode";

/// Whether a Kimi Code frame settles an `ExitPlanMode` call `failed` although
/// the review's own answer was not an error.
///
/// 2.6.0 and 2.6.1 (and, by its unchanged source, 2.6.2) settle every
/// answered plan review `failed`: their tool executor turns the review's
/// answer into a veto, so approving the plan,
/// dismissing the review or asking for a revision ends the call exactly like
/// a rejection, and the plan card would show an approved plan as an error.
/// Only the wording of the result still tells them apart (see
/// [`crate::parsers::kimi_code::kimi_plan_review_kept_ok`], which history
/// applies to the same calls), so such a frame is forwarded as `completed`.
/// From 2.8.0 an approved plan settles `completed` by itself; a dismissed
/// review still settles `failed`.
/// `own_title` is the call's own title as [`KimiToolTitles`] tracks it.
pub fn plan_review_misreported_failure(own_title: Option<&str>, frame: &ToolFrame<'_>) -> bool {
    if frame.status != Some("failed")
        || !matches!(
            own_title,
            Some(crate::parsers::kimi_code::KIMI_EXIT_PLAN_MODE_TOOL | EXIT_PLAN_MODE_REVIEW_TITLE)
        )
    {
        return false;
    }
    let content_text = || {
        frame.content?.iter().find_map(|item| match item {
            ToolCallContent::Content(c) => match &c.content {
                ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            },
            _ => None,
        })
    };
    frame
        .raw_output
        .as_ref()
        .and_then(Value::as_str)
        .or_else(content_text)
        .is_some_and(crate::parsers::kimi_code::kimi_plan_review_kept_ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::{dialect_for, Generic};
    use serde_json::Map;

    #[test]
    fn a_kimi_agent_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::KimiCode).name(),
            std::any::type_name::<KimiCode>()
        );
    }

    #[test]
    fn notices_are_asked_for_and_nothing_else() {
        let mut extras = ClientCapabilityExtras::default();
        KimiCode.client_capabilities(&mut extras);
        assert!(extras.session_notices);
        assert!(!extras.session_compaction);
        assert!(!extras.elicitation_form);
        assert!(extras.meta.is_empty());
    }

    #[test]
    fn kimi_reads_its_own_mcp_file_and_takes_the_wire() {
        for agent in [AgentType::KimiCode, AgentType::Custom("my-kimi")] {
            assert!(KimiCode.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, agent, None));
            assert!(!KimiCode.handshake_flag(HandshakeFlag::NoWireMcp, agent, None));
        }
    }

    fn notice(title: &str, description: Option<&str>) -> SessionNotice {
        SessionNotice {
            severity: "warning".to_string(),
            title: title.to_string(),
            description: description.map(str::to_string),
        }
    }

    /// Kimi Code 2.9.0's retry notices, as captured from a fake gateway
    /// answering 429 and 500, become the retry banner; anything else Kimi
    /// might send as a notice stays a notice.
    #[test]
    fn kimi_retry_notice_becomes_the_retry_banner() {
        let banner = |n: &SessionNotice| match KimiCode.session_notice(n) {
            Some(AcpEvent::TurnRetrying {
                message,
                error_status,
                attempt,
                max_retries,
                retry_delay_ms,
                ..
            }) => (message, error_status, attempt, max_retries, retry_delay_ms),
            other => panic!("retry banner expected, got {other:?}"),
        };

        let rate_limited = notice(
            "Model request failed; retrying (attempt 2)",
            Some(
                "in 1s · rate_limit · 429 · Rate limit reached for requests per min. \
                 Please try again in 1s.",
            ),
        );
        assert_eq!(
            banner(&rate_limited),
            (
                "Rate limit reached for requests per min. Please try again in 1s.".to_string(),
                Some(429),
                Some(1),
                None,
                Some(1000),
            )
        );

        // No status, an immediate retry, and a message that itself holds the
        // separator.
        let bare = notice(
            "Model request failed; retrying (attempt 4)",
            Some("immediately · api_error · upstream · reset"),
        );
        assert_eq!(
            banner(&bare),
            ("upstream · reset".to_string(), None, Some(3), None, Some(0))
        );

        // Only the name: it stands in for the message.
        let named = notice(
            "Model request failed; retrying (attempt 2)",
            Some("in 3s · network"),
        );
        assert_eq!(
            banner(&named),
            ("network".to_string(), None, Some(1), None, Some(3000))
        );

        // Not a retry, or not Kimi: the notice keeps its toast.
        assert!(KimiCode.session_notice(&notice("Config warning", None)).is_none());
        assert!(dialect_for(AgentType::Codex).session_notice(&rate_limited).is_none());
        assert!(Generic.session_notice(&rate_limited).is_none());
    }

    /// A notice that carries a sign-in link (an MCP server's OAuth URL, say)
    /// is no retry: it stays a notice, which the frontend shows with the link
    /// clickable.
    #[test]
    fn a_sign_in_notice_keeps_its_link_as_a_notice() {
        let sign_in = notice(
            "Open this URL in your browser to authorize \"linear\"",
            Some("https://mcp.linear.app/authorize?client_id=codeg&state=abc"),
        );
        assert!(KimiCode.session_notice(&sign_in).is_none());
    }

    fn update<'a>(params: &'a Value) -> RawFrame<'a> {
        RawFrame {
            method: "session/update",
            params,
        }
    }

    #[test]
    fn kimi_frames_read_as_turns_of_its_own() {
        let frame = |kind: &str| {
            serde_json::json!({"sessionId": "s1", "update": {"sessionUpdate": kind}})
        };
        for kind in [
            "agent_message_chunk",
            "agent_thought_chunk",
            "tool_call",
            "tool_call_update",
            "plan",
        ] {
            let params = frame(kind);
            assert_eq!(
                KimiCode.turn_frame(&update(&params)),
                Some(TurnFrame::IdleOutput),
                "{kind}"
            );
        }
        let usage = frame("usage_update");
        assert_eq!(KimiCode.turn_frame(&update(&usage)), Some(TurnFrame::TurnEnd));
        let commands = frame("available_commands_update");
        assert_eq!(KimiCode.turn_frame(&update(&commands)), None);
        let bare = serde_json::json!({"sessionId": "s1"});
        assert_eq!(KimiCode.turn_frame(&update(&bare)), None);
        assert_eq!(Generic.turn_frame(&update(&usage)), None);
    }

    #[test]
    fn a_busy_refusal_is_resent_and_a_stopped_turn_leaves_a_tail() {
        let busy = agent_client_protocol::Error::new(
            -32600,
            "Invalid request: another turn is already in progress",
        )
        .data(serde_json::json!({"code": "turn.agent_busy"}));
        let stale =
            agent_client_protocol::Error::new(-32600, "Session was updated by another client.")
                .data(serde_json::json!({"code": "session.stale"}));
        assert!(KimiCode.refuses_prompt_while_busy(&busy));
        assert!(!KimiCode.refuses_prompt_while_busy(&stale));
        assert!(!KimiCode.refuses_prompt_while_busy(&agent_client_protocol::Error::new(
            -32600, "busy"
        )));
        assert!(!Generic.refuses_prompt_while_busy(&busy));

        assert!(KimiCode.turn_flag(TurnFlag::ResendsWhenBusy));
        assert!(KimiCode.turn_flag(TurnFlag::StopLeavesTail));
        for flag in [
            TurnFlag::JournalsTurnTimings,
            TurnFlag::HoldsCancel,
            TurnFlag::KeepsReplyTail,
            TurnFlag::TracksLastReplyChunk,
            TurnFlag::ReadsTurnFailure,
            TurnFlag::RecordsCompactionCard,
        ] {
            assert!(!KimiCode.turn_flag(flag), "{flag:?}");
        }
    }

    /// The fields of one tool-call frame, owned, for building a
    /// [`ToolFrame`] over.
    #[derive(Default)]
    struct Fields {
        opening: bool,
        name: Option<&'static str>,
        title: Option<&'static str>,
        kind: Option<&'static str>,
        status: Option<&'static str>,
        content: Option<Vec<ToolCallContent>>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        meta: Option<Map<String, Value>>,
    }

    impl Fields {
        fn frame(&mut self, tool_call_id: &'static str) -> ToolFrame<'_> {
            ToolFrame {
                agent: AgentType::KimiCode,
                tool_call_id,
                opening: self.opening,
                name: self.name,
                title: self.title,
                kind: self.kind,
                status: self.status,
                content: self.content.as_deref(),
                locations: None,
                raw_input: &mut self.raw_input,
                raw_output: &mut self.raw_output,
                meta: &mut self.meta,
            }
        }
    }

    fn text(text: &str) -> ToolCallContent {
        serde_json::from_value(serde_json::json!({
            "type": "content",
            "content": {"type": "text", "text": text},
        }))
        .expect("a text content block")
    }

    fn state() -> SharedState {
        std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::acp::session_state::SessionState::new(
                "conn-kimi".to_string(),
                AgentType::KimiCode,
                None,
                "main".to_string(),
                None,
            ),
        ))
    }

    async fn edit_of(fields: &mut Fields, id: &'static str, memory: &mut DialectState) -> ToolEdit {
        let state = state();
        let frame = fields.frame(id);
        let edit = KimiCode
            .tool_frame(frame, &state, memory)
            .expect("Kimi edits every tool-call frame");
        edit.await
    }

    /// Only an update carrying a title and nothing else is a Kimi status.
    #[test]
    fn a_kimi_status_frame_carries_a_title_alone() {
        let mut status = Fields {
            title: Some("MCP connection lost — reconnecting…"),
            ..Fields::default()
        };
        assert!(is_status_frame(&status.frame("c1")));
        let mut revision = Fields {
            title: Some("mcp__resp__ping"),
            status: Some("inprogress"),
            ..Fields::default()
        };
        assert!(!is_status_frame(&revision.frame("c1")));
        let mut settle = Fields {
            status: Some("completed"),
            ..Fields::default()
        };
        assert!(!is_status_frame(&settle.frame("c1")));
        let mut with_output = Fields {
            title: Some("Waiting…"),
            raw_output: Some(Value::from("partial")),
            ..Fields::default()
        };
        assert!(!is_status_frame(&with_output.frame("c1")));
        let mut empty_content = Fields {
            title: Some("Waiting…"),
            content: Some(Vec::new()),
            ..Fields::default()
        };
        assert!(
            !is_status_frame(&empty_content.frame("c1")),
            "an empty content is still content"
        );
        let mut opening = Fields {
            opening: true,
            title: Some("mcp__resp__ping"),
            ..Fields::default()
        };
        assert!(!is_status_frame(&opening.frame("c1")));
    }

    /// A status shown after the call's own title was revised gives way to the
    /// revised title, and a call still open keeps whatever the agent sent.
    #[test]
    fn kimi_tool_titles_follow_the_latest_own_title() {
        let mut titles = KimiToolTitles::default();
        // Opened lazily under the tool's name, then upgraded to its
        // description once the call was dispatched.
        titles.open("c1", "tool", "pending");
        assert_eq!(
            titles.update(
                "c1",
                false,
                Some("Ping the server".to_string()),
                Some("in_progress")
            ),
            Some("Ping the server".to_string())
        );
        assert_eq!(
            titles.update("c1", true, Some("Waiting…".to_string()), None),
            Some("Waiting…".to_string())
        );
        // A frame that carries neither a title nor a final status keeps the
        // status on the card.
        assert_eq!(titles.update("c1", false, None, Some("in_progress")), None);
        assert_eq!(
            titles.update("c1", false, None, Some("failed")),
            Some("Ping the server".to_string())
        );
        // A call opened already settled (a `session/load` replay) is not kept.
        titles.open("c2", "mcp__resp__ping", "completed");
        assert!(titles.calls.is_empty());
    }

    /// The sign-in status of an MCP server's `authenticate` call shows as
    /// sent (the link the card offers is in it), and the frame that settles
    /// the call shows the call's own title again, unrecorded.
    #[tokio::test]
    async fn a_status_shows_as_sent_and_the_settling_frame_brings_the_own_title_back() {
        let mut memory = DialectState::default();
        let mut opening = Fields {
            opening: true,
            title: Some("mcp__linear__authenticate"),
            kind: Some("other"),
            status: Some("pending"),
            content: Some(Vec::new()),
            ..Fields::default()
        };
        let edit = edit_of(&mut opening, "1:call_1", &mut memory).await;
        assert!(edit.shown_title.is_none() && edit.title.is_none() && edit.status.is_none());

        let mut sign_in = Fields {
            title: Some(
                "Open this URL in your browser to authorize \"linear\":\n\nhttps://mcp.linear.app/authorize?state=abc",
            ),
            ..Fields::default()
        };
        let edit = edit_of(&mut sign_in, "1:call_1", &mut memory).await;
        assert!(edit.shown_title.is_none(), "the status shows as sent");
        assert!(edit.title.is_none() && edit.status.is_none() && !edit.drop);

        let mut settle = Fields {
            status: Some("completed"),
            raw_output: Some(Value::from("authorized")),
            ..Fields::default()
        };
        let edit = edit_of(&mut settle, "1:call_1", &mut memory).await;
        assert_eq!(edit.shown_title.as_deref(), Some("mcp__linear__authenticate"));
        assert!(edit.title.is_none(), "never recorded as an override");
        assert_eq!(
            memory.get::<KimiToolTitles>().map(KimiToolTitles::in_flight),
            Some(0)
        );

        // A call no status stood in for settles without a title.
        let mut quiet_open = Fields {
            opening: true,
            title: Some("Bash"),
            status: Some("pending"),
            ..Fields::default()
        };
        edit_of(&mut quiet_open, "1:call_2", &mut memory).await;
        let mut quiet_settle = Fields {
            status: Some("completed"),
            ..Fields::default()
        };
        let edit = edit_of(&mut quiet_settle, "1:call_2", &mut memory).await;
        assert!(edit.shown_title.is_none());
    }

    #[tokio::test]
    async fn a_new_turn_forgets_the_calls_in_flight() {
        let mut memory = DialectState::default();
        let mut opening = Fields {
            opening: true,
            title: Some("mcp__resp__ping"),
            status: Some("pending"),
            ..Fields::default()
        };
        edit_of(&mut opening, "1:call_1", &mut memory).await;
        assert_eq!(
            memory.get::<KimiToolTitles>().map(KimiToolTitles::in_flight),
            Some(1)
        );
        KimiCode.turn_started(&mut memory);
        assert_eq!(
            memory.get::<KimiToolTitles>().map(KimiToolTitles::in_flight),
            Some(0)
        );
    }

    /// An answered plan review that settles `failed` is forwarded
    /// `completed` when its result reads as a success, and kept `failed`
    /// otherwise; another tool keeps its failure.
    #[tokio::test]
    async fn an_answered_plan_review_settles_completed() {
        let approved = "Exited plan mode. Plan mode deactivated. All tools are now available.\nPlan saved to: /p/plan.md\n\n## Approved Plan:\n# Plan\n";
        let rejected = "Plan rejected by user. Plan mode remains active.";
        for (opening_title, result, via_content, expected) in [
            ("ExitPlanMode", approved, false, Some("completed")),
            ("ExitPlanMode", approved, true, Some("completed")),
            (EXIT_PLAN_MODE_REVIEW_TITLE, approved, false, Some("completed")),
            ("ExitPlanMode", rejected, false, None),
            ("Bash", approved, false, None),
        ] {
            let mut memory = DialectState::default();
            let mut opening = Fields {
                opening: true,
                title: Some(opening_title),
                status: Some("pending"),
                ..Fields::default()
            };
            edit_of(&mut opening, "5:call_1", &mut memory).await;
            let mut settle = Fields {
                status: Some("failed"),
                content: Some(vec![text(result)]),
                raw_output: (!via_content).then(|| Value::from(result)),
                ..Fields::default()
            };
            let edit = edit_of(&mut settle, "5:call_1", &mut memory).await;
            assert_eq!(edit.status, expected, "{opening_title}: {result}");
        }
    }

    /// Kimi answers a cut-off reply with a bare `end_turn` and logs the reason
    /// just after, so the turn's end waits for the log.
    #[tokio::test]
    async fn a_cut_off_kimi_reply_ends_the_turn_on_max_tokens() {
        const STARTED_AT_MS: u64 = 1_798_043_904_000;
        let dir = tempfile::tempdir().unwrap();
        let state = state();
        // Not a built-in Kimi: nothing to read, nothing changes.
        assert_eq!(cut_off_stop(&state, "sess", STARTED_AT_MS).await, None);
        state.write().await.kimi_sessions_dir = Some(dir.path().to_path_buf());

        let log = dir.path().join("wd_app/sess/agents/main");
        std::fs::create_dir_all(&log).unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::fs::write(
                log.join("wire.jsonl"),
                concat!(
                    r#"{"type":"context.append_loop_event","agentId":"main","event":{"type":"step.end","turnId":"0","step":1,"finishReason":"max_tokens"},"time":1798043904120}"#,
                    "\n",
                    r#"{"type":"turn.ended","agentId":"main","turnId":0,"reason":"completed","time":1798043904126}"#,
                    "\n",
                ),
            )
            .unwrap();
        });
        let told = KimiCode
            .unreported_stop(&state, "sess", STARTED_AT_MS)
            .expect("Kimi's log is read");
        assert_eq!(told.await, Some("max_tokens"));
        writer.join().unwrap();
        // A later turn that logs nothing keeps its own end.
        assert_eq!(
            cut_off_stop(&state, "sess", STARTED_AT_MS + 1_000).await,
            None
        );
    }

    /// The built-in's own launch decides where its log is; a custom agent of the
    /// family has none codeg knows.
    #[test]
    fn only_the_built_in_kimi_has_a_session_log() {
        let env = std::collections::BTreeMap::from([(
            "KIMI_CODE_HOME".to_string(),
            "/srv/kimi".to_string(),
        )]);
        let seeded = |agent| {
            let mut state = SessionState::new(
                "conn-kimi".to_string(),
                agent,
                None,
                "main".to_string(),
                None,
            );
            KimiCode.seed_session_state(
                &Spawn {
                    agent,
                    family: AgentType::KimiCode,
                    knob_env: &env,
                    runtime_env: &env,
                    cwd: std::path::Path::new("/w"),
                    session_id: None,
                },
                &mut state,
            );
            state.kimi_sessions_dir
        };
        assert_eq!(
            seeded(AgentType::KimiCode),
            Some(std::path::PathBuf::from("/srv/kimi/sessions"))
        );
        assert_eq!(seeded(AgentType::Custom("my-kimi")), None);
    }
}
