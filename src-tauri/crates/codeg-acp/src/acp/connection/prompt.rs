//! Prompt dispatch and turn end: prompt shaping, cancel hold, stop reasons, empty-turn diagnosis, turn retries.

use super::*;

/// Send `_session/async_task/stop` (the AIR async-task control) to stop one
/// background task. Untyped for the same reason as `_session/steering`: an
/// extension method the schema has no typed request for.
///
/// Returns the adapter's `stopped` flag. A missing/non-boolean field reads as
/// `false` rather than raising: the adapter answers `{stopped:false}` for a task
/// it declines to stop, so "no clear yes" and "no" call for the same handling,
/// and a transport-level failure is already an `Err` on the path above.
pub(super) async fn send_stop_async_task_request(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    task_id: &str,
) -> Result<bool, AcpError> {
    let params = serde_json::json!({
        "sessionId": session_id.0.as_ref(),
        "asyncTaskId": task_id,
    });
    let untyped_req = UntypedMessage::new("_session/async_task/stop", params).map_err(|e| {
        AcpError::protocol(format!("Failed to build async task stop request: {e}"))
    })?;
    let raw = cx
        .send_request_to(Agent, untyped_req)
        .block_task()
        .await
        .map_err(|e| AcpError::protocol(format!("Async task stop request failed: {e}")))?;
    Ok(raw
        .get("stopped")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false))
}

/// Append the just-ended turn's observed span to the timing journal (see
/// `crate::turn_timings`). `probe` is `Some((send_stamp, prompt_hash))` only
/// on agents codeg journals for (Cursor) and is consumed on the first
/// journaling terminal path, so a turn appends at most one line.
///
/// ONLY cleanly completed turns are journaled — callers gate on the
/// NORMALIZED stop reason (`reason_str == "end_turn"`, which a raw
/// `end_turn` with no agent output does NOT satisfy: it reclassifies to
/// `"empty"` and is excluded). A canceled or empty turn may never have been
/// persisted by Cursor at all, and journaling such a phantom re-opens the
/// misassignment the parser's guards exist to prevent: a later same-hash
/// store turn could pair with the phantom's line even across non-contiguous
/// positions (Codex review R4-2). An unjournaled-but-persisted turn
/// mid-session merely stops the reverse walk (older turns lose their
/// clocks); when such turns make up the session's TAIL, the second accepted
/// residual in `turn_timings`' module docs applies (a stale journal tail can
/// hash-collide with the store's newest turn).
///
/// The append is queued to the journal's single-writer thread and awaited
/// with a short timeout: the normal case lands in microseconds BEFORE the
/// TurnComplete emit (so the post-turn reparse deterministically sees it),
/// while a hung filesystem blocks neither the turn loop nor any Tokio pool —
/// the queued job just lands late (still in order; the FIFO queue is what
/// makes overtaking structurally impossible) or is dropped at the queue cap.
pub(super) async fn journal_turn_span(
    probe: &mut Option<(u64, String, u64)>,
    connection_id: &str,
    session_id: &str,
) {
    let Some((started_at_ms, prompt_sha, ord)) = probe.take() else {
        return;
    };
    let ack = crate::turn_timings::enqueue_turn_timing(
        crate::paths::codeg_turn_timings_root(),
        crate::turn_timings::CURSOR_JOURNAL_AGENT.to_string(),
        session_id.to_string(),
        crate::turn_timings::TurnTiming {
            v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
            ord,
            conn: connection_id.to_string(),
            prompt_sha,
            started_at_ms,
            ended_at_ms: crate::turn_timings::now_epoch_ms(),
        },
    );
    // Determinism window only — a timeout (or a dropped job's closed channel)
    // means the entry lands late or not at all, degrading that turn to a
    // missing footer clock. (See `turn_timings`' module docs for the two
    // narrow accepted residuals where missing lines can shift alignment.)
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), ack).await;
}

/// The single final agent boundary. `delegation_enabled` is this connection's
/// launch verdict, so routing is appended for EVERY agent that received the
/// companion's delegation group — that flag is the only gate, and it is already
/// the injection gate's own verdict (`supports_mcp` + `agent_delivers_wire_mcp`
/// + the delegation feature being on).
///
/// `internal_suffix` (the assistant brief, see [`ConnectionCommand::Prompt`])
/// goes last, after the routing frames.
pub(super) fn prepare_agent_bound_prompt(
    agent_type: AgentType,
    mut blocks: Vec<PromptInputBlock>,
    delegation_enabled: bool,
    internal_suffix: Vec<PromptInputBlock>,
) -> Vec<ContentBlock> {
    append_agent_routes(&mut blocks, delegation_enabled);
    append_assistant_routes(&mut blocks, delegation_enabled);
    blocks.extend(internal_suffix);
    map_prompt_blocks(crate::acp::dialect::dialect_for(agent_type).prompt_blocks(blocks))
}

/// Why a prompt isn't sent that is the command codeg rewinds with, typed by
/// hand: the agent alone would take its messages back, and the page and codeg's
/// transcript would keep them.
pub(super) fn rewinds_by_hand(
    dialect: &dyn crate::acp::dialect::AcpDialect,
    state: &SessionState,
    blocks: &[PromptInputBlock],
) -> Option<String> {
    let Some(PromptInputBlock::Text { text }) = blocks.first() else {
        return None;
    };
    let command = text.trim_start().strip_prefix('/')?;
    let name = command.split(char::is_whitespace).next()?;
    (state.rewind_supported && dialect.rewinds_by_command(name, state)).then(|| {
        format!(
            "/{name} would take messages back from {} alone and leave them here. Edit the \
             message you want to go back to instead.",
            state.agent_type
        )
    })
}

