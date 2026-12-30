//! [`SessionState::apply_event`]: the one writer of the ACP path's session
//! state, its `AcpEvent` arms, and the delta / tool-call helpers they share.

use chrono::{DateTime, Utc};

use crate::acp::dialect::dialect_for;
use crate::acp::feedback::FeedbackStatus;
use crate::acp::pending_permission::PendingPermissionState;
use crate::acp::plan_approval::PendingPlanApprovalState;
use crate::acp::question::PendingQuestionState;
use crate::acp::types::{AcpEvent, ConnectionStatus, ToolCallImageInfo, TurnCompletionOrigin};
use crate::models::message::MessageRole;

use super::{
    extract_tool_call_id, mode_option_value, point_mode_options_at, ActiveDelegationState,
    LiveContentBlock, LiveMessage, PendingUserMessage, PromptEnd, SessionLastError, SessionState,
    ToolCallOutput, ToolCallState, ToolCallStatus, ToolKind, UsageInfo, MAX_TOOL_APPROVALS,
};

impl SessionState {
    /// 单一分发器：把一个 AcpEvent 应用到 self。注意此方法**不**自增 event_seq——
    /// seq 由 emit_with_state 在外层管理（这样 apply_event 可独立单元测试）。
    pub fn apply_event(&mut self, payload: &AcpEvent) {
        // The personal agent's reply in the making sees every event, before
        // anything below changes the state it reads. `event_seq` is bumped
        // right after this applies (`emit_with_state_built`), so the event's
        // envelope seq is the next one.
        if self.reply_turns.is_active() {
            let turn_open = self.turn_in_flight || self.live_message.is_some();
            self.reply_turns
                .apply(payload, self.event_seq + 1, turn_open);
        }
        let was_prompting = self.status == ConnectionStatus::Prompting;
        // A tool call's status before this event, to spot the moment it settles.
        let tool_call_before = match payload {
            AcpEvent::ToolCall { tool_call_id, .. }
            | AcpEvent::ToolCallUpdate { tool_call_id, .. } => Some(
                self.active_tool_calls
                    .get(tool_call_id)
                    .map(|tc| tc.status.clone()),
            ),
            _ => None,
        };
        self.apply_event_inner(payload);
        self.track_turn_files(payload, was_prompting, tool_call_before);
    }

    /// Keep `crate::agent_turn_files` in step with this connection: a turn
    /// begins on the rise into `Prompting` and ends on the fall out of it (a
    /// normal `TurnComplete` gets one final check; cancel, error and
    /// disconnect just drop the record). Tool calls feed it the Office paths
    /// they name, and each call that settles schedules a confirm.
    fn track_turn_files(
        &mut self,
        payload: &AcpEvent,
        was_prompting: bool,
        tool_call_before: Option<Option<ToolCallStatus>>,
    ) {
        use crate::agent_turn_files as turn_files;
        let is_prompting = self.status == ConnectionStatus::Prompting;
        if !was_prompting && is_prompting {
            turn_files::begin_turn(&self.connection_id, std::time::SystemTime::now());
        }
        if let Some(before) = &tool_call_before {
            match payload {
                AcpEvent::ToolCall {
                    tool_call_id,
                    title,
                    raw_input,
                    locations,
                    ..
                } => self.note_tool_call_files(
                    tool_call_id,
                    Some(title.as_str()),
                    raw_input.as_deref(),
                    locations.as_ref(),
                    before.as_ref(),
                ),
                AcpEvent::ToolCallUpdate {
                    tool_call_id,
                    title,
                    raw_input,
                    locations,
                    ..
                } => self.note_tool_call_files(
                    tool_call_id,
                    title.as_deref(),
                    raw_input.as_deref(),
                    locations.as_ref(),
                    before.as_ref(),
                ),
                _ => {}
            }
        }
        if was_prompting && !is_prompting {
            let normal = matches!(
                payload,
                AcpEvent::TurnComplete { stop_reason, .. }
                    if matches!(stop_reason.as_str(), "end_turn" | "max_tokens" | "max_turn_requests")
            );
            if let Some(job) =
                turn_files::end_turn(&self.connection_id, normal, std::time::SystemTime::now())
            {
                self.push_turn_file_job(job);
            }
        }
    }

    fn note_tool_call_files(
        &mut self,
        tool_call_id: &str,
        title: Option<&str>,
        raw_input: Option<&str>,
        locations: Option<&serde_json::Value>,
        before: Option<&ToolCallStatus>,
    ) {
        use crate::agent_turn_files::{self as turn_files, extract};
        let Some(entry) = self.active_tool_calls.get(tool_call_id) else {
            return;
        };
        let settled = |status: &ToolCallStatus| {
            matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
        };
        let just_settled = settled(&entry.status) && !before.is_some_and(settled);
        // Extract when this event brings a mention: new input that already
        // parses, or a title/locations naming a path (taken as they arrive — a
        // later update may replace them). Once more when the call settles —
        // streamed input may only be complete then, and an extension can
        // straddle two chunks, so that check runs on the assembled input. The
        // cheap extension check skips the walk for the vast majority of calls.
        let event_mentions = (entry.input.is_some()
            && raw_input.is_some_and(extract::mentions_office_extension))
            || title.is_some_and(extract::mentions_office_extension)
            || locations.is_some_and(|l| extract::mentions_office_extension(&l.to_string()));
        let assembled = just_settled.then(|| entry.raw_input_chunks.concat());
        let settled_mentions = assembled.as_deref().is_some_and(|joined| {
            extract::mentions_office_extension(joined)
                || extract::mentions_office_extension(&entry.label)
                || entry
                    .locations
                    .as_ref()
                    .is_some_and(|l| extract::mentions_office_extension(&l.to_string()))
        });
        if event_mentions || settled_mentions {
            let unparsed;
            let input = match (&entry.input, assembled) {
                (Some(value), _) => Some(value),
                (None, Some(joined)) if !joined.is_empty() => {
                    unparsed = serde_json::Value::String(joined);
                    Some(&unparsed)
                }
                _ => None,
            };
            let home = dirs::home_dir();
            let paths = extract::extract_tool_call_paths(
                input,
                Some(entry.label.as_str()).filter(|l| !l.is_empty()),
                entry.locations.as_ref(),
                self.working_dir.as_deref(),
                home.as_deref(),
            );
            turn_files::mention(&self.connection_id, paths);
        }
        if just_settled {
            if let Some(job) = turn_files::confirm_job(&self.connection_id) {
                self.push_turn_file_job(job);
            }
        }
    }

    fn push_turn_file_job(&mut self, job: crate::agent_turn_files::TurnFileJob) {
        // Only reached by callers that never drain (see the field doc).
        const MAX_PENDING_TURN_FILE_JOBS: usize = 64;
        if self.turn_file_jobs.len() >= MAX_PENDING_TURN_FILE_JOBS {
            self.turn_file_jobs.remove(0);
        }
        self.turn_file_jobs.push(job);
    }

