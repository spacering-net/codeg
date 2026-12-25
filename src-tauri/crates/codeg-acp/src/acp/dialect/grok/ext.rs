//! Grok's private updates on [`super::GROK_EXT_UPDATE_METHODS`]: compaction
//! results and dropped images, sub-agent lifecycles, background workflows.

use serde_json::Value;

use super::memory::{grok_background_accounting, GrokMemory, GrokSpawnIdentity};
use super::{is_grok_ext_frame, trimmed_str};
use crate::acp::connection::grok_failed_compaction_meta;
use crate::acp::dialect::RawFrame;
use crate::acp::types::{AcpEvent, AsyncTaskDelta};
use crate::models::agent::AgentType;

/// The `code` on the non-terminal `Error` for an image grok dropped before
/// send (`image_dropped`); the frontend renders it as a notice.
pub(crate) const IMAGE_DROPPED_ERROR_CODE: &str = "image_dropped";

/// A stable id for a synthetic event derived from a grok ext notification —
/// grok stamps `params._meta.eventId`; fall back to a fresh uuid.
pub(crate) fn grok_ext_event_id(params: &Value) -> String {
    params
        .get("_meta")
        .and_then(|m| m.get("eventId"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("grok-ext-{}", uuid::Uuid::new_v4().simple()))
}

/// Map grok's private ext notifications — context compaction and dropped
/// prompt images — into `AcpEvent`s.
///
/// grok reports `/compact` (and auto-compaction) results, and the fate of an
/// image it refused to send, on
/// `_x.ai/session_notification` / `_x.ai/session/update` rather than as normal
/// `agent_message_chunk`s. Those methods never match the typed `session/update`
/// pipeline, so without this the whole turn is blank and `/compact` looks like
/// it failed. Turn-level failures are intentionally NOT handled here — the
/// `session/prompt` response path (`turn_failure_error_event`) already
/// surfaces those, and duplicating them would double-report. (The one turn
/// with no response, a turn Grok starts on its own, is ended by the idle loop
/// — see `close_grok_agent_turn`.)
pub(crate) fn map_grok_ext_notification(frame: &RawFrame<'_>) -> Option<AcpEvent> {
    if !is_grok_ext_frame(frame) {
        return None;
    }
    let params = frame.params;
    let update = params.get("update")?;
    match update.get("sessionUpdate").and_then(|v| v.as_str())? {
        // grok always emits `completed` (even a no-op where before == after).
        // Render the shared context-compaction card (recognized frontend-side by
        // `_meta.contextCompaction`, same as codex) carrying the token delta.
        "auto_compact_completed" => {
            let mut meta = serde_json::Map::new();
            meta.insert(
                "contextCompaction".to_string(),
                serde_json::Value::Bool(true),
            );
            if let Some(before) = update.get("tokens_before").and_then(|v| v.as_u64()) {
                meta.insert("tokensBefore".to_string(), before.into());
            }
            if let Some(after) = update.get("tokens_after").and_then(|v| v.as_u64()) {
                meta.insert("tokensAfter".to_string(), after.into());
            }
            Some(AcpEvent::ToolCall {
                tool_call_id: grok_ext_event_id(params),
                title: "Context compaction".to_string(),
                kind: "other".to_string(),
                status: "completed".to_string(),
                content: None,
                raw_input: None,
                raw_output: None,
                locations: None,
                meta: Some(serde_json::Value::Object(meta)),
                images: None,
            })
        }
        // A prompt image was accepted on the wire but dropped before the
        // describe sidecar (too small, oversize, decode failure). Surface it
        // so the user isn't left wondering why Grok "can't see" the shot.
        "image_dropped" => {
            // `notes` is grok's own user-facing sentence, one per dropped image
            // ("Image 1 was dropped before send: too small (1×1); images must be
            // at least 8×8 pixels."). It already names the subject, so it is
            // shown verbatim — prefixing it would read "Image dropped: Image 1
            // was dropped before send: …". Only the shapeless fallbacks get a
            // prefix, because on their own they say nothing about images.
            let message = update
                .get("notes")
                .and_then(|v| v.as_array())
                .map(|notes| {
                    notes
                        .iter()
                        .filter_map(|n| n.as_str())
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    update
                        .get("reason")
                        .or_else(|| update.get("message"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        // A blank reason would render as a bare "Image dropped: "
                        // — worse than the generic sentence below.
                        .filter(|d| !d.is_empty())
                        .map(|d| format!("Image dropped: {d}"))
                })
                .unwrap_or_else(|| "An image was dropped before send.".to_string());
            Some(AcpEvent::Error {
                message,
                agent_type: AgentType::Grok.to_string(),
                code: Some(IMAGE_DROPPED_ERROR_CODE.to_string()),
                details: None,
                terminal: false,
            })
        }
        // Compaction itself blew up (e.g. the summarizer model call failed) while
        // the turn still ended cleanly. It lands where every other compaction
        // outcome does — the shared context-compaction card, here in its FAILED
        // state with the reason as the card's hover text — rather than as a
        // session error under the composer. That is also how a failed
        // compaction reads on codex and claude (`session_compaction_event`), and
        // the history parser synthesizes the same card from the log. The coded
        // `Error` readers other than the app still need is emitted beside it
        // (`compaction_failure_error`, in `Grok::ext_notification`), keeping
        // this mapper 1:1.
        "auto_compact_failed" => Some(AcpEvent::ToolCall {
            tool_call_id: grok_ext_event_id(params),
            title: "Context compaction".to_string(),
            kind: "other".to_string(),
            status: "failed".to_string(),
            content: None,
            raw_input: None,
            raw_output: None,
            locations: None,
            meta: Some(grok_failed_compaction_meta(update)),
            images: None,
        }),
        _ => None,
    }
}

/// Map grok's sub-agent lifecycle notifications (`_x.ai/session/update` with
/// `sessionUpdate: subagent_spawned | subagent_progress | subagent_finished`)
/// onto live events for the launching `spawn_subagent` Agent card. STATEFUL —
/// kept out of the pure [`map_grok_ext_notification`] (which doubles as the
/// turn-output predicate and must stay re-invocable).
///
/// Grok never forwards a child's chunks or tool calls over ACP (unlike
/// claude-agent-acp ≥0.63) — these three notifications are the ONLY live
/// signal a subagent emits, so:
///
/// * `subagent_spawned` pairs `subagent_id` → the oldest unpaired spawn call
///   (FIFO; the notifications carry no `tool_call_id` — same pairing as the
///   history parser).
/// * `subagent_progress` becomes a meta-only `ToolCallUpdate`
///   (`meta.grokSubagentProgress`) so the running Agent card can show a live
///   "N tools · M turns · ctx%" line. Replacing the block's meta is safe for
///   this call: its classification rides `rawInput.subagent_type`, not meta.
///   Only while the card is in the live message (its launching turn is the
///   one Prompting): after `TurnComplete` the frontend diverts wire tool
///   updates out of the transcript anyway, while the backend `SessionState`
///   apply arm would lazily RECREATE `live_message` for the update —
///   resurrecting a ghost pending card into every later snapshot/attach. Any
///   other tick for a BACKGROUND child — and that is nearly all of them, since
///   grok 1.0.77 measured: the launch returns at once, the turn answers, and
///   the child's ticks (about every 10 s) all land after `TurnComplete` — goes
///   out as `BackgroundTaskProgress` instead, which the frontend patches onto
///   the promoted card in memory. A blocking child's tick out of its turn is
///   dropped (its turn was cancelled; no card takes it).
/// * `subagent_finished` for a spawn whose CALL already settled (= a
///   BACKGROUND child; the launch ack was its final wire output) settles via
///   the same `BackgroundActivity` channel Claude's async sub-agents use: the
///   frontend flips the launch card's `[[codeg-background-task]]` marker
///   in-memory (works out-of-turn too), raises the OS notification, and
///   mirrors `outstanding` for the idle-sweep exemption. A BLOCKING spawn is
///   skipped — its own completion frame delivers the output.
pub(crate) fn map_grok_subagent_notification(
    frame: &RawFrame<'_>,
    turn_active: bool,
    memory: &mut GrokMemory,
) -> Vec<AcpEvent> {
    map_grok_subagent_notification_inner(frame, turn_active, memory).unwrap_or_default()
}

/// The body of [`map_grok_subagent_notification`], written with `?` on the many
/// "this notification isn't one of ours / is malformed" checks. A spawn can
/// produce TWO events (the card's session stamp plus the background-activity
/// report), hence the list.
fn map_grok_subagent_notification_inner(
    frame: &RawFrame<'_>,
    turn_active: bool,
    memory: &mut GrokMemory,
) -> Option<Vec<AcpEvent>> {
    if !is_grok_ext_frame(frame) {
        return None;
    }
    let params = frame.params;
    let update = params.get("update")?;
    let subagent_id = update.get("subagent_id").and_then(|v| v.as_str())?;
    // `outstanding` = paired subagents still running whose launch call already
    // settled — i.e. background children codeg would otherwise sweep as idle
    // (`grok_outstanding_tasks`).
    match update.get("sessionUpdate").and_then(|v| v.as_str())? {
        "subagent_spawned" => {
            // First pending entry whose captured launch `(description,
            // subagent_type)` is consistent with the notification's own
            // fields. ASYMMETRIC rule: a value captured from the launch input
            // must be matched by an EQUAL value on the notification — a
            // notification that omits the field does NOT wildcard past it
            // (that shape would let a delayed, description-less prior-turn
            // notification steal a described new-turn entry). Only a pending
            // side that captured nothing (unparseable/absent input field —
            // then there is nothing to validate against) is a wildcard. Real
            // captures always carry both fields on both sides, so in-order
            // streams match at the head (plain FIFO); the fail direction for
            // an unmatched notification is pairing nothing (live progress/
            // settle degrade gracefully; history re-parse is unaffected).
            let event_field = |key: &str| {
                update
                    .get(key)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            };
            let matches = |pending: &Option<String>, event: Option<&str>| match (pending, event) {
                (Some(p), Some(e)) => p == e,
                (Some(_), None) => false,
                (None, _) => true,
            };
            let idx = memory.pending_spawn_ids.iter().position(|p| {
                matches(&p.description, event_field("description"))
                    && matches(&p.subagent_type, event_field("subagent_type"))
            })?;
            let pending = memory.pending_spawn_ids.remove(idx)?;
            let call_id = pending.call_id;
            memory
                .subagent_to_call
                .insert(subagent_id.to_string(), call_id.clone());
            memory.spawn_identity.insert(
                call_id.clone(),
                GrokSpawnIdentity {
                    description: pending.description.as_deref().map(|d| {
                        crate::parsers::truncate_str(
                            d,
                            crate::acp::types::BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
                        )
                    }),
                    started_at_ms: chrono::Utc::now().timestamp_millis(),
                },
            );
            // The child's own session id — `child_session_id` when the wire
            // carries it, else the subagent id (they are the same value in
            // every capture). Remembered so later progress ticks can re-send it
            // (`upsert_tool_call` replaces meta wholesale, so every tick must
            // carry it again).
            //
            // Gated by the same `is_safe_subagent_id` the history parser applies
            // to this field: the value is handed to the frontend, which asks
            // `get_conversation` to resolve a session directory by it, so both
            // paths have to reject a traversal-shaped id — not just the one that
            // reads from disk itself. Failing the gate simply leaves the card
            // without a session to open.
            let child_session_id = update
                .get("child_session_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(subagent_id);
            let child_session_id = crate::parsers::is_safe_subagent_id(child_session_id)
                .then(|| child_session_id.to_string());
            if let Some(child) = &child_session_id {
                memory
                    .call_child_session
                    .insert(call_id.clone(), child.clone());
            }

            let mut events = Vec::new();
            // Stamp the child's session onto the launching Agent card so it can
            // offer to open the child's transcript WHILE it runs — for a
            // blocking spawn that is the only live window into the child, since
            // its call produces no output until the very end. Gated exactly like
            // a progress tick: out of turn, the `SessionState` apply arm would
            // lazily recreate `live_message` and strand a ghost card in every
            // later snapshot.
            if turn_active && memory.progress_eligible.contains(&call_id) {
                events.push(AcpEvent::ToolCallUpdate {
                    tool_call_id: call_id.clone(),
                    title: None,
                    status: None,
                    content: None,
                    raw_input: None,
                    raw_output: None,
                    raw_output_append: None,
                    locations: None,
                    meta: Some(grok_subagent_meta(
                        subagent_id,
                        child_session_id.as_deref(),
                        None,
                    )),
                    images: None,
                });
            }
            // A background launch's call settles before/around the pairing;
            // surface the outstanding count so the connection is exempt from
            // idle sweeps while the child works. Nothing to add for a
            // blocking spawn (its turn is open — nothing can sweep it).
            if memory.settled_spawn_ids.contains(&call_id) {
                let session_id = params.get("sessionId").and_then(|v| v.as_str())?;
                events.push(grok_background_accounting(
                    session_id.to_string(),
                    memory,
                    Vec::new(),
                ));
            }
            Some(events)
        }
        "subagent_progress" => {
            let call_id = memory.subagent_to_call.get(subagent_id)?.clone();
            // The card is still in the live message only while its launching
            // turn runs: Prompting, plus the launch-turn-specific gate (a tick
            // for a PRIOR turn's background child must not be appended into
            // the CURRENT turn's live message, see `progress_eligible`).
            let card_is_live = turn_active && memory.progress_eligible.contains(&call_id);
            // Otherwise only a background child's card can still take a tick —
            // its launch call settled with the ack and the card sits in
            // promoted history. A blocking spawn's tick out of its turn (the
            // turn was cancelled) has no card to land on.
            if !card_is_live && !memory.settled_spawn_ids.contains(&call_id) {
                return None;
            }
            let mut progress = serde_json::Map::new();
            for (wire, out) in [
                ("duration_ms", "durationMs"),
                ("turn_count", "turnCount"),
                ("tool_call_count", "toolCallCount"),
                ("context_usage_pct", "contextUsagePct"),
                ("error_count", "errorCount"),
            ] {
                if let Some(v) = update.get(wire).filter(|v| v.is_number()) {
                    progress.insert(out.to_string(), v.clone());
                }
            }
            if progress.is_empty() {
                return None;
            }
            // Carry the session stamp along: `upsert_tool_call` replaces the
            // block's meta wholesale, so a progress-only payload would drop the
            // "open the child's session" affordance mid-run.
            let child_session_id = memory.call_child_session.get(&call_id).cloned();
            let meta = grok_subagent_meta(
                subagent_id,
                child_session_id.as_deref(),
                Some(serde_json::Value::Object(progress)),
            );
            if !card_is_live {
                // Out of the launching turn: the frontend patches the promoted
                // card in memory (see `AcpEvent::BackgroundTaskProgress`).
                let session_id = params.get("sessionId").and_then(|v| v.as_str())?;
                return Some(vec![AcpEvent::BackgroundTaskProgress {
                    session_id: session_id.to_string(),
                    tool_use_id: call_id,
                    task_id: subagent_id.to_string(),
                    meta,
                }]);
            }
            Some(vec![AcpEvent::ToolCallUpdate {
                tool_call_id: call_id,
                title: None,
                status: None,
                content: None,
                raw_input: None,
                raw_output: None,
                raw_output_append: None,
                locations: None,
                meta: Some(meta),
                images: None,
            }])
        }
        "subagent_finished" => {
            let call_id = memory.subagent_to_call.remove(subagent_id)?;
            memory.call_child_session.remove(&call_id);
            memory.spawn_identity.remove(&call_id);
            if !memory.settled_spawn_ids.contains(&call_id) {
                // Blocking spawn: the child's output arrives on the call's own
                // completion frame; the settle channel would double-render it.
                return None;
            }
            let session_id = params.get("sessionId").and_then(|v| v.as_str())?;
            let status = update
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("completed");
            let result = update
                .get("output")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| crate::parsers::truncate_str(s, crate::parsers::claude::BACKGROUND_RESULT_MAX_CHARS));
            Some(vec![grok_background_accounting(
                session_id.to_string(),
                memory,
                vec![crate::acp::types::BackgroundSettledInfo {
                    task_id: subagent_id.to_string(),
                    status: status.to_string(),
                    summary: None,
                    tool_use_id: Some(call_id),
                    result,
                    interim: false,
                }],
            )])
        }
        _ => None,
    }
}

/// The `meta` payload a Grok sub-agent's launching Agent card carries:
/// `grokSubagentSession` (ids — lets the card open the child's transcript) and,
/// while it runs, `grokSubagentProgress` (the live "N tools · M turns · ctx%"
/// line). Built in one place because `upsert_tool_call` REPLACES a block's
/// meta: every emission has to carry the whole picture, not just its own half.
pub(crate) fn grok_subagent_meta(
    subagent_id: &str,
    child_session_id: Option<&str>,
    progress: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut session = serde_json::Map::new();
    session.insert("subagentId".to_string(), subagent_id.into());
    if let Some(child) = child_session_id {
        session.insert("childSessionId".to_string(), child.into());
    }
    let mut meta = serde_json::Map::new();
    meta.insert(
        "grokSubagentSession".to_string(),
        serde_json::Value::Object(session),
    );
    if let Some(progress) = progress {
        meta.insert("grokSubagentProgress".to_string(), progress);
    }
    serde_json::Value::Object(meta)
}

/// Read one Grok background-workflow frame as an async-task delta.
///
/// Grok speaks no AIR, and is not advertised `asyncTasks`: a run launched by
/// `/workflow`, `/deep-research` or its `workflow` tool (whose call returns at
/// once) reports on its own private channel instead — `workflow_updated` on
/// `_x.ai/session_notification`, persisted as `_x.ai/session/update`. Captured
/// from grok 1.0.41:
///
///   {"sessionUpdate":"workflow_updated","run_id":"wf_01a0e8a2…","revision":5,
///    "name":"codeg-probe","objective":"…","status":"active",
///    "phases":[{"title":"Alpha","state":"active"},…],"current_phase":"Alpha",
///    "active_agents":1,"current_agent_label":"probe-agent","agents":[…],…}
///
/// Every frame restates the whole run, so each one is a `spawned` delta (a
/// client that joins mid-run still gets its row), and the fields a frame can
/// DROP — the agent once it finishes, the reason once a paused run resumes —
/// are restated as an empty string rather than left absent, which the shared
/// merge would read as "unchanged". Consumed before the typed pipeline like
/// `air_async_task_delta`, at the same three seams.
pub(crate) fn grok_workflow_task_delta(frame: &RawFrame<'_>) -> Option<AsyncTaskDelta> {
    if !is_grok_ext_frame(frame) {
        return None;
    }
    let update = frame.params.get("update")?;
    if update.get("sessionUpdate").and_then(|v| v.as_str())? != "workflow_updated" {
        return None;
    }
    let field = |key: &str| trimmed_str(update.get(key));
    let task_id = field("run_id")?;
    // Without a status the frame says nothing about the run, and since every
    // frame may create its row, reading it would leave one with no state.
    let status = field("status")?;
    Some(AsyncTaskDelta {
        task_id,
        spawned: true,
        name: field("name"),
        task_type: Some("workflow".to_string()),
        description: field("objective"),
        // The run gets no transcript card of its own; a model-launched run's
        // `workflow` tool call is the launch, not the run.
        show_in_transcript: Some(false),
        // Grok has no `_session/async_task/stop`.
        can_stop: Some(false),
        state: Some(grok_workflow_state(&status)),
        // The result on completion; on a pause or failure, the reason (Grok
        // carries a failure's error in `pause_message` too).
        summary: Some(
            field("result_summary")
                .or_else(|| field("pause_message"))
                .unwrap_or_default(),
        ),
        last_tool_name: None,
        usage: None,
        output_file_path: None,
        tool_call_id: None,
        phase: Some(field("current_phase").unwrap_or_default()),
        current_agent: Some(field("current_agent_label").unwrap_or_default()),
    })
}

/// A Grok workflow `status` in the async-task vocabulary. Grok 1.0.41 has
/// `active`, five pauses (`user_paused`, `back_off_paused`,
/// `no_progress_paused`, `infra_paused`, and `blocked` — the verification
/// gate), `budget_limited`, and the terminal `complete`, `failed`,
/// `cancelled` and `interrupted` (the session ended mid-run; not resumable).
/// An unrecognised status passes through as itself and so reads as live,
/// matching how the record treats any state outside the terminal three.
pub(crate) fn grok_workflow_state(status: &str) -> String {
    match status {
        "active" => "running",
        "paused" | "user_paused" | "back_off_paused" | "no_progress_paused" | "infra_paused"
        | "blocked" | "budget_limited" => "paused",
        "complete" | "completed" => "completed",
        "failed" | "interrupted" => "failed",
        "cancelled" | "canceled" => "stopped",
        other => other,
    }
    .to_string()
}