/// Main conversation command loop: wait for frontend commands and process them.
///
/// Map ACP `StopReason` to a stable lowercase string carried in the
/// `TurnComplete` event. Covers all 5 spec variants so non-success reasons
/// (`Refusal`/`MaxTokens`/`MaxTurnRequests`) keep their semantics instead of
/// collapsing to `"unknown"` — the lifecycle subscriber and frontend rely on
/// this distinction. The wildcard arm exists because the upstream enum is
/// `#[non_exhaustive]`.
pub(super) fn stop_reason_to_str(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::Cancelled => "cancelled",
        StopReason::Refusal => "refusal",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurnRequests => "max_turn_requests",
        _ => "unknown",
    }
}

/// How long after the answer to a prompt that a Stop cancelled codeg holds
/// CodeBuddy's next prompt.
///
/// CodeBuddy (2.171.0 through 2.191.6) answers a `session/prompt` that starts
/// within 500 ms of a `session/cancel` it took mid-turn with `cancelled`, and
/// does not run the prompt or keep it in its history (`isCancelBarrierActive`
/// in its ACP view). It arms that barrier while it handles the cancel, before
/// it answers the cancelled prompt, so a prompt sent this long after that
/// answer always starts past it; the extra 100 ms covers the trip to the
/// agent. Without the hold, the queued message codeg sends the moment a Stop
/// ends the turn was answered `cancelled` and lost.
pub(super) const CODEBUDDY_CANCEL_BARRIER: std::time::Duration = std::time::Duration::from_millis(600);

/// Bound the idle hold if the agent never answers its cancelled prompt.
pub(super) const CANCEL_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A cancelled turn whose outstanding responses must settle before the next prompt.
pub(super) struct PendingPromptCancel {
    pub(super) after_answer: std::time::Duration,
    pub(super) cancelled_at: tokio::time::Instant,
    /// When the cancelled prompt was answered, from the task that awaits it.
    pub(super) answered: oneshot::Receiver<tokio::time::Instant>,
}

/// A prompt held back while the previous turn is cancelling. The idle
/// loop keeps reading the agent while it waits, so the cancelled turn's last
/// frames still land there instead of in this prompt's turn.
pub(super) struct HeldPrompt {
    pub(super) command: ConnectionCommand,
    pub(super) cancel: PendingPromptCancel,
    /// When the prompt may go, once known. Kept here because the loop drops
    /// the waiting future whenever it reads an update, and the answer can be
    /// received only once.
    pub(super) release_at: Option<tokio::time::Instant>,
}

/// What the idle loop does with a command it just received.
pub(super) enum Admitted {
    /// Run it now.
    Run(Option<ConnectionCommand>),
    /// A prompt to hold until the previous cancellation settles.
    Held(HeldPrompt),
}

/// Only a prompt is held, and only the first one after a Stop: the hold
/// consumes the pending cancel.
pub(super) fn hold_for_prompt_cancel(
    command: Option<ConnectionCommand>,
    pending: &mut Option<PendingPromptCancel>,
) -> Admitted {
    match command {
        Some(command @ ConnectionCommand::Prompt { .. }) => match pending.take() {
            Some(cancel) => Admitted::Held(HeldPrompt {
                command,
                cancel,
                release_at: None,
            }),
            None => Admitted::Run(Some(command)),
        },
        other => Admitted::Run(other),
    }
}

/// Wait for the cancelled requests and any adapter-specific delay after their answers.
pub(super) async fn wait_out_prompt_cancel(held: &mut HeldPrompt) {
    let release_at = match held.release_at {
        Some(at) => at,
        None => {
            let give_up = held.cancel.cancelled_at + CANCEL_ANSWER_WAIT;
            let at = match tokio::time::timeout_at(give_up, &mut held.cancel.answered).await {
                Ok(Ok(answered_at)) => answered_at + held.cancel.after_answer,
                // Keep the composer usable if the old request never settles.
                Ok(Err(_)) | Err(_) => tokio::time::Instant::now(),
            };
            held.release_at = Some(at);
            at
        }
    };
    tokio::time::sleep_until(release_at).await;
}

/// What a single turn was observed to produce. Scoped to one turn and reset at
/// each turn start.
///
/// This exists because `EndTurn` with no output is ambiguous: it can be a real
/// agent-side failure, a turn whose output codeg failed to parse, or a
/// legitimately output-free command turn. Distinguishing them needs more than
/// the single "did we see output" bit this replaces.
#[derive(Debug, Default)]
pub(super) struct TurnOutputProbe {
    /// Real agent output: reply text, thinking, or a tool call.
    pub(super) saw_agent_output: bool,
    /// A `SessionUpdate` arrived, but a metadata-only one (plan, mode, usage,
    /// user echo, …).
    pub(super) saw_metadata_update: bool,
    /// `session/update`s whose params did not deserialize (schema drift) — the
    /// output may well have been there; codeg could not read it.
    pub(super) dropped: u32,
    /// First drop's *already-redacted* summary. Redaction happens here, at
    /// capture time, so nothing downstream can hold plaintext — parser errors
    /// inline the offending value, and that value comes off the
    /// `session/update` channel (prompt text, file contents, tool args).
    pub(super) first_drop: Option<String>,
    /// `StderrTail` write position at turn start, so the diagnosis can scope
    /// stderr to this turn.
    pub(super) stderr_mark: u64,
    /// Antigravity only: the turn's last few reply chunks, whole and trimmed.
    /// agy tells a dead executor as ONE chunk holding its account, so a
    /// failure read off the trajectory whose words match one of these was
    /// streamed as reply text (`SessionFailureRecord::echoed_in_reply`).
    /// Only the tail matters: the account is the turn's last words but for a
    /// citation notice.
    pub(super) antigravity_chunks: std::collections::VecDeque<String>,
    /// Under [`crate::acp::dialect::TurnFlag::TracksLastReplyChunk`] (ZCode):
    /// the turn's last reply chunk, trimmed, which tells a failed turn the
    /// agent ended `end_turn` (see [`crate::acp::dialect::AcpDialect::stop_reason`]),
    /// and whether reply text came before it.
    pub(super) last_reply_chunk: Option<String>,
    pub(super) earlier_reply: bool,
}

