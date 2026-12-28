//! Fork, rewind and compaction.

use super::*;

/// The mode a fork should carry into its child: the event-tracked mode of the
/// live parent, but only when that parent actually advertises modes.
///
/// `SessionState` spans nested fork transitions, so `current_mode` alone can
/// belong to an ancestor. `parent_modes` is the capability gate that discards
/// it — see [`ForkExitInfo::inherited_mode_id`].
pub(super) fn live_mode_for_fork(
    state: &SessionState,
    parent_modes: Option<&SessionModeState>,
) -> Option<String> {
    parent_modes.and(state.current_mode.clone())
}

/// Result when the conversation loop exits due to a fork request.
pub(super) struct ForkExitInfo {
    pub(super) fork_response: agent_client_protocol::schema::v1::ForkSessionResponse,
    /// Raw top-level `models` from the fork response (Grok per-model effort data),
    /// captured before the typed deserialize drops it. `None` when absent.
    pub(super) fork_models_raw: Option<serde_json::Value>,
    /// The parent's live mode, or `None` when the parent advertised no modes.
    ///
    /// Captured here rather than read off `SessionState` in the fork handler
    /// because `emit_session_modes` is a no-op for a modes-less session
    /// (`connection.rs`, `if let Some(mode_state) = modes`), so
    /// `current_mode` survives a transition into one and would hand an
    /// ancestor's mode to a child that does advertise modes. The parent's
    /// `AgentSession` is the only capability answer that can't go stale.
    /// Its `current_mode_id` is NOT used — codeg tracks mode changes through
    /// events, and the attach-time snapshot never sees them.
    pub(super) inherited_mode_id: Option<String>,
    pub(super) original_session_id: String,
    pub(super) reply: tokio::sync::oneshot::Sender<Result<crate::acp::types::ForkProtocolResult, AcpError>>,
    pub(super) connection: ConnectionTo<Agent>,
    /// The fork's own MCP list (extensions plan §7.2: its `session.open.before`
    /// adjusted the extension entries): its `session/fork` carried it, so the
    /// resume after it and every later request of the forked session — a
    /// fork of the fork included — carry it too. `None`: the connection's
    /// list, unchanged.
    pub(super) mcp_servers: Option<Vec<McpServer>>,
    /// The fork's own extension instructions as `systemPrompt`, named on the
    /// resume after it as on the fork (deltas D69). `None` without any.
    pub(super) system_prompt: Option<agent_client_protocol::schema::v1::SystemPrompt>,
}

