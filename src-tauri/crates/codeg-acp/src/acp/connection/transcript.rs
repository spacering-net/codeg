//! The codeg-owned ACP transcript for agents codeg records itself.

use super::*;

/// Transcript directory for an agent that codeg must record itself, or `None`
/// for agents with their own store parser.
///
/// Custom ACP agents use Codeg-owned transcripts. Agents with native store
/// parsers are excluded to avoid duplicate history.
pub(super) fn transcript_dir_for(agent_type: AgentType) -> Option<&'static str> {
    agent_type
        .uses_acp_transcript()
        .then(|| registry::registry_id_for(agent_type))
}

/// Ensure a Codeg-owned transcript exists with its header. No-op for agents
/// with native stores, and idempotent per session (a reconnect keeps the original
/// header, so the session's original cwd/start time survive).
pub(crate) fn record_transcript_header(agent_type: AgentType, session_id: &str, cwd: &str) {
    drop(queue_transcript_header(agent_type, session_id, cwd, None));
}

/// [`record_transcript_header`] for a session that carries an existing
/// conversation forward.
///
/// `continues_from` is set when `session/load` failed and codeg opened a fresh
/// agent session for the same conversation: the earlier turns stay where they
/// are and this header links back to them, so the reader still sees one
/// history. See [`crate::acp_transcript::TranscriptHeader::continues_from`].
pub(super) async fn record_transcript_header_continuing(
    agent_type: AgentType,
    session_id: &str,
    cwd: &str,
    continues_from: Option<&str>,
) {
    let Some(ack) = queue_transcript_header(agent_type, session_id, cwd, continues_from) else {
        return;
    };
    // Wait for the link to be DURABLE before returning, so it is on disk before
    // the caller emits `SessionStarted`. Same shape and same reason as
    // `record_prompt` below: the writer is a background thread, and readers go
    // to the file.
    //
    // The specific reader here is `acp::continued_session_ids`, which the
    // session-binding guard consults to tell "this conversation continues under
    // a new agent session" from "an unrelated session landed on this row". Emit
    // first and a subscriber can read an empty chain, conclude the sessions are
    // unrelated, and split the conversation in two — and nothing removes that
    // row once the header lands, so the duplicate is permanent.
    //
    // Costs one disk write per continuation, i.e. per restart of a conversation
    // whose agent forgot it. `record_prompt` accepts the same cost per TURN.
    // A stalled writer falls back to the old racy behaviour after the timeout
    // rather than blocking the session: the failure mode there is a duplicate
    // row, never lost history.
    if continues_from.is_some() {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(2000), ack).await;
    }
}

/// Build and enqueue the header write. `None` for agents with their own store
/// (nothing is recorded); otherwise the writer's completion ack.
pub(super) fn queue_transcript_header(
    agent_type: AgentType,
    session_id: &str,
    cwd: &str,
    continues_from: Option<&str>,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    let dir = transcript_dir_for(agent_type)?;
    let mut header = crate::acp_transcript::TranscriptHeader::new(
        &agent_type.as_wire(),
        session_id,
        cwd,
        crate::acp_transcript::now_epoch_ms(),
    );
    if let Some(previous) = continues_from.filter(|p| !p.is_empty() && *p != session_id) {
        header = header.continuing(previous);
    }
    Some(crate::acp_transcript::record_header(dir, &header))
}

/// Record an outgoing prompt for a custom agent, and wait (briefly) for it to
/// land. No-op for agents with their own store.
///
/// Bound-waited like [`record_turn_end`], but for a sharper reason. The gate
/// that decides whether a later `session/load` replay may be recorded is
/// `acp_transcript::has_entries`, and it reads the FILE — a queued prompt is
/// invisible to it. Returning before the prompt is durable therefore leaves a
/// window in which a reconnect concludes "this conversation has no transcript",
/// records the agent's replay, and ends up with two copies of the same history.
///
/// The window is small but reachable (the writer can be behind on a slow disk,
/// and a conversation can be torn down between its first prompt and its turn
/// end, which is the other place codeg waits). A prompt happens once per turn,
/// so closing it costs one disk write per turn — nothing the user can perceive,
/// against a failure that is permanent and silent.
pub(super) async fn record_prompt(agent_type: AgentType, session_id: &str, blocks: &[ContentBlock]) {
    let Some(dir) = transcript_dir_for(agent_type) else {
        return;
    };
    let Ok(payload) = serde_json::to_value(blocks) else {
        return;
    };
    let ack = crate::acp_transcript::record_entry(
        dir,
        session_id,
        crate::acp_transcript::EntryKind::Prompt,
        payload,
    );
    let _ = tokio::time::timeout(std::time::Duration::from_millis(2000), ack).await;
}