impl TurnOutputProbe {
    pub(super) fn new(stderr_mark: u64) -> Self {
        Self {
            stderr_mark,
            ..Default::default()
        }
    }

    pub(super) fn note_update(&mut self, agent_type: AgentType, update: &SessionUpdate) {
        if is_agent_output_update(update) {
            self.saw_agent_output = true;
        } else {
            self.saw_metadata_update = true;
        }
        let dialect = crate::acp::dialect::dialect_for(agent_type);
        if dialect.turn_flag(crate::acp::dialect::TurnFlag::KeepsReplyTail) {
            if let SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) = update
            {
                if self.antigravity_chunks.len() == ANTIGRAVITY_CHUNKS_KEPT {
                    self.antigravity_chunks.pop_front();
                }
                self.antigravity_chunks
                    .push_back(text.text.trim().to_string());
            }
        }
        if dialect.turn_flag(crate::acp::dialect::TurnFlag::TracksLastReplyChunk) {
            if let SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) = update
            {
                let text = text.text.trim().to_string();
                if text.is_empty() {
                    return;
                }
                // The bridge's own notices (a retry, a queued prompt, a sandbox
                // hint, …) come as reply chunks too; they are not the model's
                // reply. ZCode is the one dialect that keeps the last chunk,
                // so the notices are its bridge's.
                if self
                    .last_reply_chunk
                    .as_deref()
                    .is_some_and(|last| !crate::acp::dialect::zcode::is_bridge_notice(last))
                {
                    self.earlier_reply = true;
                }
                self.last_reply_chunk = Some(text);
            }
        }
    }

    /// The one of the turn's last reply chunks that told `failure`, whole.
    ///
    /// The retired standalone server worded its account as `failure.text`.
    /// `agy acp` sends `\n⚠ <words>\n`, the words starting with what it stored
    /// (`failure.told`): the raw executor error, or a sentence of its own that
    /// a link or the raw error may follow.
    pub(super) fn told(&self, failure: &crate::parsers::antigravity::TurnFailure) -> Option<&str> {
        let (text, told) = (failure.text.trim(), failure.told.trim());
        self.antigravity_chunks
            .iter()
            .rev()
            .map(String::as_str)
            .find(|chunk| {
                (!text.is_empty() && *chunk == text)
                    || (!told.is_empty()
                        && chunk
                            .strip_prefix('⚠')
                            .is_some_and(|words| words.trim_start().starts_with(told)))
            })
    }

    pub(super) fn note_dropped(&mut self, error: &impl std::fmt::Display) {
        self.dropped += 1;
        if self.first_drop.is_none() {
            self.first_drop = Some(summarize_parser_error(&error.to_string()));
        }
    }
}

/// How many trailing reply chunks [`TurnOutputProbe`] keeps for Antigravity.
pub(super) const ANTIGRAVITY_CHUNKS_KEPT: usize = 4;

/// Why a turn ended with `EndTurn` but no agent output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EmptyTurnCause {
    /// codeg dropped updates it could not parse — the agent may well have
    /// replied; we just couldn't read it.
    ProtocolMismatch,
    /// Only metadata arrived. Observational only: this is NOT proof the turn
    /// was harmless — a real failure can follow a plan or usage update.
    MetadataOnly,
    /// Nothing arrived at all.
    NoOutput,
}

impl EmptyTurnCause {
    pub(super) fn code(self) -> &'static str {
        match self {
            // Unchanged from before this split, so old clients and replayed
            // snapshots still localize the common case.
            EmptyTurnCause::NoOutput => "turn_failed_empty",
            EmptyTurnCause::ProtocolMismatch => "turn_failed_empty_protocol",
            EmptyTurnCause::MetadataOnly => "turn_failed_empty_metadata",
        }
    }

    pub(super) fn message(self, agent_type: AgentType) -> String {
        match self {
            EmptyTurnCause::NoOutput => {
                format!("{agent_type} ended the turn without producing any response.")
            }
            EmptyTurnCause::ProtocolMismatch => format!(
                "{agent_type} produced output that codeg could not parse — \
                 the agent version may not match the protocol."
            ),
            EmptyTurnCause::MetadataOnly => format!(
                "{agent_type} sent only status updates this turn and no reply."
            ),
        }
    }
}

/// A diagnosed empty turn: its cause plus the redacted evidence behind it.
#[derive(Debug, Clone)]
pub(crate) struct EmptyTurnReport {
    pub(super) cause: EmptyTurnCause,
    pub(super) details: Option<String>,
}

/// Classify an empty turn. `ProtocolMismatch` wins over `MetadataOnly`: "we
/// couldn't read the output" is a stronger signal than "we only saw metadata",
/// and it changes where the user should look.
pub(super) fn diagnose_empty_turn(probe: &TurnOutputProbe) -> EmptyTurnCause {
    if probe.dropped > 0 {
        EmptyTurnCause::ProtocolMismatch
    } else if probe.saw_metadata_update {
        EmptyTurnCause::MetadataOnly
    } else {
        EmptyTurnCause::NoOutput
    }
}

