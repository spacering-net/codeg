//! Extension notifications and methods, and the `_meta` readers behind them.

use super::*;

/// Send the connection's goal-control extension request to pause or clear the
/// session's active goal — the advertised `_session/goal` (claude 0.66+ / codex
/// 1.2+) or codex's bespoke `_codex/session/goal_control` (#293, v1.1.4) it
/// still accepts as an alias. Start / resume / re-objective are NOT this method
/// — they go through the `/goal` prompt.
///
/// The agent replies with an empty object and then pushes the resulting goal
/// snapshot as a normal `session_info_update` (`_meta.goal`, the legacy
/// `_meta.codex.goal`, or `null` for a clear), which the existing goal-card
/// path renders — so the response value carries nothing to parse and is
/// intentionally discarded.
///
/// This request does NOT stop a running turn on either adapter; that is the
/// manager's call (see `ConnectionManager::goal_control`), because whether an
/// interrupt is safe depends on how the adapter delivers the control.
///
/// Sent via `UntypedMessage` because both method names are extensions with no
/// typed request in the schema — the same escape hatch `_session/steering` and
/// `_session/async_task/stop` use.
pub(super) async fn send_goal_control(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    action: GoalControlAction,
    method: &str,
) -> Result<(), agent_client_protocol::Error> {
    // `method` is the connection's stored `goal_control_method`: the
    // advertised provider-neutral `_session/goal` (claude 0.66+/codex 1.2+)
    // or the legacy `_codex/session/goal_control` default. Both take the
    // same `{sessionId, action}` request shape.
    let params = serde_json::json!({
        "sessionId": session_id,
        "action": action,
    });
    send_raw_request(cx, method, params).await?;
    Ok(())
}

/// Whether the `initialize` response advertises the provider-neutral goal
/// extension: top-level `_meta.goal = {version: <integer >= 1>, controlMethod,
/// actions}` — or, from claude-agent-acp 0.82.0 / codex-acp 2.0.0, the same
/// object at `_meta.jetbrains.air.goal` (the AIR-only home those releases moved
/// it to; the top-level key then goes to no client). Advertised ⇒ goal state
/// arrives as `session_info_update._meta.goal` (or
/// `_meta.jetbrains.air.goal`) snapshots and the legacy
/// `_meta.codex.goal` key is ignored for the WHOLE connection — codex-acp
/// switched to the neutral key silently in 1.2.0 (legacy key gone), and
/// claude-agent-acp speaks only the neutral form (0.66.0+). Pinning the
/// channel here, at initialize, makes the selection independent of update
/// arrival order, so a transitional adapter double-publishing one goal
/// transition through both namespaces can never produce two goal cards.
/// Non-integer or sub-1 versions fail closed onto the legacy channel.
pub(super) fn init_advertises_goal(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> bool {
    crate::acp::air_contract::legacy_or_air(meta, "goal")
        .and_then(|g| g.get("version"))
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|version| version >= 1)
}

/// The goal-control surface an `initialize` response advertises:
/// `(_meta.goal.controlMethod, _meta.goal.actions)` — claude 0.66+ offers
/// `("_session/goal", ["set","clear"])`, codex 1.2+ the same method with all
/// four actions. `None` when the neutral goal extension isn't advertised
/// (see [`init_advertises_goal`]) or carries no usable method string — the
/// session then keeps the legacy codex method + actions
/// (`codex_goal::LEGACY_GOAL_CONTROL_METHOD` / `LEGACY_GOAL_ACTIONS`). An
/// advertised-but-empty actions array is honored as "no controls": the goal
/// card gates its buttons on this list, so only affordances the adapter
/// actually implements are offered.
pub(super) fn goal_advertised_control(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<(String, Vec<String>)> {
    if !init_advertises_goal(meta) {
        return None;
    }
    let goal = crate::acp::air_contract::legacy_or_air(meta, "goal")?;
    let method = goal
        .get("controlMethod")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())?
        .to_string();
    let actions = goal
        .get("actions")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some((method, actions))
}

