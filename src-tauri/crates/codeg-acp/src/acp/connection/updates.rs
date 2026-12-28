//! `session/update` handling: typed updates to `AcpEvent`s and the per-agent live stream state.

use super::*;

/// True when a `SessionUpdate` represents actual agent-produced output for
/// the current turn. Used to detect "silent EndTurn" cases where an agent
/// (notably OpenCode) reports the turn ended successfully but never emitted
/// any reply or tool call — in practice this means the model-side request
/// was swallowed and the user would otherwise see a blank conversation
/// transition silently to `PendingReview`. Metadata-only updates
/// (`UserMessageChunk`, `Plan`, `*ModeUpdate`, `ConfigOptionUpdate`,
/// `SessionInfoUpdate`, `AvailableCommandsUpdate`, `UsageUpdate`) do not
/// count.
pub(super) fn is_agent_output_update(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::AgentMessageChunk(_)
            | SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::ToolCall(_)
            | SessionUpdate::ToolCallUpdate(_)
    )
}

/// Whether `update` is the agent echoing back a prompt that carried the
/// operation frame of `op_id`.
pub(super) fn echoes_operation(update: &SessionUpdate, op_id: &str) -> bool {
    match update {
        SessionUpdate::UserMessageChunk(ContentChunk {
            content: ContentBlock::Text(text),
            ..
        }) => crate::acp::agent_mentions::operation_ids_in(&text.text)
            .iter()
            .any(|id| id == op_id),
        _ => false,
    }
}

/// Handle one typed `SessionNotification` inside an active turn.
///
/// Extracted from the `if_notification` closure it is called from, and
/// **returns `()` rather than `Result` on purpose**: the closure's only
/// remaining statement is `Ok(())`, which makes it structurally impossible for
/// downstream handling to contribute an `Err` to `MatchDispatch`. That is what
/// lets the caller read a `MatchDispatch` failure as a params/schema mismatch
/// ([`TurnOutputProbe::note_dropped`]) — without it, a future `?` added here
/// would silently be counted as a protocol mismatch, sending triage in the
/// wrong direction with no compile-time signal. A genuine "downstream handling
/// failed" channel must be surfaced from this function's return type and
/// counted separately.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_turn_notification(
    notif: SessionNotification,
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    terminal_runtime: &TerminalRuntime,
    session_id: &SessionId,
    cwd: Option<&str>,
    tracked_terminal_tool_calls: &mut HashMap<String, TrackedTerminalToolCall>,
    raw_output_cache: &mut ToolCallOutputCache,
    cb_state: &mut CodeBuddyLiveState,
    probe: &mut TurnOutputProbe,
) {
    let should_poll_now =
        track_terminal_tool_calls(&notif.update, tracked_terminal_tool_calls);
    probe.note_update(agent_type, &notif.update);
    // Custom agents have no store of their own to parse later.
    record_transcript_update(agent_type, &session_id.0, &notif.update);
    emit_conversation_update(
        state,
        emitter,
        agent_type,
        notif.update,
        cwd,
        raw_output_cache,
        cb_state,
    )
    .await;
    if should_poll_now {
        poll_tracked_terminal_tool_calls(
            terminal_runtime,
            session_id,
            state,
            emitter,
            tracked_terminal_tool_calls,
        )
        .await;
    }
}

/// Minimum spacing between "dropped an unreadable update" WARN lines. Chosen to
/// match [`crate::logging::throttle::LAG_LOG_WINDOW`]: the first drop still
/// surfaces instantly, and a sustained mismatch keeps reporting itself roughly
/// every 10s instead of once per streaming chunk.
pub(super) const DROPPED_UPDATE_LOG_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// The WARN text for a dropped update. `where_` names the loop that dropped it:
/// `"turn"` (the drop is also counted by the turn's [`TurnOutputProbe`]) or
/// `"idle"` (no turn in flight, so there is no probe to count it).
///
/// A drop means `MatchDispatch` matched `session/update` but could not
/// deserialize its params into the typed `SessionNotification` — an ACP schema
/// drift. It is the only way an update gets lost: the transport hands over
/// every message it could frame, and `AgentSession::read_update` has no decode
/// step of its own.
///
/// `coalesced` is the throttle's occurrence count: suppressed hits are never
/// lost, the tally rides on the next emitted line. Pure so the "and the
/// suppressed count is reported" contract has a test that doesn't need a
/// subscriber.
pub(super) fn dropped_update_log_line(where_: &str, error: &impl std::fmt::Display, coalesced: u64) -> String {
    let head = format!("[ACP] Ignoring unreadable session update ({where_}): {error}");
    if coalesced <= 1 {
        head
    } else {
        format!(
            "{head} (+{} more in the last {}s)",
            coalesced - 1,
            DROPPED_UPDATE_LOG_WINDOW.as_secs()
        )
    }
}

/// Emit the throttled "codeg dropped an update it could not read" WARN.
pub(super) fn log_dropped_update(
    throttle: &mut LeadingEdgeThrottle,
    where_: &str,
    error: &impl std::fmt::Display,
) {
    if let Some(summary) = throttle.record(1) {
        tracing::warn!(target: "codeg_lib::acp::connection", 
            "{}",
            dropped_update_log_line(where_, error, summary.occurrences)
        );
    }
}