/// Max stderr lines quoted in an error's `details`.
pub(super) const EMPTY_TURN_STDERR_LINES: usize = 12;
/// Max bytes of stderr quoted in an error's `details`.
pub(super) const EMPTY_TURN_STDERR_BYTES: usize = 900;
/// Overall cap on `details`.
pub(super) const MAX_DETAILS_BYTES: usize = 1200;

/// Assemble the user-facing evidence for an empty turn: what we failed to
/// parse, and what the agent printed to stderr.
///
/// Every fragment is already redacted at its source (`TurnOutputProbe` for
/// parser errors, `StderrTail` for stderr), so this only formats.
pub(super) fn build_empty_turn_details(probe: &TurnOutputProbe, stderr_tail: &StderrTail) -> Option<String> {
    let mut sections: Vec<String> = Vec::new();

    if probe.dropped > 0 {
        let mut line = format!("dropped {} unreadable update(s)", probe.dropped);
        if let Some(summary) = &probe.first_drop {
            line.push_str(&format!("; first: {summary}"));
        }
        sections.push(line);
    }

    let tail = stderr_tail.tail_since(
        probe.stderr_mark,
        EMPTY_TURN_STDERR_LINES,
        EMPTY_TURN_STDERR_BYTES,
    );
    if !tail.is_empty() {
        let scope = match tail.scope {
            TailScope::ThisTurn => "this turn",
            TailScope::Recent => "recent",
        };
        let mut block = format!("stderr ({scope}, last {} lines):", tail.lines.len());
        for line in &tail.lines {
            block.push_str("\n  ");
            block.push_str(line);
        }
        sections.push(block);
    }

    if sections.is_empty() {
        return None;
    }
    let joined = sections.join("\n");
    if joined.len() <= MAX_DETAILS_BYTES {
        return Some(joined);
    }
    let end = joined
        .char_indices()
        .take_while(|(i, c)| i + c.len_utf8() <= MAX_DETAILS_BYTES)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    Some(format!("{}…", &joined[..end]))
}

/// Resolve a turn's final stop reason and, when it is `"empty"`, the diagnosis
/// behind it.
///
/// **Pure.** It emits nothing, records nothing, and cancels nothing — the turn
/// exit keeps its side effects (the error toast, the journal, `record_turn_end`)
/// in place, in the order it needs them.
pub(super) fn finish_turn_reason<'a>(
    probe: &TurnOutputProbe,
    raw_reason_str: &'a str,
    stderr_tail: &StderrTail,
) -> (&'a str, Option<EmptyTurnReport>) {
    if raw_reason_str != "end_turn" || probe.saw_agent_output {
        return (raw_reason_str, None);
    }
    let cause = diagnose_empty_turn(probe);
    let details = build_empty_turn_details(probe, stderr_tail);
    ("empty", Some(EmptyTurnReport { cause, details }))
}

/// Build an `AcpEvent::Error` for a non-success stop reason so the user gets a
/// toast instead of a silent transition to `PendingReview`. Returns `None` for
/// `end_turn` (success) and `cancelled` (already user-driven).
///
/// `Refusal` is included because OpenCode (and similar agents) map backend /
/// gateway errors to `Refusal` per the ACP spec gap — see
/// <https://shashikantjagtap.net/openclaw-acp-what-coding-agent-users-need-to-know-about-protocol-gaps/>.
/// `empty` is a synthesized reason emitted by `run_conversation_loop` when the
/// agent reports `EndTurn` without producing any agent output; `empty` carries
/// an `EmptyTurnReport` that refines the code and attaches redacted evidence.
/// `auth_required` is the other synthesized reason: the agent REJECTED the
/// prompt with ACP's -32000 instead of ending the turn, which asks the user to
/// sign in and retry rather than reporting anything wrong with the turn itself.
pub(crate) fn turn_failure_error_event(
    reason_str: &str,
    agent_type: AgentType,
    empty: Option<&EmptyTurnReport>,
) -> Option<AcpEvent> {
    let (code, message, details) = match reason_str {
        "refusal" => (
            "turn_failed_refusal",
            format!("{agent_type} refused to continue this turn."),
            None,
        ),
        "max_tokens"
            if crate::acp::dialect::dialect_for(agent_type)
                .turn_flag(crate::acp::dialect::TurnFlag::MaxTokensIsFullContext) =>
        {
            (
                "turn_failed_context_full",
                format!(
                    "{agent_type} stopped because this conversation no longer fits the model's \
                     context window. Start a new conversation to continue."
                ),
                None,
            )
        }
        "max_tokens" => (
            "turn_failed_max_tokens",
            format!(
                "{agent_type} hit the model's output token limit, so its reply was cut off. \
                 Send a message to continue."
            ),
            None,
        ),
        "max_turn_requests" => (
            "turn_failed_max_turn_requests",
            format!("{agent_type} reached the maximum number of allowed requests for this turn."),
            None,
        ),
        "unknown" => (
            "turn_failed_unknown",
            format!("{agent_type} ended the turn with an unrecognized stop reason."),
            None,
        ),
        "auth_required" => (
            "turn_failed_auth_required",
            format!("{agent_type} needs you to sign in again before it can run this turn."),
            None,
        ),
        "empty" => {
            // A missing report can only happen on a path that didn't run the
            // diagnosis; fall back to the pre-split behavior rather than
            // dropping the error entirely.
            let cause = empty.map(|r| r.cause).unwrap_or(EmptyTurnCause::NoOutput);
            (
                cause.code(),
                cause.message(agent_type),
                empty.and_then(|r| r.details.clone()),
            )
        }
        _ => return None,
    };
    Some(AcpEvent::Error {
        message,
        agent_type: agent_type.to_string(),
        code: Some(code.to_string()),
        details,
        // Non-terminal: this Error is paired with a `TurnComplete`
        // carrying the same stop reason. The connection stays alive and
        // the broker's pending entry is drained by `complete_call` with
        // the correct child-side mapping (`ChildRefusal` /
        // `ChildMaxTokens` / …). See F1 in the v0.14.3 sub-agent
        // delegation post-mortem.
        terminal: false,
    })
}