/// Resolve [`goal_advertised_control`]'s answer into what the session state
/// stores: an OPTIONAL method override (absent ⇒ keep the legacy codex method
/// the state was built with) and the CONCRETE action vocabulary.
///
/// The legacy pair belongs here, at initialize, and not in `SessionState::new`.
/// A client can read the snapshot during the handshake — `spawn_agent` returns
/// with `initialize` still in flight — and it latches whatever it finds, so a
/// construction-time legacy default hands a claude session a Pause its adapter
/// answers with `Invalid params: goal action must be "set" or "clear"`. Keeping
/// the field `None` until this runs is what makes "unknown" tellable from
/// "legacy" on the wire.
pub(super) fn resolve_goal_control(
    advertised: Option<(String, Vec<String>)>,
) -> (Option<String>, Vec<String>) {
    match advertised {
        Some((method, actions)) => (Some(method), actions),
        None => (
            None,
            crate::acp::codex_goal::LEGACY_GOAL_ACTIONS
                .iter()
                .map(|a| (*a).to_string())
                .collect(),
        ),
    }
}

/// Pick the goal payload out of a `session_info_update`'s `_meta` according to
/// the channel pinned at initialize (see [`init_advertises_goal`]): the
/// neutral `_meta.goal` (or its AIR home `_meta.jetbrains.air.goal`) for
/// advertising connections, the legacy `_meta.codex.goal` otherwise — never
/// both. Pure so the either/or contract
/// is unit-tested without the connection machinery.
pub(super) fn session_info_goal_value(
    neutral_goal_channel: bool,
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<&serde_json::Value> {
    if neutral_goal_channel {
        crate::acp::air_contract::legacy_or_air(meta, "goal")
    } else {
        meta?.get("codex").and_then(|codex| codex.get("goal"))
    }
}

/// Emits a live session notice: a toast, or what the agent's dialect reads it
/// as.
pub(super) async fn emit_session_notice(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    notice: SessionNotice,
) {
    let event = crate::acp::dialect::dialect_for(agent_type)
        .session_notice(&notice)
        .unwrap_or(AcpEvent::SessionNotice { notice });
    emit_with_state(state, emitter, event).await;
}

/// Whether a dispatch is an ext notification the agent's dialect counts as
/// visible turn output although no typed update carries it (Grok's compaction
/// card, compaction error or dropped-image error, see `dialect::grok`). The
/// active-turn loop consults this BEFORE the typed pipeline to mark the turn as
/// non-empty, so such a turn's `end_turn` is not reclassified as `"empty"`.
pub(super) fn grok_ext_notification_is_turn_output(dispatch: &Dispatch, agent_type: AgentType) -> bool {
    raw_frame(dispatch).is_some_and(|frame| {
        crate::acp::dialect::dialect_for(agent_type)
            .frame_flag(crate::acp::dialect::FrameFlag::TurnOutput, &frame)
    })
}

/// Whether the historical `session/load` replay drops an ext notification the
/// agent's dialect says reports the live session only (every Grok variant its
/// mapper renders, see `dialect::grok`), so none of them reach the live
/// `SessionState` or the clients.
pub(super) fn grok_ext_notification_skipped_on_replay(dispatch: &Dispatch, agent_type: AgentType) -> bool {
    raw_frame(dispatch).is_some_and(|frame| {
        crate::acp::dialect::dialect_for(agent_type)
            .frame_flag(crate::acp::dialect::FrameFlag::SkippedOnReplay, &frame)
    })
}

/// Claims an agent message whose `sessionId` is present but `null`, before the
/// ACP runtime's session routing can park it: a notification is dropped, a
/// request is answered with `invalid_params`.
///
/// The runtime decides a message is session-bound by FIELD PRESENCE alone
/// (`Dispatch::has_session_id` → `params.get("sessionId").is_some()`), and parks
/// every session-bound message nobody claims in a retry queue that is replayed
/// into each newly added dynamic handler. A `"sessionId": null` therefore looks
/// session-bound and gets parked. Under `sacp` 11 the replay went into the
/// runtime's own session handler, whose `get_session_id` fails on the null with
/// `invalid type: null, expected a string` — and a handler `Err` brought the
/// whole connection down, so the user saw `ACP protocol error: Invalid params:
/// "invalid type: null, expected a string"` instead of a session (issue #794).
/// The runtime since 2.x logs a handler error instead of dying on it, and
/// codeg's own `AgentSession` router simply matches no session on a null id —
/// but nothing would ever claim the frame either, so without this guard it would
/// sit in the retry queue for the connection's lifetime and be replayed into
/// every handler registered after it.
///
/// grok 1.0.40 is what made this reachable: it narrates `session/new` progress
/// on `_x.ai/session/setup`, and its first five phases (`auth`,
/// `resolve_workspace`, `folder_trust`, `plugin_registry`, `mcp_merge`) run
/// BEFORE the session id exists, so they carry `null`. 1.0.34 (the previous
/// pin) sent no such notification at all. The guard is deliberately NOT gated
/// on grok: no ACP notification legitimately carries a null session id, and
/// any agent that sent one would hit the same path.
///
/// This has to sit in the BUILDER chain, not among the session handlers: the
/// static chain is the only thing that runs before a message can be parked for
/// retry, and a parked message is replayed straight into the newly added
/// dynamic handler without passing through this chain again.
///
/// A null session id means "not about a session yet", and nothing codeg renders
/// rides on such a notification, so it is dropped. A REQUEST shaped this way is
/// the same protocol violation, and it would be parked just the same — the
/// runtime's `method_not_found` fallback only answers requests with no
/// `sessionId` field at all — leaving the agent blocked on a reply that never
/// comes. It is answered `invalid_params` instead, which is also the truth.
/// Being first in the chain, the guard answers it before codeg's own request
/// handlers see it: the typed ones would reject the null anyway, and no agent
/// codeg drives sends a null to the raw-params bridges (grok's ask and plan
/// exit, the elicitation bridge codex and DeepSeek use, cursor's extension
/// methods — which carry no `sessionId` at all).
pub(super) struct ClaimNullSessionIds;

impl<Counterpart: Role> HandleDispatchFrom<Counterpart> for ClaimNullSessionIds {
    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        _connection: ConnectionTo<Counterpart>,
    ) -> Result<Handled<Dispatch>, agent_client_protocol::Error> {
        match message {
            Dispatch::Notification(notification) if has_null_session_id(&notification) => {
                tracing::debug!(target: "codeg_lib::acp::connection", 
                    method = %notification.method(),
                    "[ACP] dropping notification with a null sessionId"
                );
                Ok(Handled::Yes)
            }
            Dispatch::Request(request, responder) if has_null_session_id(&request) => {
                tracing::warn!(target: "codeg_lib::acp::connection", 
                    method = %request.method(),
                    "[ACP] rejecting request with a null sessionId"
                );
                if let Err(e) = responder.respond_with_error(
                    agent_client_protocol::Error::invalid_params()
                        .data("sessionId must be a session id, not null"),
                ) {
                    tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] could not answer a null-sessionId request: {e}");
                }
                Ok(Handled::Yes)
            }
            message => Ok(Handled::No {
                message,
                retry: false,
            }),
        }
    }

    fn describe_chain(&self) -> impl std::fmt::Debug {
        "ClaimNullSessionIds"
    }
}