/// Record a message delivered into a custom agent's running turn (a native
/// steer), and wait (briefly) for it to land. No-op for agents with their own
/// store.
///
/// The adapter keeps a steer to itself — no `user_message_chunk` echoes it — so
/// codeg's transcript, which IS a custom agent's history, would otherwise never
/// hold it: the reply to the steer would glue onto the reply before it, and the
/// message would vanish once the conversation is reopened. Recorded as the
/// prompt it is, marked so the reader knows the turn did not start there.
pub(super) async fn record_steer(agent_type: AgentType, session_id: &str, blocks: &[ContentBlock]) {
    let Some(dir) = transcript_dir_for(agent_type) else {
        return;
    };
    let Ok(payload) = serde_json::to_value(blocks) else {
        return;
    };
    let ack = crate::acp_transcript::record_steer(dir, session_id, payload);
    let _ = tokio::time::timeout(std::time::Duration::from_millis(2000), ack).await;
}

/// Record a provisional steered message for a custom agent whose adapter has no
/// early receipt (the Antigravity CLI), paired with [`record_steer_rejected`]
/// via `steer_id`. No-op for agents with their own store.
pub(super) async fn record_provisional_steer(
    agent_type: AgentType,
    session_id: &str,
    steer_id: &str,
    blocks: &[ContentBlock],
) {
    let Some(dir) = transcript_dir_for(agent_type) else {
        return;
    };
    let Ok(payload) = serde_json::to_value(blocks) else {
        return;
    };
    let ack = crate::acp_transcript::record_provisional_steer(dir, session_id, steer_id, payload);
    let _ = tokio::time::timeout(std::time::Duration::from_millis(2000), ack).await;
}

/// Retract a provisional steered message recorded by [`record_provisional_steer`]
/// after the adapter rejected its RPC. No-op for agents with their own store.
/// Not waited for: whoever sent it is to hear of the refusal at once, and what
/// is recorded next lands behind it all the same.
pub(super) fn record_steer_rejected(agent_type: AgentType, session_id: &str, steer_id: &str) {
    if let Some(dir) = transcript_dir_for(agent_type) {
        drop(crate::acp_transcript::record_steer_rejected(dir, session_id, steer_id));
    }
}

/// Record a turn's completion for a custom agent, and wait (briefly) for it to
/// land. No-op for agents with their own store.
///
/// The bounded wait exists because the frontend refetches conversation detail
/// right after `TurnComplete`; without it, a reopened conversation could be
/// read before the final lines were flushed. The bound means a stalled writer
/// delays nothing more than this.
pub(super) async fn record_turn_end(
    agent_type: AgentType,
    session_id: &str,
    stop_reason: &str,
    started_at_ms: u64,
    model: Option<String>,
    usage: Option<&agent_client_protocol::schema::v1::Usage>,
) {
    let Some(dir) = transcript_dir_for(agent_type) else {
        return;
    };
    let now = crate::acp_transcript::now_epoch_ms();
    let mut payload = serde_json::json!({
        "stopReason": stop_reason,
        "durationMs": now.saturating_sub(started_at_ms),
    });
    if let Some(usage) = usage.and_then(|usage| serde_json::to_value(usage).ok()) {
        payload["usage"] = usage;
    }
    // ACP puts no model on the prompt response, so the session's model selector
    // is the only honest answer at turn end — and it is the same value the
    // composer showed while the turn ran. Recorded per turn rather than once in
    // the header because a mid-conversation model switch must not retroactively
    // relabel the turns that ran before it.
    if let (Some(obj), Some(model)) = (payload.as_object_mut(), model.filter(|m| !m.is_empty())) {
        obj.insert("model".to_string(), serde_json::Value::String(model));
    }
    let ack = crate::acp_transcript::record_entry(
        dir,
        session_id,
        crate::acp_transcript::EntryKind::TurnEnd,
        payload,
    );
    let _ = tokio::time::timeout(std::time::Duration::from_millis(2000), ack).await;
}