/// The evidence for a `max_tokens` stop: the model and thinking level it ran
/// with, and how full the context was, which tells a small output cap from a
/// full context window (issue #1567). The output cap itself is not on the wire.
fn token_limit_details(state: &SessionState) -> String {
    let mut lines = vec!["stop reason: max_tokens".to_string()];
    let options = state.config_options.as_deref().unwrap_or_default();
    for (label, category) in [("model", "model"), ("thinking level", "thought_level")] {
        if let Some(value) = current_select_value(options, category) {
            lines.push(format!("{label}: {value}"));
        }
    }
    if let Some(usage) = state.usage.as_ref().filter(|usage| usage.size > 0) {
        lines.push(format!(
            "context: {} of {} tokens ({:.0}%)",
            usage.used,
            usage.size,
            usage.used as f64 / usage.size as f64 * 100.0
        ));
    }
    lines.join("\n")
}

/// Emit the [`turn_failure_error_event`] of a turn that ended on `reason_str`,
/// if that is a failure.
pub(super) async fn emit_turn_failure(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    reason_str: &str,
    agent_type: AgentType,
    empty: Option<&EmptyTurnReport>,
) {
    let Some(mut event) = turn_failure_error_event(reason_str, agent_type, empty) else {
        return;
    };
    if reason_str == "max_tokens" {
        if let AcpEvent::Error { details, .. } = &mut event {
            let snapshot = state.read().await;
            *details = Some(token_limit_details(&snapshot));
        }
    }
    emit_with_state(state, emitter, event).await;
}

/// What a frame says about a turn the agent runs on its own (Kimi Code's and
/// GitHub Copilot's, see their dialects).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KimiIdleFrame {
    /// Turn output: the first one outside a prompt opens such a turn.
    Output,
    /// The frame the agent ends every turn with.
    TurnEnd,
}

/// Read a frame for [`KimiIdleFrame`], as the agent's dialect reads it
/// ([`crate::acp::dialect::TurnFrame::IdleOutput`] /
/// [`crate::acp::dialect::TurnFrame::TurnEnd`]).
pub(super) fn kimi_idle_frame(dispatch: &Dispatch, agent_type: AgentType) -> Option<KimiIdleFrame> {
    match raw_frame(dispatch)
        .and_then(|frame| crate::acp::dialect::dialect_for(agent_type).turn_frame(&frame))?
    {
        crate::acp::dialect::TurnFrame::IdleOutput => Some(KimiIdleFrame::Output),
        crate::acp::dialect::TurnFrame::TurnEnd => Some(KimiIdleFrame::TurnEnd),
        _ => None,
    }
}

/// The agent's answer to a `session/prompt`, boxed so a turn can swap in a
/// second send of the same prompt (see [`resend_after_kimi_turn`]).
pub(super) type PromptAnswer = std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = Result<
                    agent_client_protocol::schema::v1::PromptResponse,
                    agent_client_protocol::Error,
                >,
            > + Send,
    >,
>;

/// Send `request` again once the Kimi Code turn that refused it has ended:
/// on the next turn-ending `usage_update` after `since_send` was taken. Should
/// that one end another turn, Kimi refuses again and the wait repeats.
///
/// The turn that holds the prompt dropping the edge (a Stop, the connection
/// going away) answers without sending it.
pub(super) fn resend_after_kimi_turn(
    cx: ConnectionTo<Agent>,
    request: PromptRequest,
    mut since_send: tokio::sync::watch::Receiver<()>,
) -> PromptAnswer {
    Box::pin(async move {
        if since_send.changed().await.is_err() {
            return Err(agent_client_protocol::Error::new(
                -32603,
                "the turn ended before Kimi Code's own turn did; the prompt was not sent again",
            ));
        }
        cx.send_request_to(Agent, request).block_task().await
    })
}

/// How long a turn whose reply is over waits for the answer to its prompt,
/// which says how it ended, when nothing holds that answer back. GitHub Copilot
/// sends it about 2 ms later.
pub(super) const PROMPT_ANSWER_GRACE: std::time::Duration = std::time::Duration::from_millis(300);

/// Done when the turn is, for an agent whose answer to the prompt waits for its
/// background work ([`crate::acp::dialect::TurnFlag::PromptOutlivesReply`]):
/// `over_at` is when the reply was over. With such work running that is now.
/// Without, the answer is due, and the turn goes on without it only when it
/// stays out for [`PROMPT_ANSWER_GRACE`].
///
/// Not while a permission request waits for the user: the conversation waits
/// for an answer then. One that comes in at the last moment outlives the turn
/// ([`end_turn_over_permissions`]).
pub(super) async fn reply_ended(
    over_at: Option<tokio::time::Instant>,
    state: &Arc<RwLock<SessionState>>,
    perms: &PendingPermissions,
) {
    let Some(over_at) = over_at else {
        return std::future::pending().await;
    };
    if state.read().await.background_outstanding == 0 {
        tokio::time::sleep_until(over_at + PROMPT_ANSWER_GRACE).await;
    }
    while !perms.lock().await.responders.is_empty() {
        tokio::time::sleep(PROMPT_ANSWER_GRACE).await;
    }
}