/// After `run_conversation_loop` returns, handle normal exit or fork transition.
///
/// When fork is requested, the original session has already been dropped by the
/// caller. The forked session (S2) is then RE-ESTABLISHED with `session/resume`
/// before it is attached — see the comment at the resume call for why the
/// `ForkSessionResponse` alone is not enough to prompt on.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_fork_or_exit(
    loop_result: Result<Option<ForkExitInfo>, agent_client_protocol::Error>,
    conn_id: &str,
    emitter: &EventEmitter,
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    perms: &PendingPermissions,
    shell: &ConnectionShell,
    terminal_runtime: Arc<TerminalRuntime>,
    cwd: &std::path::Path,
    cwd_string: &str,
    // `session_capabilities.resume` from initialize, plus the connection's MCP
    // server list: together they are everything `build_resume_session_request`
    // needs to make the forked session real on the agent.
    supports_resume: bool,
    // `session_capabilities.close` from initialize: whether the session the
    // fork leaves can be released on the agent (see `close_forked_parent`).
    supports_close: bool,
    mcp_servers: &[McpServer],
    // Threaded through from run_connection so the forked session's
    // run_conversation_loop call has the same delegation cascade
    // capability as the original.
    delegation_injection: Option<&DelegationInjection>,
    // Same rationale: the forked session keeps writing into (and reading from)
    // the SAME connection-scoped stderr buffer — the agent process is unchanged
    // across a fork, so its stderr history stays relevant.
    stderr_tail: &Arc<StderrTail>,
) -> Result<(), agent_client_protocol::Error> {
    let fork_info = match loop_result {
        Ok(Some(info)) => info,
        Ok(None) => return Ok(()),
        Err(e) => return Err(e),
    };

    let cx = fork_info.connection;
    let fork_resp = fork_info.fork_response;
    let fork_models_raw = fork_info.fork_models_raw;
    let new_sid = fork_resp.session_id.0.to_string();
    // Extension seam (§7.2): the fork's own MCP list, when its
    // `session.open.before` changed the connection's, is the forked session's
    // from here on — its resume below, and every loop and fork after it.
    let fork_mcp_servers = fork_info.mcp_servers;
    let fork_system_prompt = fork_info.system_prompt;
    let mcp_servers: &[McpServer] = fork_mcp_servers.as_deref().unwrap_or(mcp_servers);

    // Carry the parent session's selectors across the fork, read BEFORE any
    // emit below replaces them with the new session's.
    //
    // A fork continues the same conversation, so its mode and model must
    // continue too — but an agent may describe the forked session as freshly
    // configured, which would reset the composer. Restoring them here is the
    // same machinery a reconnect uses, and it is a no-op per option when the
    // value already matches, so an agent that does inherit pays nothing.
    //
    // Mode comes pre-gated from the fork request (`ForkExitInfo::
    // inherited_mode_id`); config values are read here because
    // `emit_session_config_options_values` always writes the list — an agent
    // with no config options leaves an empty one, not a stale one.
    let inherited_mode_id = fork_info.inherited_mode_id;
    let inherited_config_values = state
        .read()
        .await
        .config_options
        .as_deref()
        .map(current_config_option_values)
        .unwrap_or_default();

    tracing::info!(target: "codeg_lib::acp::connection", 
        "[ACP] Fork transition: attaching to forked session {} (original: {})",
        new_sid, fork_info.original_session_id
    );
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[ACP] Fork inheriting selectors: mode={:?} config={:?}",
        inherited_mode_id,
        inherited_config_values
    );

    // Reply protocol-level result to manager.fork_session, which will combine
    // it with the freshly-created sibling row id to produce the wire ForkResultInfo.
    let original_session_id = fork_info.original_session_id;
    let inherited_selection = {
        let state = state.read().await;
        crate::models::ConversationSelection {
            mode_id: inherited_mode_id.clone(),
            composer_mode_id: state.composer_mode_id.clone(),
            picked_mode: state.picked_mode.clone(),
            config_values: inherited_config_values.clone(),
        }
    };
    let _ = fork_info
        .reply
        .send(Ok(crate::acp::types::ForkProtocolResult {
            forked_session_id: new_sid.clone(),
            original_session_id: original_session_id.clone(),
            inherited_selection,
        }));

    // Make the forked session REAL on the agent before anything prompts on it.
    //
    // `session/fork` hands back a session id that an agent need not have loaded
    // yet, and its answer may carry no modes and no config options.
    // `session/resume` opens it, with the connection's MCP servers. Resume —
    // not load — because load would replay the whole forked history for us to
    // drain and discard; the transcript the user sees comes from the disk
    // parser (same reasoning as the reconnect ladder above).
    //
    // Degradation is deliberate and total: an agent that forks WITHOUT
    // advertising resume, or whose resume fails, falls back to attaching the
    // fork response exactly as before. Neither is worse off than it was before
    // this call existed.
    let resumed = if supports_resume {
        let resume_req = resume_request_with_system_prompt(
            build_resume_session_request(
                SessionId::new(new_sid.clone()),
                cwd,
                mcp_servers.to_vec(),
            ),
            fork_system_prompt.as_ref(),
        );
        match send_resume_session(&cx, resume_req).await {
            Ok(pair) => Some(pair),
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::connection", 
                    "[ACP] session/resume on the forked session failed ({e}); \
                     attaching to the fork response as-is"
                );
                None
            }
        }
    } else {
        None
    };

    // Release the session the fork left. codeg stopped routing it when the
    // caller dropped its `AgentSession`, and the sibling row
    // `persist_fork_outcome` keeps for its history re-opens it on a connection
    // of its own. Left open on the agent, it is not free:
    //
    //   * an agent may hold the session's lock for as long as it is loaded, and
    //     opening the sibling row then fails with `session_busy`;
    //   * an agent that runs each session in a process of its own keeps one
    //     more process per fork, still able to start a turn by itself where
    //     nothing shows it.
    //
    // This is the agent-side half of what the caller just did to the parent's
    // codeg-hosted terminals (`release_all_for_session`). It goes out after the
    // resume step, whether that resumed the child, failed, or was skipped for
    // an agent without resume, so making the child usable never overlaps the
    // parent's teardown. It is not awaited: a slow close (deepseek-acp waits
    // for the session's MCP servers to exit) must not hold up the child's
    // first prompt.
    if supports_close {
        close_forked_parent(&cx, &original_session_id, &new_sid);
    }

    // What the fork kept, as its own history has it, takes the transcript's
    // place before the forked session is told; once the fork is on the
    // conversation, when it writes that itself.
    let (mirror, conversation_id) = {
        let s = state.read().await;
        let mirror = s.mirror.clone().filter(|_| !s.fork_writes_session);
        (mirror, s.known_conversation_id())
    };
    if let Some(mirror) = mirror {
        mirror.reseed(conversation_id, new_sid.clone()).await;
    }

    // Prefer the resume response: it describes the session as the agent holds it
    // right now, and may be the ONLY source of modes/config options.
    let (initial_config_options, new_resp, models_raw) = match resumed {
        Some((resume_resp, resume_models_raw)) => (
            resume_resp.config_options.clone(),
            NewSessionResponse::new(SessionId::new(new_sid.clone()))
                .modes(resume_resp.modes)
                .config_options(resume_resp.config_options)
                .meta(resume_resp.meta),
            resume_models_raw,
        ),
        None => (
            fork_resp.config_options.clone(),
            NewSessionResponse::new(fork_resp.session_id)
                .modes(fork_resp.modes)
                .config_options(fork_resp.config_options)
                .meta(fork_resp.meta),
            fork_models_raw,
        ),
    };
    let reads_session_meta = crate::acp::dialect::dialect_for(agent_type)
        .selector_flag(crate::acp::dialect::SelectorFlag::ReadsSessionMeta);
    let session_meta = if reads_session_meta {
        new_resp.meta.clone()
    } else {
        None
    };
    let mut session = AgentSession::attach(&cx, new_resp)?;

    // A fork is a new session id, hence a new transcript file. Its history
    // starts empty and accumulates from the fork point — the pre-fork turns
    // stay in the parent's transcript, which is what forking means.
    record_transcript_header(agent_type, &new_sid, cwd_string);
    emit_with_state(
        state,
        emitter,
        AcpEvent::SessionStarted {
            session_id: new_sid.clone(),
        },
    )
    .await;
    emit_session_modes(state, emitter, session.modes()).await;
    apply_and_emit_session_config_options(
        &cx,
        &session,
        state,
        emitter,
        agent_type,
        session_meta.as_ref(),
        models_raw.as_ref(),
        inherited_mode_id.as_deref(),
        &inherited_config_values,
        initial_config_options.unwrap_or_default(),
    )
    .await?;
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[ACP] Fork selectors after restore: mode={:?} model={:?}",
        state.read().await.current_mode,
        state
            .read()
            .await
            .config_options
            .as_deref()
            .and_then(current_model_id_from_opts)
    );
    emit_selectors_ready(state, emitter).await;

    let loop_result = run_conversation_loop(
        &mut session,
        conn_id,
        emitter,
        state,
        agent_type,
        perms,
        shell,
        terminal_runtime.clone(),
        cwd_string,
        true, // fork already succeeded on this process
        mcp_servers,
        delegation_injection,
        stderr_tail,
    )
    .await;
    terminal_runtime.release_all_for_session(&new_sid).await;
    drop(session);

    // Recursively handle nested forks
    Box::pin(handle_fork_or_exit(
        loop_result,
        conn_id,
        emitter,
        state,
        agent_type,
        perms,
        shell,
        terminal_runtime,
        cwd,
        cwd_string,
        supports_resume,
        supports_close,
        mcp_servers,
        delegation_injection,
        stderr_tail,
    ))
    .await
}