    fn apply_event_inner(&mut self, payload: &AcpEvent) {
        match payload {
            AcpEvent::SessionStarted { session_id } => {
                if self.external_id.as_deref() != Some(session_id.as_str()) {
                    self.external_id_changed_at = Some(std::time::SystemTime::now());
                    // The AIR task table is keyed to the session we just left.
                    // Its rows can never settle here again: the adapter
                    // publishes their terminal frames on the OLD session id, and
                    // `AgentSession`'s router stops routing that id to this
                    // connection the moment we attach to the new one. Keeping
                    // them would leave the strip showing tasks that can never
                    // finish and — because a live row exempts this connection
                    // from idle reaping — pin the agent CLI alive for good. A
                    // fork is the ordinary way here: a background task outlives
                    // the turn that started it, and "fork from here" is only
                    // accepted between turns.
                    self.async_tasks.clear();
                    self.async_task_activity_at = None;
                    // A prediction follows the last turn of the session it was
                    // made in; a fork starts from an earlier point of it.
                    self.prompt_suggestion = None;
                    // Remote Control belongs to the session left behind, whose
                    // CLI goes when codeg closes it after the fork.
                    self.remote_control = None;
                }
                self.external_id = Some(session_id.clone());
                // A turn that waited for this session goes on in it.
                if !(self.turn_in_flight && self.status == ConnectionStatus::Prompting) {
                    self.status = ConnectionStatus::Connected;
                }
                // A new establishment begins: its selectors are transitional
                // until the `SelectorsReady` that follows it.
                self.selectors_settling = true;
                // One that may use a single provider only is still checked
                // against it (`AcpDialect::source_refusal`), and one of an
                // agent that needs a model for having one
                // (`AcpDialect::needs_a_model`): whoever waits hears of a
                // refusal instead of being handed a connection that is about
                // to end.
                let needs_a_model = dialect_for(self.agent_type).needs_a_model(self.agent_type);
                if self.opencode_limit.is_none() && self.launch_provider.is_none() && !needs_a_model
                {
                    self.tell_session_started();
                }
            }
            AcpEvent::StatusChanged { status } => {
                // Diagnostic only (no behavior change): StatusChanged was
                // never logged anywhere, so there was no way to confirm from
                // the log alone whether a held-open turn (claude-agent-acp
                // v0.59.0's #870) actually stayed `Prompting` through an async
                // sub-agent's full lifecycle, or settled earlier than assumed.
                // The suppression filter reads live `Prompting` status and is
                // only correct if the hold behaves as documented.
                tracing::info!(target: "codeg_lib::acp::session_state", 
                    "[ACP] status_changed session={:?} {:?} -> {status:?}",
                    self.external_id,
                    self.status
                );
                if matches!(status, ConnectionStatus::Prompting) {
                    // Match the live frontend reducer: a new prompt starts a
                    // new error scope, so stale recoverable errors must not be
                    // resurrected by a later snapshot attach.
                    self.last_error = None;
                    // ...and a new turn starts from an empty live message, as
                    // the reducer's does here. Anything in it now arrived
                    // between turns, which no client rendered: left in place it
                    // would open this turn's snapshot — a client attaching
                    // mid-turn would render it twice, since a custom agent's
                    // history already holds it as a turn of its own — and this
                    // turn's captured result. `begin_agent_initiated_turn`
                    // does the same for a turn the agent starts itself. The
                    // tool-call table stays: it is cleared at `TurnComplete`,
                    // and nothing renders an entry the live message no longer
                    // references.
                    self.live_message = None;
                    // The prediction was for this prompt's place: whatever the
                    // user sent, it is spent (the adapter clears its copy the
                    // same way).
                    self.prompt_suggestion = None;
                }
                if matches!(
                    status,
                    ConnectionStatus::Disconnected | ConnectionStatus::Error
                ) {
                    // Remote Control ran in the agent CLI, which is gone.
                    self.remote_control = None;
                }
                self.status = status.clone();
            }
            AcpEvent::SessionModes { modes } => {
                self.current_mode = Some(modes.current_mode_id.clone());
                self.modes = Some(modes.clone());
            }
            AcpEvent::ModeChanged { mode_id } => {
                self.current_mode = Some(mode_id.clone());
                // Keep `modes.current_mode_id` consistent with the latched
                // `current_mode`. Snapshot consumers read `modes.current_mode_id`
                // directly (the frontend's `denormalizeSnapshot` does not look
                // at the separate `current_mode` field), so without this sync
                // a session that has switched modes would hydrate post-refresh
                // showing the original default — even though the live event
                // stream has long since corrected it.
                if let Some(modes) = self.modes.as_mut() {
                    modes.current_mode_id = mode_id.clone();
                }
                // And the other way round from `SessionConfigOptions` below: a
                // `session/set_mode` that Antigravity 1.5.2 answers with `{}`
                // pushes no option list, so its mode selector would keep the
                // old mode — on screen, and in the row, where the next connect
                // replays the selector over this switch (#1309).
                if let Some(options) = self.config_options.as_mut() {
                    point_mode_options_at(options, mode_id);
                }
            }
            AcpEvent::ComposerModeChanged { mode_id, explicit } => {
                self.composer_mode_id = mode_id.clone();
                if *explicit {
                    self.composer_mode_touched = true;
                }
            }
            AcpEvent::SessionConfigOptions { config_options } => {
                // The composer shows an agent's mode as its `mode` config
                // option whenever it has config options, so a pick goes out as
                // `session/set_config_option` — and Google Antigravity 1.5.2
                // answers that without a `current_mode_update`. Follow the
                // option here, or `modes` keeps the old mode: the row would
                // save it as the conversation's mode and the next connect would
                // `session/set_mode` the agent back to it (#1309).
                if let Some(mode_id) = self
                    .modes
                    .as_ref()
                    .and_then(|modes| mode_option_value(config_options, modes))
                {
                    self.current_mode = Some(mode_id.clone());
                    if let Some(modes) = self.modes.as_mut() {
                        modes.current_mode_id = mode_id;
                    }
                }
                self.config_options = Some(config_options.clone());
            }
            AcpEvent::SessionConfigStale { stale, kind } => {
                self.config_stale = *stale;
                self.config_stale_kind = if *stale { Some(*kind) } else { None };
            }
            AcpEvent::PromptCapabilities {
                prompt_capabilities,
            } => {
                self.prompt_capabilities = Some(prompt_capabilities.clone());
            }
            AcpEvent::ForkSupported { supported } => {
                self.fork_supported = *supported;
            }
            AcpEvent::RewindSupported { supported, files } => {
                self.rewind_supported = *supported;
                self.rewind_files = *files;
            }
            // The binding it names is written with it, under the same lock
            // (`connection::spawn_agent_connection`); the snapshot reads the
            // report id from the binding.
            AcpEvent::UsageLimitsReport { .. } => {}
            AcpEvent::AvailableCommands { commands } => {
                self.available_commands = commands.clone();
            }
            AcpEvent::UsageUpdate { used, size } => {
                self.usage = Some(UsageInfo {
                    used: *used,
                    size: *size,
                });
            }
            AcpEvent::PromptSuggestion { text } => {
                self.prompt_suggestion = text.clone();
            }
            AcpEvent::RemoteControl { remote_control } => {
                self.remote_control = remote_control.clone();
            }
            AcpEvent::ContentDelta {
                text,
                parent_tool_use_id,
                ..
            } => {
                // Subagent-attributed chunks accumulate only while the turn
                // is live. Out-of-turn parented chunks (an async subagent
                // still streaming after its parent turn settled) must not
                // resurrect a stale `live_message` via `ensure_live_message`
                // — a snapshot would then hand that ghost to every client
                // (the same disease the #870 held-turn work fenced off).
                // Main-thread chunks keep today's unconditional append.
                self.settle_retry_incidents_on_progress();
                if parent_tool_use_id.is_none() || self.status == ConnectionStatus::Prompting {
                    self.append_text_delta(text, parent_tool_use_id.as_deref());
                }
            }
            AcpEvent::Thinking {
                text,
                parent_tool_use_id,
                ..
            } => {
                self.settle_retry_incidents_on_progress();
                if parent_tool_use_id.is_none() || self.status == ConnectionStatus::Prompting {
                    self.append_thinking_delta(text, parent_tool_use_id.as_deref());
                }
            }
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
            } => {
                self.settle_retry_incidents_on_progress();
                self.upsert_tool_call(
                    tool_call_id,
                    Some(kind),
                    Some(title),
                    Some(status),
                    content.as_deref(),
                    raw_input.as_deref(),
                    raw_output.as_deref(),
                    locations.as_ref(),
                    meta.as_ref(),
                    images.as_deref(),
                );
                // Anchor the tool call in `live_message.content` so snapshot
                // reload preserves position relative to surrounding text /
                // thinking blocks. Idempotent by id: a second ToolCall (or a
                // ToolCallUpdate, see below) for the same id must not push a
                // duplicate ref. Mirrors text/thinking deltas in lazily
                // creating `live_message` if absent.
                self.push_tool_call_ref_if_absent(tool_call_id);
            }
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                title,
                status,
                content,
                raw_input,
                raw_output,
                locations,
                meta,
                images,
                ..
            } => {
                // The end of a call this turn doesn't have, and nothing that
                // names it: the late word on an earlier turn's (a command Kimi
                // Code left in the background), which the item mapper brings to
                // that turn's card. Anchored here it would be a nameless call
                // of this turn's, or of none, and cut the reply where
                // `last_assistant_text` starts reading it.
                let ends = matches!(status.as_deref(), Some("completed" | "failed"));
                let says_what = title.is_some() || raw_input.is_some() || meta.is_some();
                if ends && !says_what && !self.active_tool_calls.contains_key(tool_call_id) {
                    self.last_activity_at = Utc::now();
                    return;
                }
                self.upsert_tool_call(
                    tool_call_id,
                    None,
                    title.as_deref(),
                    status.as_deref(),
                    content.as_deref(),
                    raw_input.as_deref(),
                    raw_output.as_deref(),
                    locations.as_ref(),
                    meta.as_ref(),
                    images.as_deref(),
                );
                // Defensive: if a ToolCallUpdate arrives before its initial
                // ToolCall (unusual ordering / replay), ensure the ref block
                // still gets anchored. Idempotent so the normal-flow case is
                // a no-op here.
                self.push_tool_call_ref_if_absent(tool_call_id);
            }
            AcpEvent::PermissionRequest {
                request_id,
                tool_call,
                options,
                queued,
            } => {
                let tc_id = extract_tool_call_id(tool_call);
                self.pending_permission = Some(PendingPermissionState {
                    request_id: request_id.clone(),
                    tool_call_id: tc_id,
                    tool_call: tool_call.clone(),
                    options: options.clone(),
                    created_at: Utc::now(),
                    queued: *queued,
                });
            }
            AcpEvent::PermissionQueueDepth { depth } => {
                // Depth-only update: the visible card is unchanged, so touch
                // nothing else. A no-op when no card is up (a late depth event
                // after a drain must not resurrect one).
                if let Some(pending) = self.pending_permission.as_mut() {
                    pending.queued = *depth;
                }
            }
            AcpEvent::PermissionResolved { request_id, .. } => {
                // Drop the snapshot's pending_permission iff the resolved
                // request matches the current one. Without the id check, a
                // late-arriving resolved event for an already-replaced
                // request could wipe the live dialog out from under the
                // user.
                if matches!(
                    &self.pending_permission,
                    Some(p) if p.request_id == *request_id,
                ) {
                    self.pending_permission = None;
                }
            }
            AcpEvent::ToolApproval { approval } => {
                // One record per call: a later answer about the same call
                // replaces the earlier one and moves to the newest end.
                self.tool_approvals
                    .retain(|a| a.tool_call_id != approval.tool_call_id);
                self.tool_approvals.push(approval.clone());
                if self.tool_approvals.len() > MAX_TOOL_APPROVALS {
                    let excess = self.tool_approvals.len() - MAX_TOOL_APPROVALS;
                    self.tool_approvals.drain(..excess);
                }
            }
            AcpEvent::QuestionRequest {
                question_id,
                questions,
            } => {
                self.pending_question = Some(PendingQuestionState {
                    question_id: question_id.clone(),
                    questions: questions.clone(),
                    created_at: Utc::now(),
                });
            }
            AcpEvent::QuestionResolved { question_id, .. } => {
                // Mirror `PermissionResolved`: only clear when the resolved id
                // matches the current one, so a late event for an already-
                // replaced question can't wipe a live card from under the user.
                if matches!(
                    &self.pending_question,
                    Some(p) if p.question_id == *question_id,
                ) {
                    self.pending_question = None;
                }
            }
            AcpEvent::PlanApprovalRequest {
                approval_id,
                tool_call_id,
                plan_markdown,
            } => {
                self.pending_plan_approval = Some(PendingPlanApprovalState {
                    approval_id: approval_id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    plan_markdown: plan_markdown.clone(),
                    created_at: Utc::now(),
                });
            }
            AcpEvent::AskDelegate { delegate } => {
                self.ask_delegate = *delegate;
            }
            // A notification for the windows; nothing to keep.
            AcpEvent::AskForwarded { .. } => {}
            AcpEvent::PlanApprovalResolved { approval_id, .. } => {
                // Mirror `QuestionResolved`: only clear when the resolved id
                // matches the current one, so a late event for an already-
                // replaced approval can't wipe a live card from under the user.
                if matches!(
                    &self.pending_plan_approval,
                    Some(p) if p.approval_id == *approval_id,
                ) {
                    self.pending_plan_approval = None;
                }
            }
            AcpEvent::TurnComplete {
                origin,
                stop_reason,
                failure,
                ..
            } => {
                // Diagnostic only (no behavior change): pairs with the
                // StatusChanged log above. This is the ACTUAL point the turn
                // settles (`self.status` flips to `Connected` right below,
                // bypassing StatusChanged entirely) — needed to tell whether
                // claude-agent-acp v0.59.0's #870 held the turn open through
                // an async sub-agent's full lifecycle, or settled earlier.
                // `background_outstanding` at this instant shows whether a
                // sub-agent/shell the watcher still considers live was
                // outstanding when the ORIGINAL turn settled.
                tracing::info!(target: "codeg_lib::acp::session_state", 
                    "[ACP] turn_complete session={:?} stop_reason={stop_reason} background_outstanding={}",
                    self.external_id,
                    self.background_outstanding
                );
                // See `last_turn_ended_abnormally`'s doc comment: any reason
                // other than a normal end-of-turn means this turn's content
                // may never have reached the wire.
                self.last_turn_ended_abnormally = stop_reason != "end_turn";
                // AIR retry warnings resolve at the CLEAN turn boundary —
                // adapters never publish resolution (see
                // `SessionFailureRecord`), and a warning that ESCALATED
                // instead was already overwritten by a higher-revision
                // severity-"error" upsert on the same id before this event
                // (a turn's terminal failure rides the prompt RESPONSE
                // `_meta` and the loop emits it first — see
                // `response_session_failure`), so this only settles genuinely
                // recovered retry incidents. Every OTHER stop reason
                // (cancelled / empty / refusal / …) ended a turn that did NOT
                // recover: settling there painted a still-dead connection as
                // a recovered warning (2026-08-15 field report), so those
                // leave the warnings active — the `UserMessage` arm's
                // settle-all still sweeps them at the next prompt.
                //
                // Incidents that recovered MID-turn were already settled by
                // `settle_retry_incidents_on_progress`; this boundary catches
                // the ones still in flight at the end, plus the
                // category-"unknown" notices that progress deliberately skips.
                if stop_reason == "end_turn" {
                    for failure in self.session_failures.values_mut() {
                        if failure.severity == "warning" {
                            failure.resolved = true;
                        }
                    }
                }
                // Snapshot the just-finished turn's FINAL assistant text — what
                // `get_delegation_status` returns as the child result. We take
                // the Text blocks that follow the LAST tool call (the agent's
                // concluding answer), skipping any trailing Thinking/Plan blocks:
                // a `PlanUpdate` is always re-appended at the end of content, so a
                // trailing-only scan would wrongly drop the answer sitting before
                // it. No tool calls → all the turn's text. A turn ending on a tool
                // call (no concluding text) → empty, which CLEARS the field so a
                // prior turn's text can't leak as this turn's result; the LLM
                // reads the full result by opening the child session instead.
                //
                // Cleared FIRST, because a turn can end with no live message at
                // all — cancelled before it produced anything, or one whose only
                // chunk was an empty text delta (dropped by
                // `append_text_delta`). Leaving the field alone there would
                // serve the PREVIOUS turn's answer as this turn's result.
                //
                // Guarded on the turn actually being open, because
                // `TurnComplete` has three emitters (stop-reason message,
                // prompt response, and the cancel path — which deliberately
                // does not wait for the agent, so its response can bring a
                // second one). A repeat must not wipe the text the first one
                // captured.
                let open = self.turn_in_flight || self.live_message.is_some();
                if open {
                    self.last_assistant_text = None;
                    self.last_turn_progress = self.turn_progress();
                    self.last_turn_error = self
                        .live_message
                        .as_ref()
                        .and_then(|live| live.turn_error.clone())
                        .or_else(|| failure.clone());
                    self.last_turn_completed_at = Some(Utc::now());
                }
                if let Some(live) = self.live_message.as_ref() {
                    let after_last_tool_call = live
                        .content
                        .iter()
                        .rposition(|b| matches!(b, LiveContentBlock::ToolCallRef { .. }))
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    let assembled: String = live.content[after_last_tool_call..]
                        .iter()
                        .filter_map(|b| match b {
                            // Main-thread text only: a subagent's trailing
                            // prose (parented blocks, claude-agent-acp ≥0.63
                            // subagent transcripts) is the CHILD's voice and
                            // must never read as the parent's delegation
                            // result.
                            LiveContentBlock::Text {
                                text,
                                parent_tool_use_id: None,
                            } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<&str>>()
                        .join("");
                    if !assembled.trim().is_empty() {
                        self.last_assistant_text = Some(assembled);
                    }
                }
                if open && *origin == TurnCompletionOrigin::Prompt {
                    self.last_prompt_end = Some(PromptEnd {
                        // Numbered right after it is applied.
                        seq: self.event_seq + 1,
                        stop_reason: stop_reason.clone(),
                        failure: failure.clone(),
                        error: self.last_turn_error.clone(),
                        reply: self.last_assistant_text.clone(),
                    });
                }
                self.live_message = None;
                self.active_tool_calls.clear();
                self.qoder_ask_replies.clear();
                self.antigravity_answered_elicitations.clear();
                self.permission_matched_calls.clear();
                // The turn's user prompt is no longer "in flight" — the
                // assistant reply is done and the transcript is the source of
                // truth. Clear it so a post-turn snapshot doesn't carry a stale
                // pending user message into a fresh attach.
                self.pending_user_message = None;
                self.pending_user_message_started_at = None;
                // Turn finished: release the concurrency gate so the next prompt
                // is accepted. (All connection-alive turn endings — normal,
                // cancel, stop-reason — emit TurnComplete; disconnect/error
                // discard the state entirely, so no stale flag can outlive them.)
                // A turn the agent started itself never held the gate; a set
                // flag then belongs to a prompt admitted while it ran.
                if !self.agent_initiated_turn {
                    self.turn_in_flight = false;
                }
                self.agent_initiated_turn = false;
                // Same edge, the identity half: anyone holding "the turn I was
                // admitted against" can now see that it is gone, even if a new
                // turn sets `turn_in_flight` again before they look.
                self.turns_completed = self.turns_completed.saturating_add(1);
                // The prompt that has the row may still be waiting for its
                // turn: a turn of the agent's own ended, or the one before is
                // told only now.
                if let Some(before) = self.row_prompt {
                    if *origin == TurnCompletionOrigin::Prompt && self.turns_completed > before {
                        self.row_prompt = None;
                    } else {
                        self.row_taken_at = Some(self.event_seq + 1);
                    }
                }
                // NOTE: `active_delegations` is intentionally NOT cleared here.
                // A running delegation's child runs in the background long after
                // the parent's `delegate_to_agent` tool call returns and this
                // turn completes; clearing it would drop the running binding from
                // the snapshot the instant the parent turn ends (the original
                // web-only bug). It's removed per-entry by `DelegationCompleted`.
                self.pending_permission = None;
                // A blocked `ask_user_question` can't outlive its turn: if the
                // turn ends (cancel / stop) the card is moot. The backend's
                // answer one-shot is declined by the connection loop right after
                // this event (see the turn exit's question sweep) — usually the
                // listener's peer-close got there first; this just keeps the
                // snapshot honest.
                self.pending_question = None;
                // Likewise a blocked `exit_plan_mode` approval: the parked ext
                // responder is drained by the connection's teardown/cancel path;
                // this just keeps the snapshot honest if the turn settles first.
                self.pending_plan_approval = None;
                self.status = ConnectionStatus::Connected;
            }
            AcpEvent::UserMessage {
                message_id, blocks, ..
            } => {
                // Capture the in-flight user prompt so a client attaching
                // mid-turn renders the user turn from the snapshot (the
                // one-shot event won't replay for it). Cleared on TurnComplete.
                self.pending_user_message = Some(PendingUserMessage {
                    message_id: message_id.clone(),
                    blocks: blocks.clone(),
                });
                // Reference instant for the in-flight prompt's recency check in
                // `apply_in_flight_message_id`. Set here (not at manager enqueue)
                // so it tracks `pending_user_message` exactly. Truncated to
                // whole milliseconds: the gate compares this against parsed
                // turn timestamps that carry at most millisecond precision
                // (Cursor's journal upgrade rewrites the in-flight user turn
                // to a millisecond send stamp taken right after this event
                // applies — sub-ms residue here would push the threshold past
                // that stamp and unstamp the turn). The shed sub-ms window
                // cannot admit a prior identical prompt: no agent turn
                // round-trips in under a millisecond.
                let now = Utc::now();
                self.pending_user_message_started_at =
                    DateTime::from_timestamp_millis(now.timestamp_millis());
                // Live-feedback notes are turn-scoped steering: a new user turn
                // starts with a clean slate. The previous turn's notes (read or
                // not) are history at this point; the frontend's "agent didn't
                // read your note → resend" fallback already had its post-turn
                // window before this next prompt arrives. What prompt
                // admission kept beside a pulled note goes with it (a note
                // exchanged for a resend keeps its original under its handle).
                crate::acp::prompt_admission::forget_pending_feedback(
                    &self.connection_id,
                    self.feedback.iter().map(|note| note.id.as_str()),
                );
                self.feedback.clear();
                // A new user turn supersedes any stale pending question.
                self.pending_question = None;
                // Likewise a stale plan approval: a new turn started without a
                // clean TurnComplete (fork/resume re-prompt, error recovery, or a
                // queued prompt sent instead of answering) must not leave a dead
                // approval in the snapshot for a mid-turn attach to render.
                self.pending_plan_approval = None;
                // Starting a prompt past an active AIR failure acknowledges it
                // — settle EVERYTHING, mirroring the frontend reducer's
                // prompt-start settle so a client hydrating mid-turn doesn't
                // resurrect an error the owner already acted on. Entries stay
                // in the table as revision watermarks; a failure that is
                // still real re-arms via a higher revision on the same id.
                for failure in self.session_failures.values_mut() {
                    failure.resolved = true;
                }
            }
            AcpEvent::ConversationLinked {
                conversation_id,
                folder_id,
                ..
            } => {
                self.conversation_id = Some(*conversation_id);
                self.folder_id = Some(*folder_id);
                // A title published before this bind was dropped (no row yet).
                // Forget the skip-cache so a later resend of the same string
                // is not suppressed.
                self.last_native_title = None;
            }
            AcpEvent::PlanUpdate { entries } => {
                // Replace any existing Plan block, then append at end.
                // Mirrors the frontend's PLAN_UPDATE reducer semantic: there
                // is at most one plan block, always at the current end of
                // content. `Vec<PlanEntryInfo>` is converted to
                // `serde_json::Value` because the wire-side `Plan` variant
                // stores it opaquely (frontend casts back to PlanEntryInfo[]).
                let live = self.ensure_live_message();
                live.content
                    .retain(|b| !matches!(b, LiveContentBlock::Plan { .. }));
                live.content.push(LiveContentBlock::Plan {
                    entries: serde_json::to_value(entries).unwrap_or(serde_json::Value::Null),
                });
            }
            AcpEvent::ConversationStatusChanged { .. } => {
                // No-op on purpose. Conversation row `status` is row-level
                // metadata persisted by the lifecycle subscriber / send_prompt
                // path, not in-flight session state — snapshot consumers read
                // status via the conversation list endpoints, not via
                // `LiveSessionSnapshot`. Listed explicitly (rather than swept
                // up by the catchall) so the no-op is intentional and grep-able.
            }
            AcpEvent::SelectorsReady => {
                // Latches once. Snapshot exposes this so a fresh frontend (e.g.
                // after browser refresh) can tell the initial handshake is
                // already done — the event fires only once per connection.
                self.selectors_ready = true;
                self.selectors_settling = false;
                self.tell_session_started();
            }
            AcpEvent::Error {
                message,
                code,
                details,
                ..
            } => {
                // Capture so post-mortem readers (probe path, debug
                // snapshots) can surface the agent's own error message
                // after the connection task has cleaned up its map
                // entry. The same payload is independently emitted
                // through the event channel for live chat-side UX.
                self.note_error(SessionLastError {
                    message: message.clone(),
                    code: code.clone(),
                    details: details.clone(),
                });
            }
            AcpEvent::SessionLoadFailed { message, code, .. } => {
                // The clients that watched it show a banner of its own; the
                // rest read it here.
                self.note_error(SessionLastError {
                    message: message.clone(),
                    code: Some(code.clone()),
                    details: None,
                });
            }
            AcpEvent::DelegationStarted {
                parent_tool_use_id,
                child_connection_id,
                child_conversation_id,
                agent_type,
                task_preview,
                task_id,
                assistant_id,
                assistant_name,
                bot_uid,
                ..
            } => {
                // Record the running delegation so the binding is snapshot-
                // recoverable (survives this connection's TurnComplete and any
                // re-attach on the snapshot path). The broker only emits this for
                // a REAL (non-synthetic) parent_tool_use_id, so synthetic-fallback
                // cards never create a phantom entry here — they rely on the
                // parent tool output (see DelegatedSubThread's ack fallback).
                self.active_delegations.insert(
                    parent_tool_use_id.clone(),
                    ActiveDelegationState {
                        parent_tool_use_id: parent_tool_use_id.clone(),
                        child_connection_id: child_connection_id.clone(),
                        child_conversation_id: *child_conversation_id,
                        agent_type: *agent_type,
                        task_preview: task_preview.clone(),
                        task_id: task_id.clone(),
                        assistant_id: *assistant_id,
                        assistant_name: assistant_name.clone(),
                        bot_uid: bot_uid.clone(),
                    },
                );
            }
            AcpEvent::DelegationChildRunning {
                child_connection_id,
                running,
            } => {
                if *running {
                    self.delegated_children.insert(child_connection_id.clone());
                } else {
                    self.delegated_children.remove(child_connection_id);
                }
            }
            AcpEvent::DelegationCompleted {
                parent_tool_use_id, ..
            } => {
                // A running delegation finished: drop it from the live set. Its
                // terminal status/result reaches the LLM via
                // `get_delegation_status` and the UI via the live
                // `DelegationCompleted` event (DelegationProvider) or, on a cold
                // load, the child's persisted DB row (`inject_delegation_meta`).
                // Retaining it would turn this map into an unbounded history log;
                // it is deliberately only the in-flight set.
                self.active_delegations.remove(parent_tool_use_id);
            }
            AcpEvent::FeedbackSubmitted { item } => {
                // Idempotent by id (replay / double-attach safe): append only if
                // this note isn't already tracked. The authoritative append is
                // here so snapshot replay reconstructs the same list the live
                // node holds.
                if !self.feedback.iter().any(|f| f.id == item.id) {
                    let mut item = item.clone();
                    // Enforce the per-turn attachment budget HERE, under the
                    // same `&mut self` that appends, because this is the only
                    // authorized writer. Checking it at the submit site instead
                    // would be a read followed by a write with an agent
                    // round-trip in between: two steers admitted concurrently
                    // would both read the same retained total, both pass, and
                    // both retain — and a replay/attach node applying this
                    // event would not be bounded at all. One critical section
                    // makes the bound hold however the note got here.
                    //
                    // Only the RETAINED copy is trimmed. The note still
                    // delivers and the event still carried its blocks to
                    // whoever is attached right now; what the budget protects
                    // is this list, which outlives the event and is rebuilt
                    // into every snapshot.
                    if let Some(blocks) = item.blocks.as_deref() {
                        let retained: usize = self
                            .feedback
                            .iter()
                            .filter_map(|f| f.blocks.as_deref())
                            .map(crate::acp::feedback::attachment_bytes)
                            .sum();
                        let incoming = crate::acp::feedback::attachment_bytes(blocks);
                        if retained.saturating_add(incoming)
                            > crate::acp::feedback::MAX_FEEDBACK_ATTACHMENT_BYTES_PER_TURN
                        {
                            tracing::warn!(target: "codeg_lib::acp::session_state", 
                                "[ACP][feedback] steer attachments exceed the per-turn \
                                 budget (retained={retained} incoming={incoming}); \
                                 keeping the note without them"
                            );
                            item.blocks = None;
                        }
                    }
                    self.feedback.push(item);
                }
            }
            AcpEvent::FeedbackConsumed { ids, delivered_at } => {
                // Flip the named pending notes to Delivered. Idempotent: an id
                // already Delivered (the emitting node marked it directly under
                // the write lock; this re-apply is for replay/attach nodes) is
                // skipped. Order-independent and safe to apply more than once.
                for f in self.feedback.iter_mut() {
                    if matches!(f.status, FeedbackStatus::Pending | FeedbackStatus::Sent) && ids.contains(&f.id) {
                        f.status = FeedbackStatus::Delivered;
                        f.delivered_at = Some(*delivered_at);
                    }
                }
            }
            AcpEvent::FeedbackFailed { id, message } => {
                if let Some(note) = self.feedback.iter_mut().find(|f| f.id == *id && f.status == FeedbackStatus::Sent) {
                    note.status = FeedbackStatus::Failed;
                    note.delivery_error = Some(message.clone());
                }
            }
            AcpEvent::BackgroundActivity {
                turns,
                outstanding,
                outstanding_tasks,
                ..
            } => {
                if let Some(reply) = last_assistant_reply(turns) {
                    self.last_background_reply = Some((Utc::now(), reply));
                }
                // Mirror the watcher's authoritative accounting so the idle
                // sweeps can exempt this connection while background work is
                // pending. The turns/settled payloads are frontend-only; the
                // trailing `last_activity_at = now` below additionally resets
                // the backend idle timer on every batch of transcript activity.
                self.background_outstanding = *outstanding;
                self.background_outstanding_tasks = outstanding_tasks.clone();
                self.background_activity_at = Some(Utc::now());
            }
            AcpEvent::BackgroundTaskProgress { .. } => {
                // Its numbers go to the transcript's item. The tick itself is the agent
                // saying a background child is alive right now, so it refreshes
                // the keep-alive clock the outstanding count is bounded by.
                self.background_activity_at = Some(Utc::now());
            }
            AcpEvent::SessionFailure { record } => {
                // Monotonic per-id merge — the SAME rule the frontend reducer
                // applies, so a replayed/out-of-order upsert (claude re-sends
                // still-active failures on session/load) is dropped
                // identically on every consumer. Equal revisions are rejected
                // too: an upsert is only ever re-delivered verbatim, never
                // legitimately revised in place. A fresh (higher-revision)
                // upsert re-arms `resolved = false` — id reuse is how codex
                // escalates a retry warning into the turn's terminal error.
                let accept = self
                    .session_failures
                    .get(&record.id)
                    .is_none_or(|existing| record.revision > existing.revision);
                if accept {
                    // The reply chunk that told this failure is no reply: a
                    // snapshot taken before `TurnComplete` must not hand it to
                    // an attaching client as one (the frontend reducer drops it
                    // the same way for the clients already watching).
                    if let Some(echo) = record.echo().filter(|_| record.severity == "error") {
                        if let Some(live) = self.live_message.as_mut() {
                            drop_echoed_failure_text(&mut live.content, echo, false);
                        }
                    }
                    // A terminal record told during the turn closes it: the
                    // snapshot keeps the line, as a watching client's reducer
                    // does (`TURN_FAILED`), so an attach before `TurnComplete`
                    // does not lose it. A blank title is left to the clients,
                    // which word it from the category.
                    let title = record.title.trim();
                    let turn_open = self.turn_in_flight || self.agent_initiated_turn;
                    if record.severity == "error" && turn_open && !title.is_empty() {
                        self.ensure_live_message().turn_error = Some(title.to_string());
                    }
                    if record.severity != "warning" && !record.resolved && turn_open {
                        self.turn_failure = Some(title.to_string());
                    }
                    self.session_failures
                        .insert(record.id.clone(), record.clone());
                }
            }
            AcpEvent::SessionNotice { .. } => {
                // Deliberately keeps NOTHING. Unlike its `SessionFailure`
                // neighbour a notice is not a record: the RFD gives it no id to
                // merge on, no revision to reject and no history position, and
                // says outright that an agent must not rely on one being
                // received or seen. So there is nothing for the snapshot to
                // carry — a client that attaches mid-session has not missed
                // state, it has missed an event, and re-raising a past toast on
                // every attach would be worse than silence.
                //
                // How a notice is presented (a toast, kept in the client's own
                // alert list) is the client's business: storing one here
                // would bring it back on every snapshot.
            }
            AcpEvent::AsyncTask { delta } => {
                // The SAME merge the frontend reducer applies, so a client
                // seeded from the snapshot and one that watched every delta
                // hold identical rows. Only a `spawned` frame may create:
                // progress naming an unknown task means we failed to read its
                // announcement, and a row we can't name or type is worse than
                // no row (see `AsyncTaskDelta::spawned`).
                match self.async_tasks.get_mut(&delta.task_id) {
                    Some(existing) => delta.apply_to(existing),
                    None if delta.spawned => {
                        self.async_tasks
                            .insert(delta.task_id.clone(), delta.to_record());
                    }
                    None => {
                        tracing::debug!(target: "codeg_lib::acp::session_state", 
                            task_id = %delta.task_id,
                            "[ACP] ignoring async-task delta for an unannounced task"
                        );
                    }
                }
                // Stamped for EVERY delta, including one we just dropped: the
                // adapter is demonstrably still talking about background work
                // on this connection, which is the only thing the keep-alive
                // window asks.
                self.async_task_activity_at = Some(Utc::now());
            }
            AcpEvent::TurnRetrying {
                message,
                echoed_in_reply: true,
                echoed_text,
                ..
            } => {
                // The banner itself stays out of the snapshot (below), but the
                // reply chunk that told the failure is no reply: cut the same
                // way as a terminal record's echo, and as the frontend reducer
                // does for the clients already watching.
                if let Some(live) = self.live_message.as_mut() {
                    let echo = echoed_text.as_deref().unwrap_or(message);
                    drop_echoed_failure_text(&mut live.content, echo, true);
                }
            }
            AcpEvent::ConfigOptionRejected { .. }
            | AcpEvent::TurnRetrying { .. }
            | AcpEvent::NativeSessionTitle { .. }
            | AcpEvent::TranscriptRolledOver { .. }
            | AcpEvent::PromptRewritten { .. }
            | AcpEvent::BackgroundWorkEnded { .. }
            | AcpEvent::ConnectionReplaced { .. }
            | AcpEvent::UserPromptSent { .. } => {
                // 这些事件不直接修改 SessionState 的可见字段。
                // UserPromptSent 是纯通知事件，仅供 chat-channel 推送消费。
                // BackgroundWorkEnded 同样只供「已完成」提醒消费。
                // TurnRetrying 是前端瞬态提示（重试横幅），不进快照——回合边界会清除它。
                // ConfigOptionRejected 是对一次交互的提示（选择器被降级/拒绝），
                // 权威值已由紧随其后的 SessionConfigOptions 落进快照。
            }
        }
        self.last_activity_at = Utc::now();
    }