/// True when `params.sessionId` exists and is JSON `null` — the one shape
/// [`ClaimNullSessionIds`] exists for. A MISSING `sessionId` is a
/// perfectly ordinary connection-level notification (`_auth/status_update`,
/// grok's `_x.ai/settings/update`) and must keep flowing.
pub(super) fn has_null_session_id(message: &UntypedMessage) -> bool {
    message
        .params()
        .get("sessionId")
        .is_some_and(serde_json::Value::is_null)
}

/// The dialect's side of the builder chain: connection-level frames no session
/// router claims (an agent's broadcasts, and notifications that can race the
/// `session/new` reply), handed to [`crate::acp::dialect::AcpDialect::connection_frame`], and the
/// agent requests a dialect answers by itself
/// ([`crate::acp::dialect::AcpDialect::answer_agent_request`]).
///
/// Second in the chain, right after [`ClaimNullSessionIds`], so a frame the
/// dialect takes never reaches the handlers after it. A frame the dialect does
/// not take goes on unchanged; one it rewrites (OpenCode's
/// `opencode/session/child_update` into the `session/update` it carries) goes
/// on rewritten, to the session router that claims it.
pub(super) struct DialectConnectionFrames {
    pub(super) dialect: &'static dyn crate::acp::dialect::AcpDialect,
    pub(super) state: Arc<RwLock<SessionState>>,
    pub(super) emitter: EventEmitter,
}