/// Send `session/close` for `parent`, the session a fork just left, without
/// waiting for the answer (see the call in [`handle_fork_or_exit`]).
///
/// The request runs on a task the connection owns, so it ends with the
/// connection. Its outcome is only logged: codeg routes nothing to `parent` any
/// more, and a close that fails leaves the agent where it was before codeg sent
/// one.
///
/// Skipped when the fork answered with the parent's own id, since closing it
/// would close the session about to be attached.
pub(super) fn close_forked_parent(cx: &ConnectionTo<Agent>, parent: &str, child: &str) {
    if parent == child {
        return;
    }
    let request = CloseSessionRequest::new(SessionId::new(parent.to_string()));
    let request_cx = cx.clone();
    let closed = parent.to_string();
    let close = async move {
        match request_cx
            .send_request_to(Agent, request)
            .block_task()
            .await
        {
            Ok(_) => tracing::info!(target: "codeg_lib::acp::connection", "[ACP] Closed session {closed}, left by a fork"),
            Err(e) => tracing::warn!(target: "codeg_lib::acp::connection", 
                "[ACP] session/close for session {closed}, left by a fork, failed: {e}"
            ),
        }
        // Never an error: a spawned task that fails takes the connection down.
        Ok(())
    };
    if let Err(e) = cx.spawn(close) {
        // Only when the connection is already going down, which ends the
        // session on the agent anyway.
        tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] not closing session {parent}, left by a fork: {e}");
    }
}