    /// Fire the dedup waiter (if any). Take()-and-send is single-shot: a
    /// duplicate SessionStarted (replay, agent re-init) finds None here and is
    /// a no-op, which is exactly the desired idempotent behavior. send returns
    /// Err only when the receiver dropped (timeout already fired in
    /// spawn_agent) — also a no-op.
    fn tell_session_started(&mut self) {
        if let Some(tx) = self.session_started_tx.take() {
            let _ = tx.send(());
        }
    }

    /// Keep the session's latest error, and, while a connect still waits for
    /// the session to open, leave it for that one too.
    fn note_error(&mut self, error: SessionLastError) {
        if self.session_started_tx.is_some() {
            *self
                .start_failure
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error.clone());
        }
        self.last_error = Some(error);
    }

    /// Lazily initialize `self.live_message` and return a mutable reference
    /// to it. Centralizes the "create-if-absent" pattern shared by the
    /// text/thinking delta appenders, the tool-call ref pusher, and the
    /// plan-update applier.
    fn ensure_live_message(&mut self) -> &mut LiveMessage {
        if self.live_message.is_none() {
            self.live_message = Some(LiveMessage {
                id: format!("live-{}", uuid::Uuid::new_v4()),
                role: MessageRole::Assistant,
                content: Vec::new(),
                started_at: Utc::now(),
                turn_error: None,
            });
        }
        self.live_message
            .as_mut()
            .expect("live_message just initialized")
    }

    /// Settle in-flight AIR retry incidents because the turn produced output
    /// again — codex's own `completeRetryIncidentOnTurnProgress`: the warning
    /// goes up when the upstream drops, and the next chunk is the proof it came
    /// back. Mirrors the frontend's `"retry_incidents"` settle scope.
    ///
    /// Category "unknown" is deliberately left alone: it is where BOTH adapters
    /// route non-incident notices (codex config/skill-budget warnings, claude
    /// `model_refusal_fallback` advisories). Nothing "recovers" those, and
    /// settling them on the next chunk would flash them away before they can be
    /// read — they keep waiting for the turn boundary.
    fn settle_retry_incidents_on_progress(&mut self) {
        for failure in self.session_failures.values_mut() {
            if !failure.resolved && failure.severity == "warning" && failure.category != "unknown" {
                failure.resolved = true;
            }
        }
    }

    fn append_text_delta(&mut self, text: &str, parent_tool_use_id: Option<&str>) {
        // An empty text delta has nothing to render, so the only thing it could
        // contribute is a block boundary — and the frontend reducer never
        // creates one (it drops an empty `CONTENT_DELTA` outright, before it
        // would even open a live message). Dropping it here too is what keeps
        // the two block lists identical; otherwise a snapshot-hydrated client
        // carries an empty `Text` block that the streaming client never had,
        // and prose either side of it looks like two separate runs.
        //
        // Empty THINKING deltas are deliberately NOT dropped: there the empty
        // block IS the signal (it renders the "Thinking…" indicator before any
        // reasoning text arrives, and newer Claude models redact the text
        // entirely while still emitting the block).
        if text.is_empty() {
            return;
        }
        let live = self.ensure_live_message();
        // Merge only into a trailing block of the same kind AND the same
        // subagent attribution — main text → subagent text → main text must
        // produce three blocks, never one. The frontend reducer applies the
        // identical predicate over the same seq-ordered stream, so a client
        // hydrated from a snapshot converges on the same block boundaries as
        // one that streamed live.
        match live.content.last_mut() {
            Some(LiveContentBlock::Text {
                text: existing,
                parent_tool_use_id: p,
            }) if p.as_deref() == parent_tool_use_id => existing.push_str(text),
            _ => live.content.push(LiveContentBlock::Text {
                text: text.to_string(),
                parent_tool_use_id: parent_tool_use_id.map(str::to_owned),
            }),
        }
    }

    fn append_thinking_delta(&mut self, text: &str, parent_tool_use_id: Option<&str>) {
        let live = self.ensure_live_message();
        match live.content.last_mut() {
            Some(LiveContentBlock::Thinking {
                text: existing,
                parent_tool_use_id: p,
            }) if p.as_deref() == parent_tool_use_id => existing.push_str(text),
            _ => live.content.push(LiveContentBlock::Thinking {
                text: text.to_string(),
                parent_tool_use_id: parent_tool_use_id.map(str::to_owned),
            }),
        }
    }

    /// Push a `ToolCallRef` block onto `live_message.content` for the given
    /// tool-call id, but only if no existing block in `content` already
    /// references that id. Called by both `ToolCall` and `ToolCallUpdate`
    /// arms so a tool's position survives any event-ordering edge case
    /// without ever duplicating.
    fn push_tool_call_ref_if_absent(&mut self, tool_call_id: &str) {
        let live = self.ensure_live_message();
        let already_present = live.content.iter().any(|b| {
            matches!(
                b,
                LiveContentBlock::ToolCallRef { tool_call_id: id } if id == tool_call_id
            )
        });
        if !already_present {
            live.content.push(LiveContentBlock::ToolCallRef {
                tool_call_id: tool_call_id.to_string(),
            });
        }
    }

    /// Insert-or-update a tool call entry. Used by both `ToolCall` (initial) and
    /// `ToolCallUpdate` events. `kind` is `Some` only on the initial event;
    /// title/status/content/raw_input/raw_output/locations/meta are merged
    /// when present. Partial-update preservation: a `None` value passed in
    /// from a `ToolCallUpdate` (which typically carries only the fields that
    /// changed) must NOT clobber a previously-set value on the entry.
    #[allow(clippy::too_many_arguments)]
    fn upsert_tool_call(
        &mut self,
        id: &str,
        kind: Option<&str>,
        title: Option<&str>,
        status: Option<&str>,
        content: Option<&str>,
        raw_input: Option<&str>,
        raw_output: Option<&str>,
        locations: Option<&serde_json::Value>,
        meta: Option<&serde_json::Value>,
        images: Option<&[ToolCallImageInfo]>,
    ) {
        let entry = self
            .active_tool_calls
            .entry(id.to_string())
            .or_insert_with(|| ToolCallState {
                id: id.to_string(),
                kind: ToolKind::Other,
                label: String::new(),
                status: ToolCallStatus::Pending,
                input: None,
                output: None,
                content: None,
                locations: None,
                meta: None,
                images: Vec::new(),
                raw_input_chunks: Vec::new(),
            });
        if let Some(k) = kind {
            entry.kind = parse_tool_kind(k);
        }
        if let Some(t) = title {
            entry.label = t.to_string();
        }
        if let Some(s) = status {
            entry.status = parse_tool_call_status(s);
        }
        if let Some(c) = content {
            entry.content = Some(c.to_string());
        }
        if let Some(chunk) = raw_input {
            entry.raw_input_chunks.push(chunk.to_string());
            // 后端目前发送的是已序列化的 JSON 文本（完整或正在累积）。
            // 对最新片段做尽力解析；解析失败则尝试拼接历史片段。
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(chunk) {
                entry.input = Some(value);
            } else if let Ok(value) =
                serde_json::from_str::<serde_json::Value>(&entry.raw_input_chunks.join(""))
            {
                entry.input = Some(value);
            }
        }
        if let Some(text) = raw_output {
            entry.output = Some(parse_tool_call_output_text(text));
        }
        if let Some(loc) = locations {
            entry.locations = Some(loc.clone());
        }
        if let Some(m) = meta {
            entry.meta = Some(m.clone());
        }
        if let Some(imgs) = images {
            // Replace-on-update: the agent re-sends the full image list on
            // every ToolCallUpdate that carries content (see
            // `extract_tool_call_images`). Absent images
            // (None at the AcpEvent layer) preserve the prior vec.
            entry.images = imgs.to_vec();
        }
    }
}