impl<Counterpart: Role> HandleDispatchFrom<Counterpart> for DialectConnectionFrames {
    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        _connection: ConnectionTo<Counterpart>,
    ) -> Result<Handled<Dispatch>, agent_client_protocol::Error> {
        match message {
            Dispatch::Notification(notification) => {
                let events = SessionEmitter {
                    state: &self.state,
                    emitter: &self.emitter,
                };
                let outcome = match self.dialect.connection_frame(
                    crate::acp::dialect::RawFrame {
                        method: notification.method(),
                        params: notification.params(),
                    },
                    &events,
                ) {
                    Some(read) => Some(read.await),
                    None => None,
                };
                match outcome {
                    None => Ok(Handled::No {
                        message: Dispatch::Notification(notification),
                        retry: false,
                    }),
                    Some(crate::acp::dialect::ConnectionFrame::Taken(events)) => {
                        for event in events {
                            emit_with_state(&self.state, &self.emitter, event).await;
                        }
                        Ok(Handled::Yes)
                    }
                    Some(crate::acp::dialect::ConnectionFrame::Rewritten { method, params }) => {
                        Ok(Handled::No {
                            message: Dispatch::Notification(build_raw_request(&method, params)),
                            retry: false,
                        })
                    }
                }
            }
            Dispatch::Request(request, responder) => {
                let answer = self
                    .dialect
                    .answer_agent_request(request.method(), request.params());
                match answer {
                    Some(answer) => {
                        let _ = responder.respond(answer);
                        Ok(Handled::Yes)
                    }
                    None => Ok(Handled::No {
                        message: Dispatch::Request(request, responder),
                        retry: false,
                    }),
                }
            }
            message => Ok(Handled::No {
                message,
                retry: false,
            }),
        }
    }

    fn describe_chain(&self) -> impl std::fmt::Debug {
        "DialectConnectionFrames"
    }
}

/// Answers the Cursor extension requests that need no user
/// (`cursor/update_todos`, `cursor/task`, `cursor/generate_image`) with
/// [`crate::acp::dialect::cursor::answer_extension_request`].
///
/// Registered for every connection, whatever its dialect: the requests are
/// keyed on their wire method, and an extension agent running
/// `cursor-agent acp` (which reads as the generic dialect) sends them too.
/// Unanswered, each would get `-32601` and stall the Cursor turn waiting on it.
pub(super) struct CursorExtensionRequests;

impl<Counterpart: Role> HandleDispatchFrom<Counterpart> for CursorExtensionRequests {
    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        _connection: ConnectionTo<Counterpart>,
    ) -> Result<Handled<Dispatch>, agent_client_protocol::Error> {
        match message {
            Dispatch::Request(request, responder) => {
                let answer = crate::acp::dialect::cursor::answer_extension_request(
                    request.method(),
                    request.params(),
                );
                match answer {
                    Some(answer) => {
                        let _ = responder.respond(answer);
                        Ok(Handled::Yes)
                    }
                    None => Ok(Handled::No {
                        message: Dispatch::Request(request, responder),
                        retry: false,
                    }),
                }
            }
            message => Ok(Handled::No {
                message,
                retry: false,
            }),
        }
    }

    fn describe_chain(&self) -> impl std::fmt::Debug {
        "CursorExtensionRequests"
    }
}

/// `_auth/status_update` — the agent reporting which identity IT is logged in
/// with. Introduced by codex-acp 1.9.0; claude-agent-acp 0.75.0 adopted the
/// same method with its own vocabulary.
///
/// Connection-level: unlike every other agent push codeg reads, the params carry
/// NO `sessionId`, which is exactly why it needs a handler of its own (see
/// [`handle_auth_status_update`]). Only `authStatus` is modelled; the payload is
/// kept as a raw value so a new `kind` or an added field can never turn a
/// well-formed push into a deserialization failure.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, agent_client_protocol::JsonRpcNotification)]
#[notification(method = "_auth/status_update")]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthStatusUpdateNotification {
    pub(super) auth_status: serde_json::Value,
}