/// Queue one raw `session/update` for a custom agent, handing back the ack so
/// the caller decides whether landing it matters.
///
/// `None` when nothing was queued: not a custom agent, an update the history
/// projection never reads back (see
/// [`crate::parsers::acp_native::is_recorded_update`], which owns that call so
/// the filter cannot drift from the reader it exists to serve), or an
/// unserializable payload.
pub(super) fn queue_transcript_update(
    agent_type: AgentType,
    session_id: &str,
    update: &SessionUpdate,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    let dir = transcript_dir_for(agent_type)?;
    if !crate::parsers::acp_native::is_recorded_update(update) {
        return None;
    }
    let payload = serde_json::to_value(update).ok()?;
    Some(crate::acp_transcript::record_entry(
        dir,
        session_id,
        crate::acp_transcript::EntryKind::Update,
        payload,
    ))
}

/// Record one raw `session/update` for a custom agent, fire and forget.
///
/// The ack is dropped: streamed chunks must never make the live read loop wait.
/// Turn boundaries are the only place the live path bound-waits.
pub(super) fn record_transcript_update(agent_type: AgentType, session_id: &str, update: &SessionUpdate) {
    drop(queue_transcript_update(agent_type, session_id, update));
}

/// The ACP compaction update `dispatch` carries, for the transcript. The loops
/// claim it for the compaction card ([`session_compaction_event`]) before the
/// typed handler that records everything else.
pub(super) fn compaction_frame(dispatch: &Dispatch) -> Option<SessionNotification> {
    let Dispatch::Notification(msg) = dispatch else {
        return None;
    };
    if msg.method() != "session/update" {
        return None;
    }
    let kind = msg.params.pointer("/update/sessionUpdate")?.as_str()?;
    if !matches!(kind, "compaction_update" | "compaction_summary_chunk") {
        return None;
    }
    serde_json::from_value(msg.params.clone()).ok()
}

/// How long one hydrated line may take to land before hydration gives up on
/// recording. Only a wedged filesystem can reach it (a line costs tens of
/// microseconds), so it is not a throughput bound — it is the difference
/// between "the conversation opens with a truncated history and a warning" and
/// "opening the conversation hangs forever".
pub(super) const HYDRATION_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// [`record_transcript_update`] **with backpressure**, for the `session/load`
/// hydration drain. Returns false once the writer has stopped keeping up, after
/// which the caller must stop recording.
///
/// The live path can afford to drop the ack because a lost chunk costs one
/// chunk. Hydration cannot: the replay it is draining is the ONLY copy of that
/// history, and it arrives as fast as it parses while the writer runs at disk
/// speed. Fire-and-forget there fills the bounded queue and then discards from
/// the MIDDLE of the history — silently, leaving a transcript with holes that
/// the `has_entries` gate will never let a later replay repair.
///
/// Awaiting each ack is async-native backpressure (no worker thread is blocked,
/// and one outstanding line cannot overflow a queue of thousands), and it turns
/// the pathological case from "history with random holes" into "history that
/// stops cleanly at a point" — which is what a prefix-honest reader can work
/// with.
pub(super) async fn record_hydrated_update(
    agent_type: AgentType,
    session_id: &str,
    update: &SessionUpdate,
) -> bool {
    let Some(ack) = queue_transcript_update(agent_type, session_id, update) else {
        return true;
    };
    match tokio::time::timeout(HYDRATION_ACK_TIMEOUT, ack).await {
        // `Err(RecvError)` means the writer thread is gone; there is nothing
        // left to wait for and nothing more will land either.
        Ok(res) => res.is_ok(),
        Err(_) => {
            tracing::warn!(target: "codeg_lib::acp::connection", 
                "[ACP] transcript writer stalled while hydrating {session_id}; \
                 stopping recording so the replay lands as a clean prefix"
            );
            false
        }
    }
}