/// `_meta` key codeg stamps on a sub-agent's tool calls: the id of the tool
/// call that launched the sub-agent, so the frontend nests the call inside that
/// call's Agent card (`conversation-runtime-store.ts`). Agent-neutral; frontend
/// twin `PARENT_TOOL_CALL_META_KEY` in `src/lib/tool-call-normalization.ts`.
pub(crate) const PARENT_TOOL_CALL_META_KEY: &str = "codeg.parentToolCallId";

/// Extract a retryable-turn-error indicator from a Codex `session_info_update`'s
/// `_meta` (codex-acp #289, v1.1.3+). codex ships a transient, auto-retried
/// error as `_meta.codex.error = {message, codexErrorInfo, additionalDetails,
/// turnId, willRetry}` and keeps the prompt alive; it emits this only when
/// `willRetry == true`. Returns `(message, http_status)` when a non-empty
/// message is present. `codexErrorInfo` may be a bare string enum, an object
/// variant carrying an inner `httpStatusCode`, or absent — only the object form
/// yields a status. Defensively refuses a `willRetry == false` payload so a
/// terminal error can never render as "retrying".
pub(super) fn codex_retry_indicator(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<(String, Option<i64>)> {
    let err = meta?.get("codex")?.get("error")?;
    if err.get("willRetry").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }
    let message = err.get("message").and_then(|v| v.as_str())?.trim();
    if message.is_empty() {
        return None;
    }
    let http_status = err
        .get("codexErrorInfo")
        .and_then(|info| info.as_object())
        .and_then(|obj| obj.values().next())
        .and_then(|inner| inner.get("httpStatusCode"))
        .and_then(|v| v.as_i64());
    Some((message.to_string(), http_status))
}

/// The commands an `available_commands_update` advertises, as codeg lists them.
///
/// The commands codeg drives itself are dropped (ZCode's,
/// [`crate::acp::dialect::AcpDialect::hides_command`]). Some agents emit
/// entries sharing a name; the first is kept, so downstream consumers don't
/// render duplicates (the frontend reducer also dedupes as a defensive
/// measure). A command the agent marks as a skill carries the mark (see
/// [`air_command_skill`]).
pub(super) fn available_command_infos(
    agent_type: AgentType,
    commands: &[agent_client_protocol::schema::v1::AvailableCommand],
) -> Vec<AvailableCommandInfo> {
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    let mut seen = HashSet::new();
    commands
        .iter()
        .filter(|cmd| !dialect.hides_command(&cmd.name))
        .filter(|cmd| seen.insert(cmd.name.clone()))
        .map(|cmd| {
            let input_hint = cmd.input.as_ref().map(|input| match input {
                agent_client_protocol::schema::v1::AvailableCommandInput::Unstructured(u) => {
                    u.hint.clone()
                }
                _ => String::new(),
            });
            let skill = air_command_skill(cmd.meta.as_ref());
            AvailableCommandInfo {
                name: cmd.name.clone(),
                description: cmd.description.clone(),
                input_hint,
                skill: skill.is_some(),
                skill_path: skill.flatten(),
            }
        })
        .collect()
}

/// Whether an advertised command is a skill, read off JetBrains AIR's command
/// `_meta`: `Some` when it carries `jetbrains.air.kind = "skill"`, holding the
/// `skillPath` beside it (the absolute path of its `SKILL.md`) when there is
/// one, and `None` for every other command. The envelope must be `version >= 1`,
/// as in [`air_recommended_value`].
///
/// claude-agent-acp is the agent that sends it, to an AIR client only (codeg is
/// one for Claude, see `build_client_capabilities`). Up to 0.99.0 it marked a
/// command only when it found the skill's `SKILL.md` itself, under the session
/// cwd or the home directory, so plugin, CLI-bundled and nested skills reached
/// codeg as plain commands. From 0.99.1 (#1473) it also reads Claude Code's own
/// skill list (`getContextUsage().skills.skillFrontmatter`) on the session's
/// first `system/init` and on every `commands_changed`, and sends the list
/// again with every skill marked: one with a file gets `skillPath`, one bundled
/// with the CLI (`simplify`, `loop`, …) the kind alone. A built-in command
/// (`compact`), an MCP prompt and a `.claude/commands` prompt file stay
/// unmarked. Measured on 0.99.1 with codeg's capabilities: the list
/// `session/new` sends marks the user and project skills only, the read lands
/// about 0.9 s after the first prompt and marks the plugin and the bundled
/// skills too, and a skill under `sub/.claude/skills` joins, marked, once a
/// file in `sub/` is read. The frontend shows the marks only for a list that
/// has that read behind it (`skillMarkedCommands`), so no menu ever shows some
/// skills marked and others not. codex-acp's `$skill` commands carry a
/// `skillPath` without a `kind`, so they stay plain commands here, as before.
pub(super) fn air_command_skill(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<Option<String>> {
    let air = meta?.get("jetbrains")?.get("air")?;
    if air.get("version").and_then(serde_json::Value::as_i64)? < 1 {
        return None;
    }
    if air.get("kind").and_then(serde_json::Value::as_str) != Some("skill") {
        return None;
    }
    Some(
        air.get("skillPath")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_string),
    )
}