/// `content` without the failure account `echo` a reply chunk told (see
/// `SessionFailureRecord::echoed_in_reply`): its LAST occurrence in the last
/// main-thread text block is cut out — anything the agent appended after it
/// (Antigravity's citation notice) stays — and the block goes once nothing is
/// left. `false` when no such occurrence exists.
///
/// With `continued` (a retry: the agent is about to be asked to continue,
/// and its reply streams on into this block) what is left ends a paragraph,
/// so the continued reply neither runs into the text before it nor lands on
/// a line it would break (a closing code fence).
fn drop_echoed_failure_text(
    content: &mut Vec<LiveContentBlock>,
    echo: &str,
    continued: bool,
) -> bool {
    let echo = echo.trim();
    if echo.is_empty() {
        return false;
    }
    let Some(index) = content.iter().rposition(|block| {
        matches!(
            block,
            LiveContentBlock::Text {
                parent_tool_use_id: None,
                ..
            }
        )
    }) else {
        return false;
    };
    let LiveContentBlock::Text { text, .. } = &mut content[index] else {
        return false;
    };
    let Some(at) = text.rfind(echo) else {
        return false;
    };
    let before = text[..at].trim_end();
    let after = text[at + echo.len()..].trim_start();
    let rest = match (before.is_empty(), after.is_empty()) {
        (true, _) => after.to_string(),
        (false, true) => before.to_string(),
        (false, false) => format!("{before}\n\n{after}"),
    };
    if rest.is_empty() {
        content.remove(index);
    } else if continued {
        *text = format!("{}\n\n", rest.trim_end());
    } else {
        *text = rest;
    }
    true
}