/// The `Error` that accompanies a FAILED compaction card (Grok's
/// `auto_compact_failed`, see `dialect::grok::ext::map_grok_ext_notification`),
/// or `None`.
///
/// The card is where the failure is shown in the app. This coded, non-terminal
/// `Error` is for everything that reads errors off the event stream rather
/// than cards — the chat-channel bridges (a remote user sees no transcript),
/// `SessionState::last_error`, the pet's error state — exactly as before the
/// card existed. The frontend knows the code and draws nothing for it (the
/// card already says it), so the app still shows the failure once.
pub(crate) fn compaction_failure_error(event: &AcpEvent, agent_type: AgentType) -> Option<AcpEvent> {
    let AcpEvent::ToolCall { status, meta, .. } = event else {
        return None;
    };
    if status != "failed" {
        return None;
    }
    let compaction = meta.as_ref()?.get("contextCompaction")?;
    let reason = compaction.get("error").and_then(|v| v.as_str());
    Some(AcpEvent::Error {
        message: match reason {
            Some(reason) => format!("Context compaction failed: {reason}"),
            None => "Context compaction failed".to_string(),
        },
        agent_type: agent_type.to_string(),
        code: Some(COMPACTION_FAILED_ERROR_CODE.to_string()),
        details: None,
        // Recoverable: the turn goes on uncompacted.
        terminal: false,
    })
}

/// What the `session/load` drain does with one replayed frame, as far as
/// compaction goes.
#[derive(Debug)]
pub(super) enum ReplayedCompaction {
    /// Not a `compaction_update`: the drain handles it as before.
    NotCompaction,
    /// A compaction the history codeg shows already holds, so it is dropped.
    Drop,
    /// A compaction to forward, as the card [`session_compaction_event`] makes.
    Forward(Box<AcpEvent>),
}

/// Sorts a replayed frame for the `session/load` drain.
///
/// A load replays each persisted compaction as one completed update (codex
/// 1.13.0, and claude-agent-acp, which from 0.106.0 (#1430) replays every
/// compaction of the session, not only the last). That is history, and the
/// history codeg shows comes from elsewhere: the agent's own store, which
/// every native parser reads compactions from, or codeg's recorded transcript.
/// Forwarded, each replayed compaction would land in the live message between
/// turns, where a snapshot taken before the next prompt hands it to a client
/// as a stray card after the history that already holds it.
///
/// Only `hydrating` forwards it: a custom agent whose transcript is being
/// rebuilt from this replay has no other copy of it.
///
/// The frame is read as the live loops read it: the dialect's compaction card
/// first, then the shared one (which reads CodeBuddy's divider for every
/// agent); the rest of a compaction (a dialect's internal frames, and
/// CodeBuddy's for every agent) is never history.
pub(super) fn replayed_compaction(
    dialect: &dyn crate::acp::dialect::AcpDialect,
    dispatch: &Dispatch,
    hydrating: bool,
) -> ReplayedCompaction {
    let frame = raw_frame(dispatch);
    let compaction = frame
        .as_ref()
        .and_then(|frame| dialect.compaction_frame(frame))
        .or_else(|| session_compaction_event(dispatch));
    // The rest of a compaction is never history.
    let internal = || {
        frame.as_ref().is_some_and(|frame| {
            dialect.frame_flag(crate::acp::dialect::FrameFlag::Internal, frame)
                || crate::acp::dialect::codebuddy::frame_is_compact_internal(frame)
        })
    };
    match compaction {
        None if internal() => ReplayedCompaction::Drop,
        None => ReplayedCompaction::NotCompaction,
        Some(event) if hydrating => ReplayedCompaction::Forward(Box::new(event)),
        Some(_) => ReplayedCompaction::Drop,
    }
}