/// The end of a turn whose reply is over while its prompt is still open. The
/// agent's own `answer` is waited for elsewhere: letting go of it would cancel
/// the request, and with it what runs in the background. The usage it reports
/// goes to `late_usage`.
pub(super) fn end_of_reply(
    answer: PromptAnswer,
    late_usage: mpsc::UnboundedSender<agent_client_protocol::schema::v1::Usage>,
) -> PromptAnswer {
    tokio::spawn(async move {
        if let Some(usage) = answer.await.ok().and_then(|answer| answer.usage) {
            let _ = late_usage.send(usage);
        }
    });
    Box::pin(std::future::ready(Ok(
        agent_client_protocol::schema::v1::PromptResponse::new(StopReason::EndTurn),
    )))
}

/// When codeg asks a live Antigravity session to continue a turn that a
/// transient failure ended ([`crate::parsers::antigravity::TransientFailure`]):
/// after each of these delays in turn (see [`AntigravityRetry`]). Once they
/// are spent the failure ends the turn as it did before, 42 seconds later.
/// That bound is what keeps a fault which is no flake from being retried for
/// long.
pub(super) const ANTIGRAVITY_RETRY_DELAYS_MS: [u64; 3] = [2_000, 10_000, 30_000];

#[cfg(not(test))]
pub(super) const ANTIGRAVITY_RETRY_SCHEDULE_MS: &[u64] = &ANTIGRAVITY_RETRY_DELAYS_MS;
/// The loop tests' schedule: as many delays, short, the first still long
/// enough for a Stop to land inside it.
#[cfg(test)]
pub(super) const ANTIGRAVITY_RETRY_SCHEDULE_MS: &[u64] = &[400, 50, 50];

/// One prompt's turn riding out Antigravity's transient failures.
///
/// `agy acp` ends a turn whose executor died on a flake the way it ends any
/// failed turn: one reply chunk telling it, then `end_turn`. The session is
/// alive and its next prompt goes through, so instead of ending the turn on
/// the failure codeg keeps it open and asks the session to continue: the
/// turn's answer becomes a wait ([`Self::wait`]) whose own answer is only a
/// decision, which the turn loop acts on ([`Self::settle`]).
pub(super) struct AntigravityRetry {
    /// Continues sent so far in this turn.
    pub(super) sent: usize,
    /// The continue now waiting: the failure it is for, and the retry banner
    /// marked `echoed_in_reply` that cuts its reply chunk, when one told it.
    pub(super) waiting: Option<(crate::parsers::antigravity::RoundFailure, Option<AcpEvent>)>,
    /// What the wait decided ([`ANTIGRAVITY_CONTINUE_SEND`] or
    /// [`ANTIGRAVITY_CONTINUE_MOVED_ON`]), or nothing yet.
    pub(super) decided: Arc<std::sync::atomic::AtomicU8>,
    /// A wait found the session moved on: no failure read after it is this
    /// turn's to continue (the woken run's, or a round another client
    /// prompted).
    pub(super) moved_on: bool,
}

pub(super) const ANTIGRAVITY_CONTINUE_SEND: u8 = 1;
pub(super) const ANTIGRAVITY_CONTINUE_MOVED_ON: u8 = 2;

/// What the turn loop does once a continue's wait is over.
pub(super) enum AntigravityContinue {
    /// Emit `cut` (if any) and send the continue.
    Send { cut: Option<AcpEvent> },
    /// Send nothing, and end the turn on this failure, or, when a steer
    /// answered the turn meanwhile, on that answer with `cut` emitted first.
    MovedOn {
        round: crate::parsers::antigravity::RoundFailure,
        cut: Option<AcpEvent>,
    },
}

impl AntigravityRetry {
    pub(super) fn new() -> Self {
        Self {
            sent: 0,
            waiting: None,
            decided: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            moved_on: false,
        }
    }

    /// How long to wait before asking the session to continue after `round`,
    /// or `None` when its failure is to end the turn: it is no flake, the
    /// session has moved on from it already (something ran after it, or a
    /// wait found it had), or the continues are spent.
    pub(super) fn next_delay_ms(&self, round: &crate::parsers::antigravity::RoundFailure) -> Option<u64> {
        if round.failure.transient.is_none() || !round.last_step || self.moved_on {
            return None;
        }
        ANTIGRAVITY_RETRY_SCHEDULE_MS.get(self.sent).copied()
    }

    /// The turn's answer while it waits to continue past `round`: see
    /// [`antigravity_continue_wait`].
    pub(super) fn wait(
        &mut self,
        rounds: AntigravityRounds,
        round: crate::parsers::antigravity::RoundFailure,
        cut: Option<AcpEvent>,
        delay_ms: u64,
        stop: CancellationToken,
    ) -> PromptAnswer {
        let position = round.position;
        self.waiting = Some((round, cut));
        self.decided
            .store(0, std::sync::atomic::Ordering::Release);
        antigravity_continue_wait(
            rounds,
            position,
            delay_ms,
            stop,
            Arc::clone(&self.decided),
        )
    }

    /// What to do now that the turn's answer came, when it is a wait's:
    /// `None` for any other answer (an agent's), and for a wait that was
    /// stopped.
    pub(super) fn settle(&mut self) -> Option<AntigravityContinue> {
        let (round, cut) = self.waiting.take()?;
        match self
            .decided
            .swap(0, std::sync::atomic::Ordering::AcqRel)
        {
            ANTIGRAVITY_CONTINUE_SEND => Some(AntigravityContinue::Send { cut }),
            ANTIGRAVITY_CONTINUE_MOVED_ON => {
                self.moved_on = true;
                Some(AntigravityContinue::MovedOn { round, cut })
            }
            _ => None,
        }
    }
}