/// Per-session live-stream state threaded through `emit_conversation_update`.
/// Holds the authoritative title rewrites, so a sparse, multi-frame tool-call
/// stream resolves to a stable card (an Agent card whose children nest), the
/// agents' per-call bookkeeping, and the dialect's memory. Created per connection,
/// shared across the idle and active-turn loops; the historical-replay path uses
/// a throwaway instance. Mirrors `ToolCallOutputCache`'s lifetime.
#[derive(Default)]
pub(super) struct CodeBuddyLiveState {
    /// tool_call_id → authoritative title: `"agent"` for a native sub-agent, or
    /// the inner `mcp__…` name for a `DeferExecuteTool` MCP call. Re-asserted on
    /// every later frame so a status-only update can't downgrade the card.
    pub(super) title_overrides: HashMap<String, String>,
    /// Objective of the Codex `/goal` run currently open on this connection (set
    /// by the latest `active` `session_info_update` goal, cleared on any terminal
    /// status). Lets a later `goal:null` close the run by objective — and be a
    /// no-op when no run is open. See `crate::acp::codex_goal::next_goal_marker`.
    ///
    /// This lives here (not in `SessionState`) because `CodeBuddyLiveState` and
    /// `SessionState` share one lifetime: a browser refresh / reconnect re-attaches
    /// to the *running* connection (`find_connection_for_reuse`), keeping both; a
    /// brand-new connection resets both together (empty live blocks + fresh state).
    /// So this state never resets while goal blocks it would close still exist.
    pub(super) codex_open_goal: Option<String>,
    /// Monotonic per-connection counter for synthetic goal tool-call ids. Occurrence
    /// (not content) addressing keeps two runs that share an objective from
    /// colliding in the reducer's id-keyed live block list.
    pub(super) codex_goal_seq: u64,
    /// The connection's ACP dialect's own memory (`acp::dialect`), handed to
    /// the hooks that keep state across frames and turns.
    pub(super) dialect_state: crate::acp::dialect::DialectState,
}

pub(super) fn map_plan_priority(priority: &PlanEntryPriority) -> String {
    match priority {
        PlanEntryPriority::High => "high",
        PlanEntryPriority::Medium => "medium",
        PlanEntryPriority::Low => "low",
        _ => "unknown",
    }
    .to_string()
}

pub(super) fn map_plan_status(status: &PlanEntryStatus) -> String {
    match status {
        PlanEntryStatus::Pending => "pending",
        PlanEntryStatus::InProgress => "in_progress",
        PlanEntryStatus::Completed => "completed",
        _ => "unknown",
    }
    .to_string()
}

pub(super) fn map_plan_entries(plan: &Plan) -> Vec<PlanEntryInfo> {
    plan.entries
        .iter()
        .map(|entry| PlanEntryInfo {
            content: entry.content.clone(),
            priority: map_plan_priority(&entry.priority),
            status: map_plan_status(&entry.status),
        })
        .collect()
}

/// Emit the goal card `marker` stands for, under the connection's next goal-card
/// id (`codex_goal::goal_tool_call_id`).
pub(super) async fn emit_goal_marker(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    cb_state: &mut CodeBuddyLiveState,
    marker: crate::acp::codex_goal::CodexGoalMarker,
) {
    cb_state.codex_goal_seq += 1;
    let tool_call_id = crate::acp::codex_goal::goal_tool_call_id(cb_state.codex_goal_seq);
    emit_with_state(
        state,
        emitter,
        AcpEvent::ToolCall {
            tool_call_id,
            title: marker.title,
            kind: "other".to_string(),
            status: "completed".to_string(),
            content: None,
            raw_input: Some(marker.input_json),
            raw_output: Some(marker.output_json),
            locations: None,
            meta: None,
            images: None,
        },
    )
    .await;
}

/// The ACP status a dialect's [`crate::acp::dialect::ToolEdit::status`] names
/// (the events' lowercased vocabulary).
pub(super) fn tool_call_status_named(
    status: &str,
) -> Option<agent_client_protocol::schema::v1::ToolCallStatus> {
    use agent_client_protocol::schema::v1::ToolCallStatus;
    match status {
        "pending" => Some(ToolCallStatus::Pending),
        "inprogress" | "in_progress" => Some(ToolCallStatus::InProgress),
        "completed" => Some(ToolCallStatus::Completed),
        "failed" => Some(ToolCallStatus::Failed),
        _ => None,
    }
}

/// Stamp a dialect's `_meta` keys, and the call it named as this one's parent,
/// onto the `_meta` a tool-call event carries. `whole` is the call's merged
/// `_meta`, which a stamped update carries in full: the frontend replaces a
/// call's `_meta` with whatever a frame brings.
pub(super) fn stamp_dialect_tool_meta(
    meta: Option<serde_json::Map<String, serde_json::Value>>,
    whole: Option<&serde_json::Map<String, serde_json::Value>>,
    edit: &mut crate::acp::dialect::ToolEdit,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    if edit.meta.is_empty() && edit.parent_tool_call_id.is_none() {
        return meta;
    }
    let mut meta = meta.or_else(|| whole.cloned()).unwrap_or_default();
    meta.extend(std::mem::take(&mut edit.meta));
    if let Some(parent) = edit.parent_tool_call_id.take() {
        meta.insert(
            PARENT_TOOL_CALL_META_KEY.to_string(),
            serde_json::Value::String(parent),
        );
    }
    Some(meta)
}