/// Translate an ACP compaction frame into the `_meta.contextCompaction`
/// synthetic tool call codeg already renders compaction from.
///
/// Same pre-dispatch seam and the same reason as [`session_notice`]. The
/// TRANSLATION, rather than a new event, is the point: `<ContextCompactionCard>`
/// reads `_meta.contextCompaction` and the timeline hoists it to the
/// `"compaction"` render kind, and four history parsers
/// (`parsers::{claude,pi,opencode,deepseek}`) synthesize that exact shape from
/// their logs. Advertising `session.compaction` makes both adapters STOP
/// sending the legacy call, so anything other than translating it back would
/// mean rebuilding the card on a second channel and keeping two renderings of
/// one thing in step. This is the same trick the grok bridge plays for
/// `auto_compact_completed` (see `grok_ext_session_update_event`).
///
/// Field mapping:
/// * `compactionId` → the tool-call id. Stable across the frame pair, which is
///   what lets `in_progress` and its terminal frame share one card.
/// * `status` → `in_progress` | `completed` | `failed` | `cancelled`. An
///   unknown status is passed through verbatim rather than guessed at; the card
///   treats anything non-terminal as running.
/// * `_meta` → forwarded WHOLE. claude fills the reserved
///   `{version, trigger, preTokens, postTokens, durationMs, error}` block that
///   the card's full label needs; codex sends none, so a bare `{version: 1}`
///   stands in — which is exactly what its legacy call carried too, so codex
///   loses nothing by the move and gains the failed/cancelled states and the
///   history-position replay it had no way to express before.
/// * `summary` / `compaction_summary_chunk` → `raw_output`, the channel that
///   already streams (chunks append) and already survives snapshot and
///   promotion. It is the retained summary — the one thing the legacy
///   presentation could never carry — and the card expands to show it. Every
///   `compaction_update` also stamps [`COMPACTION_SUMMARY_META_KEY`], because
///   `raw_output` on its own proves nothing: claude's LEGACY call parks its
///   metadata object there (`rawOutput: metadata` in `finish`), so without an
///   explicit claim an older adapter's counts would render as a "summary".
///
/// Every frame is a `ToolCallUpdate`, including the opening one, because the
/// frontend reducer UPSERTS: an update naming an id it has not seen creates the
/// block (the `existingIndex === -1` arm in `acp-connections-context`, which is
/// why that action carries a `fallback_title` at all). That keeps this reader
/// stateless, and it is also what makes the terminal-only orders work — codex
/// replays a persisted compaction as a lone `completed`, and claude's `settle`
/// notes the opening status can be missed on replay or a terminal-only runtime.
pub(super) fn session_compaction_event(dispatch: &Dispatch) -> Option<AcpEvent> {
    let Dispatch::Notification(msg) = dispatch else {
        return None;
    };
    if msg.method() != "session/update" {
        return None;
    }
    let update = msg.params.get("update")?;
    // CodeBuddy's compaction marker is its own `_meta` namespace, so it is read
    // for every agent (an extension agent running CodeBuddy sends it too).
    if crate::acp::dialect::codebuddy::update_is_compact_internal(update) {
        return crate::acp::dialect::codebuddy::compaction_divider(update);
    }
    let kind = update.get("sessionUpdate").and_then(|v| v.as_str())?;
    let compaction_id = air_task_str(update.get("compactionId"))?;
    match kind {
        "compaction_update" => {
            let status = air_task_str(update.get("status"))?;
            let mut meta = update
                .get("_meta")
                .and_then(|m| m.as_object().cloned())
                .unwrap_or_default();
            // The card keys off `contextCompaction` specifically; the adapters
            // nest their reserved fields under it on the legacy call, and
            // claude repeats that exact block here. Anything else the frame
            // carried rides along untouched. claude-agent-acp 0.82.0 moved the
            // block to `_meta.jetbrains.air.contextCompaction` (and sends the
            // top-level key to no client); without taking it from there, the
            // default below would stand in for it and the card would lose
            // every token count and the duration.
            if let Some(air) = crate::acp::air_contract::air_meta_value(Some(&meta), "contextCompaction")
                .filter(|block| block.is_object())
                .cloned()
            {
                meta.entry("contextCompaction").or_insert(air);
            }
            let payload = meta
                .entry("contextCompaction")
                .or_insert_with(|| serde_json::json!({"version": 1}));
            if status == "cancelled" {
                // The tool-call protocol has no cancelled status. Preserve
                // the compaction's outcome on the card through history too.
                if let Some(payload) = payload.as_object_mut() {
                    payload.insert("cancelled".into(), serde_json::Value::Bool(true));
                }
            }
            meta.insert(
                COMPACTION_SUMMARY_META_KEY.to_string(),
                serde_json::Value::Bool(true),
            );
            // `error` is a sibling of `status` on the wire but a member of the
            // card's payload, so fold it in where the card looks for it. A
            // service error envelope is read down to its message first: codex
            // forwards the raw JSON here even where it gives the failure
            // banner the sentence (see `service_error`).
            if let Some(error) = air_task_str(update.get("error")) {
                let error = crate::acp::service_error::readable_service_error_message(&error)
                    .unwrap_or(error);
                if let Some(payload) = meta
                    .get_mut("contextCompaction")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    payload
                        .entry("error")
                        .or_insert_with(|| serde_json::Value::String(error));
                }
            }
            Some(AcpEvent::ToolCallUpdate {
                tool_call_id: compaction_id,
                title: Some(CONTEXT_COMPACTION_TITLE.to_string()),
                status: Some(status),
                content: None,
                raw_input: None,
                raw_output: compaction_summary_text(update.get("summary")),
                raw_output_append: None,
                locations: None,
                meta: Some(serde_json::Value::Object(meta)),
                images: None,
            })
        }
        // Streamed continuation of the same compaction's retained summary.
        // Appended, not replaced — each chunk is a fragment, exactly like the
        // terminal-output bridge's deltas.
        "compaction_summary_chunk" => Some(AcpEvent::ToolCallUpdate {
            tool_call_id: compaction_id,
            title: None,
            status: None,
            content: None,
            raw_input: None,
            raw_output: Some(compaction_summary_text(update.get("content"))?),
            raw_output_append: Some(true),
            locations: None,
            meta: None,
            images: None,
        }),
        _ => None,
    }
}