/// Claim `_auth/status_update` and drop it, loudly enough to be greppable.
///
/// Two agents push it, both unconditionally. codex-acp 1.9.0: once right after
/// the `initialize` response, then on every authenticate / logout / session
/// create, and whenever the app-server reports `account/updated`.
/// claude-agent-acp 0.75.0: the same points PLUS one codex does not have — the
/// start of every user prompt, which fires an async `claude auth status --json`
/// probe (5s timeout), so a push can land MID-TURN and a consumer must not
/// assume the channel is quiet while a turn is open. Neither is gated on
/// anything codeg advertises; the agent merely ANNOUNCES the channel with
/// `agentCapabilities._meta.authStatus = {}`, and codeg registers this handler
/// for every agent rather than per type, so a third adopter is already claimed.
///
/// Both push only when the payload DIFFERS from the last one sent, so the
/// absence of a push means "unchanged", never "not signed in". Claude draws one
/// more distinction worth keeping: it stays SILENT when it cannot determine the
/// identity at all (probe failed, timed out, unparseable), and reserves
/// `kind: "none"` for a known signed-OUT state.
///
/// A handler is registered rather than letting the frame fall through. Under
/// `sacp` 11 falling through was not free: with no claimant (the per-session
/// router only matches frames carrying its own `sessionId`, and this one carries
/// none) it logged `Rejecting message with error, no handler` at INFO and wrote
/// a bare JSON-RPC error object back to an agent that never asked a question.
/// The runtime since 2.x just drops an unclaimed notification at debug level,
/// so the claim is now what keeps the payload's shape recorded against a real
/// reader.
///
/// Nothing consumes the payload yet, and that is a deliberate stop: the status
/// describes the AGENT-owned login only (on codex, routing codeg itself
/// configured through `providers/set` is explicitly excluded upstream), and on
/// both agents every failure it could warn about already arrives as an AIR
/// `sessionFailure` carrying an actionable `login` — claude 0.74.0 additionally
/// rejects the prompt with `authRequired`. The shape is recorded here so a
/// future consumer does not have to re-derive it:
///
///   {"authStatus": {"kind": "account" | "api_key" | "external" | "gateway"
///                           | "none",
///                   "label": "ChatGPT Pro" | "OpenAI API key"
///                            | "Custom model gateway" | "Not logged in" | …,
///                   "detail"?: "<gateway provider id>",
///                   "account"?: {"email"?, "plan"?, "organization"?},
///                   "vendor"?: {…}}}
///
/// Observed against a live 1.10.0 whose `~/.codex/config.toml` selects a custom
/// provider: `{"kind":"gateway","label":"Custom model gateway","detail":"codeg"}`.
/// Against a live claude-agent-acp 0.75.1 with no credential:
/// `{"kind":"none","label":"Not logged in"}`.
/// The payload is NOT logged whole: `account.email` and `account.organization`
/// are the signed-in person's identity, and codeg's log file is user-visible
/// (and shipped in diagnostics). `kind` and `label` are the two fields that
/// answer "which identity is this connection using", and neither identifies a
/// person — `label` is one of a fixed per-agent vocabulary ("ChatGPT Pro",
/// "OpenAI API key", "Custom model gateway", "Not logged in" on codex; "Claude
/// Max", "Anthropic API key", "AWS Bedrock", "Not logged in" on claude) plus,
/// for a gateway, the provider id the user configured locally.
pub(super) fn handle_auth_status_update(agent_type: AgentType, notif: AuthStatusUpdateNotification) {
    let field = |key: &str| {
        notif
            .auth_status
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    tracing::debug!(target: "codeg_lib::acp::connection", 
        agent = %agent_type,
        kind = %field("kind"),
        label = %field("label"),
        "[ACP] agent reported its auth status (no consumer)"
    );
}

/// Last stop for a dispatch the typed `session/update` pipeline didn't claim.
///
/// A notification no mapper claims is dropped, but not invisibly; a request is
/// answered `method_not_found` rather than left hanging (see its arm). All
/// lines are `debug!`: an agent is free to speak methods codeg doesn't
/// implement, and a per-message `warn!` on a chatty agent is how log storms
/// start.
pub(super) async fn maybe_emit_ext_notification(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    dispatch: Dispatch,
    cb_state: &mut CodeBuddyLiveState,
) {
    let notification = match dispatch {
        Dispatch::Notification(notification) => notification,
        // An agent calling a client method codeg doesn't implement. It only
        // lands here because it names the session — the session router claims
        // every such message before the runtime's own fallback, which answers
        // `method_not_found` to an unhandled request that names none. Answer
        // this one the same way: dropping the responder would leave the agent
        // blocked on a reply that never comes.
        Dispatch::Request(request, responder) => {
            let method = request.method().to_string();
            tracing::debug!(target: "codeg_lib::acp::connection", %method, "[ACP] answering unhandled agent request with method_not_found");
            if let Err(e) = responder
                .respond_with_error(agent_client_protocol::Error::method_not_found().data(method))
            {
                tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] could not answer an unhandled agent request: {e}");
            }
            return;
        }
        // A response is normally consumed by the caller waiting on it, so one
        // surfacing here is unexpected rather than routine. (It still carries a
        // `ResponseRouter`, so "unroutable" would overstate it — the point is
        // only that nothing on this path wants it.)
        Dispatch::Response(..) => {
            tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] dropping unexpected response dispatch");
            return;
        }
    };

    // The CURRENT connection status decides whether a dialect's out-of-turn
    // frame (a grok `subagent_progress` tick) may touch the live tool call —
    // the same Prompting predicate the out-of-turn chunk defenses use (#870).
    // Read here (not at the call sites) so a stray notification the
    // active-turn loop drains AFTER the status already flipped back is still
    // classified as out-of-turn.
    let turn_active = state.read().await.status == ConnectionStatus::Prompting;
    // The dialect's reading of the frame.
    let dialect_events = crate::acp::dialect::dialect_for(agent_type).ext_notification(
        &crate::acp::dialect::RawFrame {
            method: notification.method(),
            params: notification.params(),
        },
        turn_active,
        &mut cb_state.dialect_state,
    );
    if let Some(events) = dialect_events {
        for event in events {
            emit_with_state(state, emitter, event).await;
        }
        return;
    }
    // An agent emitting an ext method codeg has never heard of would otherwise
    // be indistinguishable from an agent saying nothing at all.
    tracing::debug!(target: "codeg_lib::acp::connection",
        method = %notification.method(),
        agent = %agent_type,
        "[ACP] ignoring unrecognized ext notification"
    );
}