/// The answer of the last assistant turn in `turns`: its last non-empty `Text`
/// block, trimmed. `None` when no assistant turn in the batch has one (a turn
/// still on its tool calls, or a batch of user turns only).
fn last_assistant_reply(turns: &[crate::models::message::MessageTurn]) -> Option<String> {
    use crate::models::message::{ContentBlock, TurnRole};
    turns
        .iter()
        .rev()
        .filter(|turn| matches!(turn.role, TurnRole::Assistant))
        .find_map(|turn| {
            turn.blocks.iter().rev().find_map(|block| match block {
                ContentBlock::Text { text } if !text.trim().is_empty() => {
                    Some(text.trim().to_string())
                }
                _ => None,
            })
        })
}

fn parse_tool_kind(s: &str) -> ToolKind {
    match s {
        "read" => ToolKind::Read,
        "edit" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "think" => ToolKind::Think,
        "fetch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

fn parse_tool_call_status(s: &str) -> ToolCallStatus {
    match s {
        "in_progress" => ToolCallStatus::InProgress,
        "completed" => ToolCallStatus::Completed,
        "failed" => ToolCallStatus::Failed,
        _ => ToolCallStatus::Pending,
    }
}

/// `raw_output` 是已序列化的 JSON 文本。尽力解析为结构化 JSON；解析失败时回退为
/// 文本。如果解析后的 JSON 顶层有 `"error"` 字段，提升为 `Error` 变体。
fn parse_tool_call_output_text(text: &str) -> ToolCallOutput {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(value) => {
            if let Some(err) = value.get("error").and_then(|v| v.as_str()) {
                ToolCallOutput::Error {
                    message: err.to_string(),
                }
            } else if let Some(s) = value.as_str() {
                ToolCallOutput::Text {
                    content: s.to_string(),
                }
            } else {
                ToolCallOutput::Json { value }
            }
        }
        Err(_) => ToolCallOutput::Text {
            content: text.to_string(),
        },
    }
}