/// Where a turn's Antigravity failure is read: the session's trajectory,
/// from the round the turn's prompt opened (see
/// `parsers::antigravity::newest_round_failure`).
#[derive(Clone)]
pub(super) struct AntigravityRounds {
    pub(super) dir: PathBuf,
    pub(super) session_id: String,
    pub(super) since: chrono::DateTime<chrono::Utc>,
}

impl AntigravityRounds {
    pub(super) async fn of_turn(
        state: &Arc<RwLock<SessionState>>,
        session_id: &str,
        turn_started_at_ms: u64,
    ) -> Option<Self> {
        let dir = state.read().await.antigravity_sessions_dir.clone()?;
        let since = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
            i64::try_from(turn_started_at_ms).ok()?,
        )?;
        Some(Self {
            dir,
            session_id: session_id.to_string(),
            since,
        })
    }

    pub(super) async fn newest_failure(&self) -> Option<crate::parsers::antigravity::RoundFailure> {
        let Self {
            dir,
            session_id,
            since,
        } = self.clone();
        tokio::task::spawn_blocking(move || {
            crate::parsers::antigravity::newest_round_failure(&dir, &session_id, since)
        })
        .await
        .ok()?
    }
}

/// Wait `delay_ms`, then decide whether the Antigravity session is to be
/// asked to continue past the failure at `position`, into `decided`
/// ([`AntigravityRetry::settle`] reads it). Sends nothing itself: the turn
/// loop does, from its own branch, so neither the cut nor the request can
/// hold up a Stop the loop is handling.
///
/// Answers an error when the turn is stopped first (`stop`, the turn's
/// `retry_stop`: a Stop hands this pending answer to a background task), as
/// for a resend the turn dropped. Otherwise a bare `end_turn`, having decided
/// [`ANTIGRAVITY_CONTINUE_SEND`] while that failure is still the newest
/// thing the trajectory holds, or [`ANTIGRAVITY_CONTINUE_MOVED_ON`] once
/// anything ran after it (a sub-agent's message woke the session and it is
/// driving itself again, another client prompted it).
pub(super) fn antigravity_continue_wait(
    rounds: AntigravityRounds,
    position: usize,
    delay_ms: u64,
    stop: CancellationToken,
    decided: Arc<std::sync::atomic::AtomicU8>,
) -> PromptAnswer {
    Box::pin(async move {
        let stopped = || {
            agent_client_protocol::Error::new(
                -32603,
                "the turn was stopped before Antigravity was asked to continue; nothing was sent",
            )
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => return Err(stopped()),
            () = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
        }
        let still_failed = rounds
            .newest_failure()
            .await
            .is_some_and(|round| round.position == position && round.last_step);
        // The read yields: a Stop can have come in meanwhile.
        if stop.is_cancelled() {
            return Err(stopped());
        }
        decided.store(
            if still_failed {
                ANTIGRAVITY_CONTINUE_SEND
            } else {
                ANTIGRAVITY_CONTINUE_MOVED_ON
            },
            std::sync::atomic::Ordering::Release,
        );
        Ok(agent_client_protocol::schema::v1::PromptResponse::new(
            StopReason::EndTurn,
        ))
    })
}

/// What codeg asks a live Antigravity session after a transient failure
/// ([`crate::parsers::antigravity::TRANSIENT_FAILURE_CONTINUE_PROMPT`]).
pub(super) fn antigravity_continue_request(session_id: SessionId) -> PromptRequest {
    PromptRequest::new(
        session_id,
        vec![ContentBlock::Text(
            agent_client_protocol::schema::v1::TextContent::new(
                crate::parsers::antigravity::TRANSIENT_FAILURE_CONTINUE_PROMPT,
            ),
        )],
    )
}

/// A Grok `turn_completed` — the end of a turn as Grok itself reports it, on
/// its private channel: `{prompt_id, stop_reason, usage?, elapsed_ms}`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct GrokTurnCompleted {
    pub(super) prompt_id: Option<String>,
    /// Already in codeg's stop-reason vocabulary (see
    /// `dialect::grok::turns::grok_stop_reason`).
    pub(super) stop_reason: &'static str,
}

/// The end of a turn the agent's dialect reads off `dispatch` (Grok's own
/// `turn_completed`, see `dialect::grok::turns`).
pub(super) fn grok_turn_completed(dispatch: &Dispatch, agent_type: AgentType) -> Option<GrokTurnCompleted> {
    let Some(crate::acp::dialect::TurnFrame::Completed {
        prompt_id,
        stop_reason,
    }) = raw_frame(dispatch)
        .and_then(|frame| crate::acp::dialect::dialect_for(agent_type).turn_frame(&frame))
    else {
        return None;
    };
    Some(GrokTurnCompleted {
        prompt_id,
        stop_reason,
    })
}