pub(super) async fn emit_session_compaction(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    session_id: &str,
    event: AcpEvent,
) {
    let records_card = crate::acp::dialect::dialect_for(agent_type)
        .turn_flag(crate::acp::dialect::TurnFlag::RecordsCompactionCard);
    if let (
        true,
        AcpEvent::ToolCallUpdate {
            tool_call_id,
            title,
            status: Some(status),
            raw_output,
            meta,
            ..
        },
    ) = (records_card, &event)
    {
        use agent_client_protocol::schema::v1::{
            ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
        };

        let status = match status.as_str() {
            "completed" | "cancelled" => Some(ToolCallStatus::Completed),
            "failed" => Some(ToolCallStatus::Failed),
            _ => None,
        };
        if let Some(status) = status {
            // ZCode's history is Codeg's transcript, and the bridge does not
            // replay this lifecycle. Store only the terminal card so a lost
            // connection cannot leave a permanent "compacting" card behind.
            let mut fields = ToolCallUpdateFields::new().status(status);
            fields.title = title.clone();
            fields.raw_output = raw_output.clone().map(serde_json::Value::String);
            let mut update = ToolCallUpdate::new(tool_call_id.clone(), fields);
            update.meta = meta.as_ref().and_then(|meta| meta.as_object()).cloned();
            if let Some(ack) = queue_transcript_update(
                agent_type,
                session_id,
                &SessionUpdate::ToolCallUpdate(update),
            ) {
                // A cancellation may arrive after TurnComplete, on the idle
                // loop. Make it readable before publishing the card there too.
                let _ = tokio::time::timeout(std::time::Duration::from_millis(2000), ack).await;
            }
        }
    }
    emit_with_state(state, emitter, event).await;
}

/// Title the synthetic compaction call carries, matching the one the grok
/// bridge and both adapters' legacy calls use.
pub(crate) const CONTEXT_COMPACTION_TITLE: &str = "Context compaction";

/// Flatten an ACP summary payload — a `ContentBlock` or an array of them — to
/// its text. Non-text blocks (an image in a summary would be novel) are
/// skipped rather than stringified into JSON noise.
pub(crate) fn compaction_summary_text(value: Option<&serde_json::Value>) -> Option<String> {
    let value = value?;
    let mut out = String::new();
    let mut push = |block: &serde_json::Value| {
        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
            out.push_str(text);
        }
    };
    match value {
        serde_json::Value::Array(blocks) => blocks.iter().for_each(&mut push),
        block => push(block),
    }
    (!out.is_empty()).then_some(out)
}