/// Read one AIR async-task frame out of a raw `session/update` dispatch.
///
/// This runs BEFORE `MatchDispatch` on purpose, and consuming the frame here is
/// not an optimization — it is the only way to see it at all.
/// `MatchDispatch::if_notification` matches on the METHOD first and then hard-
/// errors when the params don't parse, so it never reaches `.otherwise()`; and
/// the v1 `SessionUpdate` (schema 1.9) is still an internally-tagged enum with
/// no catch-all arm — only the draft v2 enum gained `Other` — so these three
/// variants cannot deserialize. Left alone they would land on the dropped-update path, which
/// also feeds the empty-turn diagnosis — a turn that only ran background work
/// would be reported as an agent that said nothing. Same raw-rewrite seam as
/// [`fix_usage_update_nulls`].
///
/// Deliberately NOT gated on `agent_type`. claude-agent-acp and codex-acp are
/// the two adapters offered the `asyncTasks` capability (see
/// `build_client_capabilities`), so nothing else should send these — but if
/// something does, reading the frame is strictly better than dropping it, since
/// every AIR speaker uses the same vocabulary. The two shapes differ only in how
/// much they fill in: claude names a `description`, `usage` and
/// `outputFilePath`; codex sends the command as `name` and stops there.
pub(super) fn air_async_task_delta(dispatch: &Dispatch) -> Option<AsyncTaskDelta> {
    let Dispatch::Notification(msg) = dispatch else {
        return None;
    };
    // Method-checked as well as shape-checked. These frames only ever ride on
    // `session/update`, and claiming a dispatch before the typed pipeline is
    // destructive — nothing downstream gets a second look at it — so a future
    // extension method that happens to nest an `update.sessionUpdate` must not
    // be swallowed here. (Session scoping is already settled upstream: this
    // dispatch came off an `AgentSession` read, which only yields frames whose
    // session id matches.)
    if msg.method() != "session/update" {
        return None;
    }
    let update = msg.params.get("update")?;
    let spawned = match update.get("sessionUpdate").and_then(|v| v.as_str())? {
        "async_task_spawned" => true,
        "async_task_progress" | "async_task_state_update" => false,
        _ => return None,
    };
    let field = |key: &str| air_task_str(update.get(key));
    let task_id = field("asyncTaskId")?;
    Some(AsyncTaskDelta {
        task_id,
        spawned,
        name: field("name"),
        task_type: field("taskType"),
        description: field("description"),
        show_in_transcript: update.get("showInTranscript").and_then(|v| v.as_bool()),
        can_stop: update.get("canStop").and_then(|v| v.as_bool()),
        state: field("state"),
        summary: field("summary"),
        last_tool_name: field("lastToolName"),
        usage: air_task_usage(update.get("usage")),
        output_file_path: field("outputFilePath"),
        tool_call_id: field("toolCallId"),
        phase: None,
        current_agent: None,
    })
}