/// If this idle-loop frame starts a turn Grok is running on its own, the
/// prompt id to track it by.
///
/// When a background workflow stops, Grok runs a follow-up turn for it in the
/// same process — a prompt it queues itself, never a client `session/prompt`,
/// so no response will ever end it. Only a main-thread chunk opens one
/// (message or thought — that is the first thing a follow-up streams), and
/// only one stamped with a prompt id codeg has not already seen END. A turn
/// Grok announces ([`TurnFrame::Announced`](crate::acp::dialect::TurnFrame))
/// opens there. As for the others:
///
/// * a turn codeg started leaves stragglers on the idle loop whenever the loop
///   picks its response before its last queued frames — those carry the id
///   of that turn, which the active-turn loop remembers as ended;
/// * a turn Grok cancels flushes a chunk AFTER its own `turn_completed`, with
///   no prompt id at all (captured from 1.0.41). Opening on that would start a
///   turn nothing ever ends.
pub(super) fn grok_agent_turn_opener(
    dispatch: &Dispatch,
    agent_type: AgentType,
    cb_state: &mut CodeBuddyLiveState,
) -> Option<String> {
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    let frame = raw_frame(dispatch)?;
    let turns = dialect.agent_turns(&mut cb_state.dialect_state)?;
    let prompt_id = match dialect.turn_frame(&frame)? {
        crate::acp::dialect::TurnFrame::PromptId {
            prompt_id,
            opens: true,
        } => prompt_id,
        crate::acp::dialect::TurnFrame::Announced { prompt_id, message, .. } => {
            turns.announce(&prompt_id, message);
            prompt_id
        }
        _ => return None,
    };
    turns.may_start(&prompt_id).then_some(prompt_id)
}

/// Whether a Grok `turn_completed` ends the agent-initiated turn the idle loop
/// has open. A turn codeg started already ended on its prompt response, so its
/// own `turn_completed` — which can reach the idle loop after that response —
/// must end nothing a second time.
pub(super) fn grok_turn_completed_ends(open: Option<&str>, completed: &GrokTurnCompleted) -> bool {
    match (open, completed.prompt_id.as_deref()) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(open), Some(done)) => open == done,
    }
}

/// Open a turn for one Grok started on its own, BEFORE its first chunk is
/// emitted: out of `Prompting` the frontend drops streamed content, and the
/// transcript promotion that keeps a turn only runs on the way out of it.
///
/// The user's message a turn was announced for
/// ([`TurnFrame::Announced`](crate::acp::dialect::TurnFrame)) moves to it from
/// the turn it was sent into, which is where the agent has it: a fork or an
/// edit goes by that.
///
/// Skipped when a prompt codeg admitted is about to start — Grok queues that
/// prompt behind its own turn, so what it streams now lands in the admitted
/// one instead (see `SessionState::begin_agent_initiated_turn`).
pub(super) async fn open_grok_agent_turn(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    prompt_id: String,
    cb_state: &mut CodeBuddyLiveState,
) {
    if !state.write().await.begin_agent_initiated_turn() {
        return;
    }
    // The same one-turn scope a prompt's turn start resets (see there): a
    // prior turn's background sub-agent must not tick into this one.
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    dialect.turn_started(&mut cb_state.dialect_state);
    if let Some(turns) = dialect.agent_turns(&mut cb_state.dialect_state) {
        turns.start(prompt_id);
    }
    emit_with_state(
        state,
        emitter,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        },
    )
    .await;
    if let Some(turns) = dialect.agent_turns(&mut cb_state.dialect_state) {
        let late = turns.late_note(&state.read().await.feedback).cloned();
        if let Some(item) = late {
            emit_with_state(state, emitter, AcpEvent::FeedbackSubmitted { item }).await;
        }
    }
}

/// End the agent-initiated turn the idle loop has open, if any, the way a
/// prompt's turn ends: the failure `Error` first when the stop reason is one,
/// then `TurnComplete` (drained together with any permission card still up —
/// see the turn loop's exit), then `Connected`. Returns whether a turn was
/// open.
///
/// Its prompt id is remembered as ended, so a chunk Grok flushes after the end
/// can't reopen it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn close_grok_agent_turn(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    perms: &PendingPermissions,
    agent_type: AgentType,
    session_id: &str,
    stop_reason: &str,
    origin: TurnCompletionOrigin,
    cb_state: &mut CodeBuddyLiveState,
) -> bool {
    let closed = crate::acp::dialect::dialect_for(agent_type)
        .agent_turns(&mut cb_state.dialect_state)
        .is_some_and(|turns| turns.finish());
    if !closed {
        return false;
    }
    emit_turn_failure(state, emitter, stop_reason, agent_type, None).await;
    emit_agent_initiated_turn_end(
        state, emitter, perms, agent_type, session_id, stop_reason, origin,
    )
    .await;
    true
}

pub(super) async fn emit_agent_initiated_turn_end(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    perms: &PendingPermissions,
    agent_type: AgentType,
    session_id: &str,
    stop_reason: &str,
    origin: TurnCompletionOrigin,
) {
    end_turn_over_permissions(
        perms,
        state,
        emitter,
        agent_type,
        AcpEvent::TurnComplete {
            origin,
            agents_at_work: false,
            failure: None,
            session_id: session_id.to_string(),
            stop_reason: stop_reason.to_string(),
            agent_type: agent_type.to_string(),
        },
    )
    .await;
    emit_with_state(
        state,
        emitter,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Connected,
        },
    )
    .await;
}

/// Answer, declined, a question or plan approval an agent-initiated turn is
/// parked on, once codeg has ended that turn early (Stop, or a prompt that has
/// to run next). Both cards close with the turn, so nothing could ever answer
/// them, and the agent (Grok, or Codex — both queue a prompt behind their
/// running turn) would stay blocked — holding the one-per-connection slot
/// every later ask needs, and, when a prompt is queued behind the turn, that
/// prompt too. The same reclaim the mid-turn Cancel does.
pub(super) async fn cancel_agent_initiated_turn_asks(
    delegation_injection: Option<&DelegationInjection>,
    conn_id: &str,
) {
    if let Some(inj) = delegation_injection {
        inj.questions.cancel_questions_by_parent(conn_id).await;
        inj.plan_approvals
            .cancel_plan_approvals_by_parent(conn_id)
            .await;
    }
}