/// Convert a SessionUpdate into AcpEvent(s) and emit to frontend.
///
/// `raw_output_cache` is a per-session cache used to detect cumulative
/// snapshots from agents and convert them into incremental deltas so the
/// event pipeline never carries a full N-MB tool output more than once.
///
/// `cb_state` is the per-session `CodeBuddyLiveState`: the authoritative
/// title-rewrite map (so a status-only update can't downgrade an Agent /
/// delegation card and un-nest its children) plus the dialect's memory (in
/// which CodeBuddy keeps the window that drops a sub-agent's interleaved
/// thought/message chunks). Mirrors `raw_output_cache`'s lifetime.
pub(super) async fn emit_conversation_update(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    update: SessionUpdate,
    cwd: Option<&str>,
    raw_output_cache: &mut ToolCallOutputCache,
    cb_state: &mut CodeBuddyLiveState,
) {
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    match update {
        SessionUpdate::UserMessageChunk(_) => {
            // User echo chunks are informational for transcript sync and
            // currently not rendered in live ACP UI.
        }
        SessionUpdate::AgentMessageChunk(ContentChunk {
            content: ContentBlock::Text(text),
            meta,
            message_id,
            ..
        }) => {
            // The dialect's reading of the chunk: events before it, whether it
            // shows at all, and whose card it belongs inside.
            let chunk_edit = match dialect.chunk_frame(
                crate::acp::dialect::ChunkFrame {
                    agent: agent_type,
                    stream: crate::acp::dialect::ChunkStream::Message,
                    text: &text.text,
                    message_id: message_id.as_ref().map(|id| &*id.0),
                    meta: meta.as_ref(),
                },
                state,
                &mut cb_state.dialect_state,
            ) {
                Some(edit) => edit.await,
                None => crate::acp::dialect::ChunkEdit::default(),
            };
            for event in chunk_edit.events {
                emit_with_state(state, emitter, event).await;
            }
            if chunk_edit.drop {
                return;
            }
            // A dialect's sub-agent chunks (OpenCode's) carry their parent id,
            // so the frontend routes them into the live Agent capsule.
            let parent_tool_use_id = chunk_edit.parent_tool_call_id;
            emit_with_state(
                state,
                emitter,
                AcpEvent::ContentDelta {
                    text: text.text,
                    parent_tool_use_id,
                    message_id: message_id.as_ref().map(|id| id.0.to_string()),
                },
            )
            .await;
        }
        SessionUpdate::AgentMessageChunk(_) => {
            // Non-text chunks are currently not surfaced in live streaming UI.
        }
        SessionUpdate::AgentThoughtChunk(ContentChunk {
            content: ContentBlock::Text(text),
            meta,
            message_id,
            ..
        }) => {
            // Same dialect reading as a reply chunk.
            let chunk_edit = match dialect.chunk_frame(
                crate::acp::dialect::ChunkFrame {
                    agent: agent_type,
                    stream: crate::acp::dialect::ChunkStream::Thought,
                    text: &text.text,
                    message_id: message_id.as_ref().map(|id| &*id.0),
                    meta: meta.as_ref(),
                },
                state,
                &mut cb_state.dialect_state,
            ) {
                Some(edit) => edit.await,
                None => crate::acp::dialect::ChunkEdit::default(),
            };
            for event in chunk_edit.events {
                emit_with_state(state, emitter, event).await;
            }
            if chunk_edit.drop {
                return;
            }
            let parent_tool_use_id = chunk_edit.parent_tool_call_id;
            emit_with_state(
                state,
                emitter,
                AcpEvent::Thinking {
                    text: text.text,
                    parent_tool_use_id,
                    message_id: message_id.as_ref().map(|id| id.0.to_string()),
                },
            )
            .await;
        }
        SessionUpdate::AgentThoughtChunk(_) => {
            // Non-text thought chunks are currently ignored.
        }
        SessionUpdate::ToolCall(mut tc) => {
            let tool_call_id = tc.tool_call_id.to_string();
            // A fresh wire `ToolCall` reopens this id within the same turn (e.g.
            // if `agy acp` omitted its terminal update for a prior elicitation).
            // Synthesized `AcpEvent::ToolCall` cards bypass this arm.
            if state
                .read()
                .await
                .antigravity_answered_elicitations
                .contains(&tool_call_id)
            {
                state
                    .write()
                    .await
                    .antigravity_answered_elicitations
                    .remove(&tool_call_id);
            }
            // The dialect's edit of the frame (see `ToolEdit`).
            let kind = format!("{:?}", tc.kind).to_lowercase();
            let frame_status = format!("{:?}", tc.status).to_lowercase();
            let mut tool_edit = match dialect.tool_frame(
                crate::acp::dialect::ToolFrame {
                    agent: agent_type,
                    tool_call_id: &tool_call_id,
                    opening: true,
                    name: tc.name.as_deref(),
                    title: Some(tc.title.as_str()),
                    kind: Some(kind.as_str()),
                    status: Some(frame_status.as_str()),
                    content: Some(tc.content.as_slice()),
                    locations: Some(tc.locations.as_slice()),
                    raw_input: &mut tc.raw_input,
                    raw_output: &mut tc.raw_output,
                    meta: &mut tc.meta,
                },
                state,
                &mut cb_state.dialect_state,
            ) {
                Some(edit) => edit.await,
                None => crate::acp::dialect::ToolEdit::default(),
            };
            for event in std::mem::take(&mut tool_edit.events) {
                emit_with_state(state, emitter, event).await;
            }
            if tool_edit.drop {
                return;
            }
            if let Some(title) = tool_edit.title.take() {
                cb_state.title_overrides.insert(tool_call_id.clone(), title);
            }
            if let Some(title) = tool_edit.frame_title.take() {
                tc.title = title;
            }
            if let Some(status) = tool_edit.status.and_then(tool_call_status_named) {
                tc.status = status;
            }
            // codex-acp reports file edits as a `Diff` content block with no
            // `raw_input`; synthesize a canonical edit so the call classifies/
            // renders as an edit instead of a tool named after the raw diff
            // header (see synthesize_edit_input_from_diffs). When we do, drop the
            // `Diff` from `content` — it's the same edit re-serialized hunklessly,
            // which would otherwise double the event and skew the header +/- stats.
            // Blank raw_input is treated as absent (matches the frontend guard).
            let own_raw_input = tool_edit
                .input_text
                .take()
                .or_else(|| json_value_to_text(&tc.raw_input))
                .filter(|t| !t.trim().is_empty());
            let synthesized_edit = if own_raw_input.is_none() {
                synthesize_edit_input_from_diffs(&tc.content)
            } else {
                None
            };
            // A dialect whose canonical input already carries the edit (Kiro's
            // `write`) leaves its `Diff` out.
            let content =
                serialize_tool_call_content(
                    &tc.content,
                    synthesized_edit.is_none() && !tool_edit.omit_diffs,
                )
                    .map(|c| dialect.tool_text(c));
            let images = extract_tool_call_images(&tc.content);
            let raw_input = synthesized_edit
                .or(own_raw_input)
                .map(|text| resolve_live_tool_input(&text, cwd));
            // Initial tool_call notification — the frontend reducer
            // treats `raw_output` as a full replacement, so we bypass
            // the diff path and seed the cache with the current snapshot.
            let raw_output_text = if let Some(text) = dialect.tool_output(
                &tool_call_id,
                content.as_deref(),
                &tc.raw_output,
                &mut cb_state.dialect_state,
            ) {
                text
            } else {
                json_value_to_text(&tc.raw_output)
                    .map(|text| dialect.tool_text(text))
                    .map(|text| structurize_live_output(&text))
            };
            let raw_output =
                raw_output_text.and_then(|text| raw_output_cache.seed(&tool_call_id, &text));
            let locations = if tc.locations.is_empty() {
                None
            } else {
                serde_json::to_value(&tc.locations).ok()
            };
            // The dialect's sub-agent marker (CodeBuddy's `_meta`, the early,
            // reliable signal on frame 1 that keeps the Agent card from
            // flickering).
            let meta_marks_subagent = tool_edit.marks_subagent;
            let status = format!("{:?}", tc.status).to_lowercase();
            let meta = stamp_dialect_tool_meta(tc.meta, None, &mut tool_edit)
                .map(serde_json::Value::Object);
            raw_output_cache.remove_if_final(&tool_call_id, Some(status.as_str()));
            // Avoid logging titles/payloads below — they can be model-generated
            // user task descriptions (PII-adjacent) and would create noise in
            // server-mode log sinks. The opaque tool_call_id is enough to
            // correlate these events with downstream traces.
            // Resolve (and record) any authoritative title rewrite so a later
            // status-only update can't downgrade this card (see fn doc).
            let title = resolve_rewritten_title(
                agent_type,
                &raw_input,
                &tool_call_id,
                false,
                meta_marks_subagent,
                &mut cb_state.title_overrides,
            )
            .unwrap_or(tc.title);
            // The title the dialect has this frame show, unrecorded.
            let title = tool_edit.shown_title.take().unwrap_or(title);
            emit_with_state(
                state,
                emitter,
                AcpEvent::ToolCall {
                    tool_call_id,
                    title,
                    kind,
                    status,
                    content,
                    raw_input,
                    raw_output,
                    locations,
                    meta,
                    images,
                },
            )
            .await;
            for event in std::mem::take(&mut tool_edit.events_after) {
                emit_with_state(state, emitter, event).await;
            }
        }
        SessionUpdate::ToolCallUpdate(mut tcu) => {
            let tool_call_id = tcu.tool_call_id.to_string();
            // The closing "Response received" frame of an Antigravity question
            // would overwrite the answered card the bridge recorded (see
            // `take_antigravity_answered_close`).
            if take_antigravity_answered_close(state, &tool_call_id).await {
                return;
            }
            // Trailing `in_progress` / `completed` frames after an answered
            // `agy acp` `ask_question` elicitation would regress status or
            // overwrite the synthesized card's trimmed input/output.
            if suppress_antigravity_answered_elicitation_update(
                state,
                &tool_call_id,
                tcu.fields.status.as_ref(),
            )
            .await
            {
                return;
            }
            let frame_had_meta = tcu.meta.is_some();
            // Symmetric with the `ToolCall` arm: the dialect's edit of the frame.
            let kind = tcu.fields.kind.as_ref().map(|kind| format!("{kind:?}").to_lowercase());
            let frame_status = tcu
                .fields
                .status
                .as_ref()
                .map(|status| format!("{status:?}").to_lowercase());
            let mut tool_edit = match dialect.tool_frame(
                crate::acp::dialect::ToolFrame {
                    agent: agent_type,
                    tool_call_id: &tool_call_id,
                    opening: false,
                    name: tcu.fields.name.as_deref(),
                    title: tcu.fields.title.as_deref(),
                    kind: kind.as_deref(),
                    status: frame_status.as_deref(),
                    content: tcu.fields.content.as_deref(),
                    locations: tcu.fields.locations.as_deref(),
                    raw_input: &mut tcu.fields.raw_input,
                    raw_output: &mut tcu.fields.raw_output,
                    meta: &mut tcu.meta,
                },
                state,
                &mut cb_state.dialect_state,
            ) {
                Some(edit) => edit.await,
                None => crate::acp::dialect::ToolEdit::default(),
            };
            for event in std::mem::take(&mut tool_edit.events) {
                emit_with_state(state, emitter, event).await;
            }
            if tool_edit.drop {
                return;
            }
            if let Some(title) = tool_edit.title.take() {
                cb_state.title_overrides.insert(tool_call_id.clone(), title);
            }
            if let Some(title) = tool_edit.frame_title.take() {
                tcu.fields.title = Some(title);
            }
            if let Some(status) = tool_edit.status.and_then(tool_call_status_named) {
                tcu.fields.status = Some(status);
            }
            // Same Diff→canonical-edit hoist as the initial ToolCall path: the
            // edit may first arrive on an update. Drop the redundant Diff from
            // `content` when hoisted. The reducer preserves a prior raw_input on
            // status-only updates (`action.raw_input ?? block.info.raw_input`).
            let content_blocks = tcu.fields.content.as_deref();
            let own_raw_input = tool_edit
                .input_text
                .take()
                .or_else(|| json_value_to_text(&tcu.fields.raw_input))
                .filter(|t| !t.trim().is_empty());
            let synthesized_edit = if own_raw_input.is_none() {
                content_blocks.and_then(synthesize_edit_input_from_diffs)
            } else {
                None
            };
            let content = content_blocks
                .and_then(|c| {
                    serialize_tool_call_content(c, synthesized_edit.is_none() && !tool_edit.omit_diffs)
                })
                .map(|c| dialect.tool_text(c));
            let images = content_blocks.and_then(extract_tool_call_images);
            let raw_input = synthesized_edit
                .or(own_raw_input)
                .map(|text| resolve_live_tool_input(&text, cwd));
            // Diff the incoming raw_output against the last snapshot we
            // emitted for this tool call. This turns cumulative snapshots
            // from agents into incremental deltas with
            // `raw_output_append=true`, collapsing the O(N²) transfer problem
            // to O(N) while capping any single emitted chunk to
            // MAX_SINGLE_EMIT_BYTES.
            let raw_output_text = if let Some(text) = dialect.tool_output(
                &tool_call_id,
                content.as_deref(),
                &tcu.fields.raw_output,
                &mut cb_state.dialect_state,
            ) {
                text
            } else {
                json_value_to_text(&tcu.fields.raw_output)
                    .map(|text| dialect.tool_text(text))
                    .map(|text| structurize_live_output(&text))
            };
            let (raw_output, raw_output_append) = match raw_output_text {
                Some(text) => match raw_output_cache.consume(&tool_call_id, &text) {
                    Some((payload, append)) => (Some(payload), Some(append)),
                    None => (None, None),
                },
                None => (None, None),
            };
            let locations = tcu
                .fields
                .locations
                .as_ref()
                .filter(|l| !l.is_empty())
                .and_then(|l| serde_json::to_value(l).ok());
            let meta_marks_subagent = tool_edit.marks_subagent;
            let frame_meta = frame_had_meta.then(|| tcu.meta.clone()).flatten();
            let meta = stamp_dialect_tool_meta(frame_meta, tcu.meta.as_ref(), &mut tool_edit)
                .map(serde_json::Value::Object);
            let status = tcu.fields.status.map(|s| format!("{:?}", s).to_lowercase());
            raw_output_cache.remove_if_final(&tool_call_id, status.as_deref());
            // Re-assert any authoritative title rewrite (see fn doc): an update
            // that carries the subagent/deferred marker classifies (and records)
            // the card, and — the key fix — a later status-only update that LOST
            // the marker but carries the agent's raw (non-agent) title still
            // resolves to the recorded override, so the Agent/delegation card and
            // its child nesting (`getToolName === "agent"`) don't revert to a
            // generic tool call mid-stream. Falls back to the event's own title
            // for never-classified tool calls.
            let title = resolve_rewritten_title(
                agent_type,
                &raw_input,
                &tool_call_id,
                true,
                meta_marks_subagent,
                &mut cb_state.title_overrides,
            )
            .or(tcu.fields.title);
            // The title the dialect has this frame show, unrecorded.
            let title = tool_edit.shown_title.take().or(title);
            emit_with_state(
                state,
                emitter,
                AcpEvent::ToolCallUpdate {
                    tool_call_id,
                    title,
                    status,
                    content,
                    raw_input,
                    raw_output,
                    raw_output_append,
                    locations,
                    meta,
                    images,
                },
            )
            .await;
            // The dialect's events that follow the frame (an OpenCode launch's
            // move to the background, after the completion that shows it
            // there).
            for event in std::mem::take(&mut tool_edit.events_after) {
                emit_with_state(state, emitter, event).await;
            }
        }
        SessionUpdate::CurrentModeUpdate(update) => {
            let mode_id = update.current_mode_id.to_string();
            sync_synthesized_mode_option(state, emitter, &mode_id).await;
            emit_with_state(state, emitter, AcpEvent::ModeChanged { mode_id }).await;
        }
        SessionUpdate::Plan(plan) => {
            emit_with_state(
                state,
                emitter,
                AcpEvent::PlanUpdate {
                    entries: map_plan_entries(&plan),
                },
            )
            .await;
        }
        SessionUpdate::ConfigOptionUpdate(update) => {
            // Agent-initiated push, applied verbatim: it reports what the agent
            // is actually running, and nothing here distinguishes "the user
            // typed /model" from "the agent re-pinned its own default". Logged
            // because it can silently overwrite a value codeg just applied.
            //
            // Whether an establishment-time value gets defended against this is
            // decided one level up, in the idle loop's copy of this arm
            // (`take_asserted_config_drift`) — it has to run BEFORE this emit,
            // which overwrites the state the comparison reads.
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] agent pushed config_option_update: model={:?}",
                current_model_id_from_opts(&map_session_config_options(&update.config_options))
            );
            emit_session_config_options_update(state, emitter, update.config_options).await;
        }
        SessionUpdate::AvailableCommandsUpdate(update) => {
            let commands = available_command_infos(agent_type, &update.available_commands);
            emit_with_state(state, emitter, AcpEvent::AvailableCommands { commands }).await;
            let can_rewind = {
                let s = state.read().await;
                !s.rewind_supported
                    && update
                        .available_commands
                        .iter()
                        .any(|cmd| dialect.rewinds_by_command(&cmd.name, &s))
            };
            if can_rewind {
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::RewindSupported { supported: true, files: false },
                )
                .await;
            }
        }
        SessionUpdate::UsageUpdate(update) => {
            // claude-agent-acp relays Claude Code's rate-limit event here
            // (0.106+): the account's own window figures, for the usage page.
            if let Some(info) = update
                .meta
                .as_ref()
                .and_then(|meta| meta.get("_claude/rateLimit"))
            {
                let (binding, conversation_id) = {
                    let st = state.read().await;
                    (st.usage_limits_binding.clone(), st.conversation_id)
                };
                if let Some(binding) = binding {
                    crate::usage_limits::observe_claude(&binding, conversation_id, info, emitter);
                }
            }
            emit_with_state(
                state,
                emitter,
                AcpEvent::UsageUpdate {
                    used: update.used,
                    size: update.size,
                },
            )
            .await;
        }
        SessionUpdate::SessionInfoUpdate(info) => {
            // The dialect's reading of the `_meta` comes first: what the agent
            // says on this channel besides the title and the goal (OpenCode's
            // sub-agent lifecycle and retry announcement, say), or a frame
            // that is the dialect's alone.
            if let Some(meta) = info.meta.as_ref() {
                if let Some(read) = dialect.session_info(meta, state, &mut cb_state.dialect_state) {
                    let edit = read.await;
                    for event in edit.events {
                        emit_with_state(state, emitter, event).await;
                    }
                    if edit.taken {
                        return;
                    }
                }
            }
            // codex-acp v1.1.0 (#263) reports `/goal` transitions as structured
            // session metadata instead of live "Goal updated (…)" agent text.
            // The goal object rides under ONE of two meta keys, selected per
            // connection at initialize (`SessionState.neutral_goal_channel`,
            // see `session_info_goal_value`): the provider-neutral
            // `_meta.goal` for adapters advertising the goal extension
            // (claude-agent-acp 0.66+, codex-acp 1.2+ — which dropped the
            // legacy key), else the legacy `_meta.codex.goal`. Either way it
            // maps onto codeg's canonical create_goal/update_goal synthetic
            // tool call so the existing goal-card pipeline
            // (groupGoalRuns/GoalCard) renders it — byte-identical to the
            // history path (parsers/codex.rs). Agents publishing no goal meta
            // no-op here. The neutral snapshot's status vocabulary
            // (active|paused|blocked|limited|complete) passes through
            // `normalize_goal_status` unchanged; its extra fields
            // (createdAt/updatedAt/iterations/lastReason/controlMethod)
            // survive inside the marker's raw goal object for the card.
            // `info.title` is the agent's live session name (Codex thread name,
            // Claude ACP 0.69+ generated titles, anyone else who publishes the
            // field). Apply it immediately via a dedicated lifecycle event
            // rather than waiting for the next conversation fetch. Goal-only
            // updates leave title undefined and emit nothing. Identical repeats
            // are skipped (CodeBuddy resends its fallback after every turn).
            // A title that arrives before the row is bound is dropped, not
            // remembered, so a later resend is still accepted. If it never
            // comes back, the next detail load recovers it only for agents
            // whose own transcript carries the name (Codex's session index,
            // Claude's `ai-title`) — a custom ACP agent's is gone, because
            // `parsers/acp_native.rs` records no `session_info_update` and can
            // only ever title a session by its first prompt.
            let raw_title = info.title.value().map(|s| s.as_str());
            if let Some(title) = crate::acp::session_title::wire_title(agent_type, raw_title) {
                crate::acp::session_title::publish_native_title(state, emitter, title).await;
            }
            let neutral_goal_channel = state.read().await.neutral_goal_channel;
            // The dialect's goal reading, when it has one for this frame; the
            // shared one otherwise. A dialect that answers `None` claims
            // nothing, whatever it read of other frames.
            let dialect_goal = dialect.goal_report(info.meta.as_ref(), &mut cb_state.dialect_state);
            let goal = if dialect_goal.is_some() {
                None
            } else {
                session_info_goal_value(neutral_goal_channel, info.meta.as_ref())
            };
            if let Some(report) = dialect_goal {
                if let Some(marker) = report.marker {
                    emit_goal_marker(state, emitter, cb_state, marker).await;
                }
                state.write().await.goal_active = report.active;
            }
            if let Some(goal) = goal {
                let marker =
                    crate::acp::codex_goal::next_goal_marker(&mut cb_state.codex_open_goal, goal);
                if let Some(marker) = marker {
                    emit_goal_marker(state, emitter, cb_state, marker).await;
                }
                // Mirror "a goal run is open" (⟺ the last snapshot was active,
                // see `next_goal_marker`) onto the session state, where
                // `ConnectionManager::goal_control` can read it: only an ACTIVE
                // goal justifies following a pause/clear with an interrupt. A
                // paused goal is not driving anything, so clearing it must
                // leave whatever the user started themselves alone.
                state.write().await.goal_active = cb_state.codex_open_goal.is_some();
            }
            // JetBrains AIR typed session failure (claude-agent-acp 0.67+/
            // codex-acp 1.2+): published only because codeg advertises
            // `clientCapabilities._meta.jetbrains.air` (see
            // `build_client_capabilities`). Valid upserts are forwarded
            // verbatim — the monotonic id+revision merge runs identically in
            // `SessionState::apply_event` and the frontend reducer, so a
            // stale or replayed record is rejected the same way everywhere.
            // A record without usable identity cannot merge and is dropped.
            if let Some(raw) = air_session_failure(info.meta.as_ref()) {
                match parse_session_failure_record(raw) {
                    Some(record) => {
                        emit_with_state(state, emitter, AcpEvent::SessionFailure { record })
                            .await;
                    }
                    None => tracing::debug!(target: "codeg_lib::acp::connection", 
                        "[ACP] dropped AIR sessionFailure without usable id/revision: {raw:?}"
                    ),
                }
            }
            // codex-acp #289 (v1.1.3+): a retryable turn error rides under
            // `_meta.codex.error` (only when `willRetry == true`) and the turn
            // stays alive. Surface a transient retry indicator (the frontend
            // reuses the Claude API-retry banner); it is NOT a turn failure.
            // It is read for a custom agent that runs codex-acp itself, which
            // codeg speaks plain ACP with: a client that advertises AIR gets
            // severity-"warning" failure records instead.
            if let Some((message, error_status)) = codex_retry_indicator(info.meta.as_ref()) {
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::TurnRetrying {
                        message,
                        error_status,
                        // codex-acp reports no retry counters.
                        attempt: None,
                        max_retries: None,
                        retry_delay_ms: None,
                        echoed_in_reply: false,
                        echoed_text: None,
                    },
                )
                .await;
            }
        }
        other => {
            // Unhandled update types, for debugging. DEBUG, not INFO: this arm
            // runs once per `session/update` notification, and `{other:?}` is the
            // whole payload — for a chunk-shaped variant that is the agent's full
            // text. At INFO a single agent emitting an update kind codeg doesn't
            // map would write the entire conversation to disk several times over
            // under the default level (issue #427). Nothing acts on this line;
            // it exists to be read while adding support for a new variant, which
            // is exactly when `debug` is on.
            //
            // The default-level signal for "a variant we don't map swallowed the
            // reply" is not this line but the empty-turn diagnosis: such an
            // update decodes fine, so `TurnOutputProbe::note_update` files it as
            // metadata and the turn reports `MetadataOnly`. Turn `debug` on from
            // there to find out *which* variant.
            tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] Unhandled SessionUpdate: {:?}", other);
        }
    }
}