/// A trimmed non-blank string field, or `None`. Blank is treated as absent so a
/// whitespace-only summary can't blank out a good one during the merge.
pub(crate) fn air_task_str(value: Option<&serde_json::Value>) -> Option<String> {
    let s = value?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// All-or-nothing, matching the adapter: it drops a `usage` object that is
/// missing any of the three counters rather than publishing a partial one.
pub(super) fn air_task_usage(value: Option<&serde_json::Value>) -> Option<AsyncTaskUsage> {
    let usage = value?;
    let n = |key: &str| usage.get(key).and_then(serde_json::Value::as_u64);
    Some(AsyncTaskUsage {
        total_tokens: n("totalTokens")?,
        tool_uses: n("toolUses")?,
        duration_ms: n("durationMs")?,
    })
}

/// Read one background-task row the agent's dialect restates off a raw
/// dispatch (Grok's background workflows, see
/// `dialect::grok::ext::grok_workflow_task_delta`). Consumed before the typed
/// pipeline like [`air_async_task_delta`], at the same three seams.
pub(super) fn grok_workflow_task_delta(dispatch: &Dispatch, agent_type: AgentType) -> Option<AsyncTaskDelta> {
    raw_frame(dispatch)
        .and_then(|frame| crate::acp::dialect::dialect_for(agent_type).background_task(&frame))
}

/// Read one ACP Session Notice out of a raw `session/update` dispatch.
///
/// Runs BEFORE `MatchDispatch`, at the same seam as [`air_async_task_delta`].
/// Unlike those AIR frames a notice DOES deserialize as a typed
/// `SessionUpdate::Notice` since schema 1.9 (`unstable_session_notices`), so the
/// raw read is a choice rather than the only way in: the three seams that call
/// it — the `session/load` replay drain, the idle loop and the in-turn loop —
/// each settle a notice differently (dropped on replay, never counted as turn
/// output), and claiming it ahead of the typed pipeline keeps that policy in
/// one visible place per seam. It is also what keeps a notice with a blank
/// title out, which the typed struct would accept. Method-checked as well as
/// shape-checked, because claiming a dispatch before the typed pipeline is
/// destructive.
///
/// `title` is REQUIRED and non-empty per the RFD; a notice without one is
/// dropped rather than surfaced, since the consumer would have nothing to show
/// but an empty toast. `description` is optional, and blank is treated as
/// absent so a whitespace-only detail cannot open an empty second line.
///
/// Deliberately NOT gated on `agent_type`, matching [`air_async_task_delta`]:
/// only the agents `build_client_capabilities` advertises `session.notices`
/// to should send these, but if another does, showing the advisory beats
/// dropping it — the vocabulary is the RFD's, not any one adapter's.
pub(super) fn session_notice(dispatch: &Dispatch) -> Option<SessionNotice> {
    let Dispatch::Notification(msg) = dispatch else {
        return None;
    };
    if msg.method() != "session/update" {
        return None;
    }
    let update = msg.params.get("update")?;
    if update.get("sessionUpdate").and_then(|v| v.as_str())? != "notice" {
        return None;
    }
    let title = air_task_str(update.get("title"))?;
    Some(SessionNotice {
        severity: air_task_str(update.get("severity")).unwrap_or_else(|| "info".to_string()),
        title,
        description: air_task_str(update.get("description")),
    })
}
