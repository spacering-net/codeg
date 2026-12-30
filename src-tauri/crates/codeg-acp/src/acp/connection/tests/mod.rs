//! Tests of the connection modules, grouped by agent or area; shared helpers live here.

use super::*;
use crate::acp::dialect::grok::selector_tests::{
    grok_catalog_entry, grok_handshake_picker, grok_remote_catalog,
};
use agent_client_protocol::schema::v1::{Diff, SessionConfigId};

mod antigravity;
mod claude;
mod codebuddy;
mod codex;
mod connection_loop;
mod copilot;
mod cursor;
mod droid;
mod errors;
mod ext;
mod fork_rewind;
mod grok;
mod handshake;
mod hermes_selector_tests;
mod kimi;
mod kiro_ext_tests;
mod launch;
mod mcp;
mod minimax;
mod opencode;
mod permissions;
mod prompt;
mod qoder;
mod selectors;
mod session_open;
mod standard;
mod steering;
mod tools;
mod trae_max_mode_tests;
mod updates;
mod usage;
mod wire_mcp_gate_tests;

/// Unwrap a select selector. The Grok synthesizers only ever build selects, so
/// any other kind is a test failure rather than a branch to handle — this keeps
/// the assertions as terse as the irrefutable `let` they replaced (which
/// stopped compiling once `SessionConfigKindInfo` gained its `Boolean`
/// variant).
fn expect_select(kind: &SessionConfigKindInfo) -> &SessionConfigSelectInfo {
    match kind {
        SessionConfigKindInfo::Select(sel) => sel,
        other => panic!("expected a select config option, got {other:?}"),
    }
}

// ── PermissionQueue (#442) ──────────────────────────────────────────────
//
// The queue is what stops N concurrent `session/request_permission`s from
// collapsing into the single card slot and stranding the losers' responders
// forever. Driven here through a stub responder because the runtime's `Responder`
// has private fields and no public constructor.

/// How a stubbed responder was settled. `Ord` so the drain assertions can
/// sort — `HashMap::drain` yields an arbitrary order.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum StubSettled {
    Selected,
    Cancelled,
}

/// Records `(request_id, how)` into a shared log when settled, so a test can
/// assert that EVERY parked responder was answered exactly once — the whole
/// point of the queue is that none is silently dropped.
struct StubResponder {
    request_id: String,
    log: Arc<std::sync::Mutex<Vec<(String, StubSettled)>>>,
    /// Stands in for the request's `$/cancel_request` marker.
    withdrawn: Arc<std::sync::atomic::AtomicBool>,
}

impl PermissionResponder for StubResponder {
    fn respond_selected(self, _option_id: String) -> bool {
        self.log
            .lock()
            .unwrap()
            .push((self.request_id, StubSettled::Selected));
        true
    }

    fn respond_cancelled(self) {
        self.log
            .lock()
            .unwrap()
            .push((self.request_id, StubSettled::Cancelled));
    }

    fn is_withdrawn(&self) -> bool {
        self.withdrawn.load(std::sync::atomic::Ordering::SeqCst)
    }
}

type StubLog = Arc<std::sync::Mutex<Vec<(String, StubSettled)>>>;

fn stub_queue() -> (PermissionQueue<StubResponder>, StubLog) {
    (
        PermissionQueue::default(),
        Arc::new(std::sync::Mutex::new(Vec::new())),
    )
}

/// Admit `request_id`, a card asking about `tool_call`.
fn admit_stub_about(
    queue: &mut PermissionQueue<StubResponder>,
    log: &StubLog,
    request_id: &str,
    tool_call: serde_json::Value,
) {
    queue.admit(
        StubResponder {
            request_id: request_id.to_string(),
            log: Arc::clone(log),
            withdrawn: Default::default(),
        },
        QueuedPermission {
            request_id: request_id.to_string(),
            tool_call,
            options: vec![],
        },
    );
}

/// What a Stop's drain emits for `agent_type` with two cards parked, one on
/// screen and one waiting, and how their requests were answered.
async fn events_of_a_stop(agent_type: AgentType) -> (Vec<String>, Vec<(String, StubSettled)>) {
    let (mut q, log) = stub_queue();
    admit_stub_about(
        &mut q,
        &log,
        "r1",
        serde_json::json!({"toolCallId": "call-1"}),
    );
    admit_stub_about(
        &mut q,
        &log,
        "r2",
        serde_json::json!({"toolCallId": "call-2"}),
    );
    let perms = tokio::sync::Mutex::new(q);
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-stop".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    )));
    let mut events = state.read().await.in_process_stream().subscribe();
    drain_permissions_on_stop_then_emit(
        &perms,
        &state,
        &EventEmitter::Noop,
        agent_type,
        AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "s1".to_string(),
            stop_reason: "cancelled".to_string(),
            agent_type: agent_type.to_string(),
        },
    )
    .await;
    let mut seen = Vec::new();
    while let Ok(envelope) = events.try_recv() {
        seen.push(match &envelope.payload {
            AcpEvent::PermissionResolved {
                request_id,
                option_id,
                ..
            } => format!("resolved {request_id} {option_id:?}"),
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                status,
                content,
                raw_output,
                ..
            } => {
                let closing = Some(crate::acp::dialect::qoder::STOPPED_CALL_RESULT);
                assert_eq!(content.as_deref(), closing);
                assert_eq!(raw_output.as_deref(), closing);
                format!("closed {tool_call_id} {}", status.as_deref().unwrap_or("-"))
            }
            AcpEvent::TurnComplete { stop_reason, .. } => format!("turn {stop_reason}"),
            other => format!("{other:?}"),
        });
    }
    let mut settled = log.lock().unwrap().clone();
    settled.sort();
    (seen, settled)
}

fn diff_content(path: &str, old: Option<&str>, new: &str) -> ToolCallContent {
    let mut d = Diff::new(path, new);
    if let Some(o) = old {
        d = d.old_text(o.to_string());
    }
    ToolCallContent::Diff(d)
}

/// Clone a `_meta` map out of a JSON object literal, mirroring how codex-acp
/// ships tool-call / session-info `_meta`.
fn meta_map(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    v.as_object().expect("object").clone()
}

/// Commands as claude-agent-acp 0.99.1 sent them to codeg's capabilities
/// (recorded live; the home directory renamed), in one of two lists.
/// `before_read`: the list `session/new` sends, which marks only the skills
/// whose `SKILL.md` the adapter finds under the cwd or the home directory.
/// Otherwise the list it sends again once Claude Code's own skill list has
/// been read (#1473), which marks the plugin and the bundled skills too.
fn claude_0991_commands(
    before_read: bool,
) -> Vec<agent_client_protocol::schema::v1::AvailableCommand> {
    let skill = |path: Option<&str>| match path {
        Some(path) => serde_json::json!({"jetbrains": {"air": {
            "version": 1, "kind": "skill", "skillPath": path,
        }}}),
        None => serde_json::json!({"jetbrains": {"air": {"version": 1, "kind": "skill"}}}),
    };
    let mut commands = vec![
        serde_json::json!({"name": "user-skill", "description": "User skill probe (user)", "input": null,
            "_meta": skill(Some("/home/u/.claude/skills/user-skill/SKILL.md"))}),
        serde_json::json!({"name": "prompt-cmd", "description": "Prompt command probe (project)", "input": null}),
        serde_json::json!({"name": "plug:pskill", "description": "(plug) Plugin skill probe", "input": null}),
        serde_json::json!({"name": "simplify", "description": "Review the changed code", "input": {"hint": "[<target>]"}}),
        serde_json::json!({"name": "compact", "description": "Free up context by summarizing the conversation so far",
            "input": {"hint": "<optional custom summarization instructions>"}}),
        serde_json::json!({"name": "mcp", "description": "Show the MCP servers and their status, or reconnect, enable, or disable a server",
            "input": {"hint": "[reconnect|enable|disable [<server>|all]]"}}),
    ];
    if !before_read {
        commands[2]["_meta"] = skill(Some("/home/u/plugins/plug/skills/pskill/SKILL.md"));
        commands[3]["_meta"] = skill(None);
    }
    serde_json::from_value(serde_json::Value::Array(commands)).expect("ACP commands")
}

/// The skill marks each listed command carries, as `(name, skill, path)`.
fn skill_marks(commands: &[AvailableCommandInfo]) -> Vec<(&str, bool, Option<&str>)> {
    commands
        .iter()
        .map(|c| (c.name.as_str(), c.skill, c.skill_path.as_deref()))
        .collect()
}

/// [`drive_session_info_title`] for `agent_type`.
async fn drive_session_info_title_from(
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    title: &str,
) {
    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "session_info_update",
        "title": title,
    }))
    .expect("valid session_info_update wire shape");
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    emit_conversation_update(
        state,
        &EventEmitter::Noop,
        agent_type,
        update,
        None,
        &mut cache,
        &mut cb,
    )
    .await;
}

/// Titles emitted on this connection so far, oldest first.
async fn emitted_native_titles(state: &Arc<RwLock<SessionState>>) -> Vec<String> {
    state
        .read()
        .await
        .in_process_events_after(0)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| match &e.payload {
            AcpEvent::NativeSessionTitle { title } => Some(title.clone()),
            _ => None,
        })
        .collect()
}

fn title_test_state(conversation_id: Option<i32>) -> Arc<RwLock<SessionState>> {
    let mut st = SessionState::new(
        "conn-title".to_string(),
        AgentType::CodeBuddy,
        None,
        "win".to_string(),
        None,
    );
    st.conversation_id = conversation_id;
    Arc::new(RwLock::new(st))
}

/// A codex-acp 2.0.0 `diffPatch` block, as recorded off its scenario
/// harness with the capability declared.
fn patch_block(path: &str, patch: serde_json::Value) -> ToolCallContent {
    let mut d = Diff::new(path, "");
    d.meta = Some(meta_map(serde_json::json!({
        "kind": "update",
        "jetbrains": {"air": {"version": 1, "diffPatch": patch}}
    })));
    ToolCallContent::Diff(d)
}

fn grok_subagent_notif(update: serde_json::Value) -> UntypedMessage {
    UntypedMessage::new(
        "_x.ai/session/update",
        serde_json::json!({ "sessionId": "sess-1", "update": update }),
    )
    .unwrap()
}

/// A wire message as the dialect hooks read it (what `raw_frame` hands them).
fn raw_of(message: &UntypedMessage) -> crate::acp::dialect::RawFrame<'_> {
    crate::acp::dialect::RawFrame {
        method: message.method(),
        params: message.params(),
    }
}

/// Helper mirroring what claude-agent-acp puts on the wire: a plain
/// `session/update` notification carrying one AIR async-task frame.
fn async_task_notif(update: serde_json::Value) -> Dispatch {
    Dispatch::Notification(
        UntypedMessage::new(
            "session/update",
            serde_json::json!({ "sessionId": "s", "update": update }),
        )
        .unwrap(),
    )
}

// ---- empty-turn diagnosis ----

fn drop_err(msg: &str) -> String {
    msg.to_string()
}

/// What a [`HandshakeAgent`] does with the requests that establish a session.
#[derive(Clone, Default)]
struct HandshakeScript {
    /// Never answer Initialize.
    stall_initialize: bool,
    /// While opening the session, have codeg run this command line in a
    /// terminal it hosts, and report "terminal started" once it has.
    terminal: Option<String>,
    /// Refuse session/new, once released, instead of opening a session.
    fail_session_new: bool,
    /// Advertise `loadSession` and answer session/load with this ACP error
    /// body, as the agent's JSON-RPC answer would carry it.
    load_error: Option<serde_json::Value>,
    /// Advertise `session/resume` and answer it with this ACP error body.
    resume_error: Option<serde_json::Value>,
    /// Reject every prompt with this ACP error body.
    prompt_error: Option<serde_json::Value>,
    /// Say this before ending a prompt's turn.
    reply: Option<String>,
}

/// An in-process agent for `run_connection`'s handshake. It reports each
/// request it receives (a prompt with its text), answers Initialize unless
/// its script stalls there, holds session/new until `open_session` is
/// notified, and ends every prompt at once. `closed` fires when codeg's end
/// of the connection goes away.
struct HandshakeAgent {
    seen: mpsc::UnboundedReceiver<String>,
    open_session: Arc<tokio::sync::Notify>,
    closed: oneshot::Receiver<()>,
    task: tokio::task::JoinHandle<()>,
}

impl HandshakeAgent {
    fn start(agent_end: agent_client_protocol::Channel, script: HandshakeScript) -> Self {
        use agent_client_protocol::schema::v1::{InitializeResponse, PromptResponse};

        let HandshakeScript {
            stall_initialize,
            terminal,
            fail_session_new,
            load_error,
            resume_error,
            prompt_error,
            reply,
        } = script;
        let advertises_load = load_error.is_some();
        let advertises_resume = resume_error.is_some();
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let (init_seen, new_seen, load_seen, resume_seen, prompt_seen) = (
            seen_tx.clone(),
            seen_tx.clone(),
            seen_tx.clone(),
            seen_tx.clone(),
            seen_tx,
        );
        let open_session = Arc::new(tokio::sync::Notify::new());
        let release = Arc::clone(&open_session);
        let (closed_tx, closed) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async move |_req: InitializeRequest,
                                responder: Responder<InitializeResponse>,
                                _cx: ConnectionTo<Client>| {
                        let _ = init_seen.send("initialize".to_string());
                        if stall_initialize {
                            // Kept, never answered: dropping it would answer.
                            tokio::spawn(async move {
                                std::future::pending::<()>().await;
                                drop(responder);
                            });
                            return Ok(());
                        }
                        use agent_client_protocol::schema::v1::{
                            AgentCapabilities, SessionCapabilities, SessionResumeCapabilities,
                        };
                        let mut sessions = SessionCapabilities::new();
                        if advertises_resume {
                            sessions = sessions.resume(SessionResumeCapabilities::new());
                        }
                        responder.respond(
                            InitializeResponse::new(ProtocolVersion::V1).agent_capabilities(
                                AgentCapabilities::new()
                                    .load_session(advertises_load)
                                    .session_capabilities(sessions),
                            ),
                        )
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: LoadSessionRequest,
                                responder: Responder<LoadSessionResponse>,
                                _cx: ConnectionTo<Client>| {
                        let _ = load_seen.send("session/load".to_string());
                        match load_error.clone() {
                            Some(body) => responder.respond_with_error(
                                serde_json::from_value(body).expect("an ACP error body"),
                            ),
                            None => responder.respond(LoadSessionResponse::new()),
                        }
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: ResumeSessionRequest,
                                responder: Responder<ResumeSessionResponse>,
                                _cx: ConnectionTo<Client>| {
                        let _ = resume_seen.send("session/resume".to_string());
                        match resume_error.clone() {
                            Some(body) => responder.respond_with_error(
                                serde_json::from_value(body).expect("an ACP error body"),
                            ),
                            None => responder.respond(ResumeSessionResponse::new()),
                        }
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: NewSessionRequest,
                                responder: Responder<NewSessionResponse>,
                                cx: ConnectionTo<Client>| {
                        let _ = new_seen.send("session/new".to_string());
                        let (seen, release) = (new_seen.clone(), Arc::clone(&release));
                        let terminal = terminal.clone();
                        // Off the handler, so the held answer doesn't hold
                        // up the agent's other incoming messages.
                        tokio::spawn(async move {
                            if let Some(command) = terminal {
                                cx.send_request_to(
                                    Client,
                                    CreateTerminalRequest::new(SessionId::new("s1"), command),
                                )
                                .block_task()
                                .await?;
                                let _ = seen.send("terminal started".to_string());
                            }
                            release.notified().await;
                            if fail_session_new {
                                return responder.respond_with_error(
                                    agent_client_protocol::Error::internal_error()
                                        .data("scripted session/new failure"),
                                );
                            }
                            responder.respond(NewSessionResponse::new(SessionId::new("s1")))
                        });
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx: ConnectionTo<Client>| {
                        let text: String = req
                            .prompt
                            .iter()
                            .filter_map(|block| match block {
                                ContentBlock::Text(text) => Some(text.text.as_str()),
                                _ => None,
                            })
                            .collect();
                        let _ = prompt_seen.send(format!("session/prompt: {text}"));
                        if let Some(reply) = &reply {
                            let chunk = ContentChunk::new(reply.as_str().into());
                            cx.send_notification_to(
                                Client,
                                SessionNotification::new(
                                    req.session_id.clone(),
                                    SessionUpdate::AgentMessageChunk(chunk),
                                ),
                            )?;
                        }
                        match prompt_error.clone() {
                            Some(body) => responder.respond_with_error(
                                serde_json::from_value(body).expect("an ACP error body"),
                            ),
                            None => responder.respond(PromptResponse::new(StopReason::EndTurn)),
                        }
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async move |cx: ConnectionTo<Client>| {
                    cx.incoming_closed().await;
                    let _ = closed_tx.send(());
                    Ok(())
                })
                .await;
        });
        Self {
            seen,
            open_session,
            closed,
            task,
        }
    }

    async fn next_request(&mut self) -> String {
        tokio::time::timeout(std::time::Duration::from_secs(10), self.seen.recv())
            .await
            .expect("codeg sends the agent its next request")
            .expect("the agent is running")
    }

    /// Wait for codeg's end of the connection to go away.
    ///
    /// Only once the agent has nothing left to send: an answer still on its
    /// way out when codeg lets go is written into a closed pipe, and the
    /// agent's connection ends on that failed write without reporting the
    /// close.
    async fn closed(self) {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.closed)
            .await
            .expect("codeg closes its end of the connection")
            .expect("the agent saw it close");
        self.task.abort();
    }
}

/// `run_connection` on the other end of a [`HandshakeAgent`], driven the way
/// `spawn_agent_connection` drives it: on a thread of its own with the
/// connection's stack, since a debug build's frame for it does not fit a
/// test thread's.
struct HandshakeRun {
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    handshake: CancellationToken,
    state: Arc<RwLock<SessionState>>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    ended: oneshot::Receiver<Result<(), AcpError>>,
    _dir: tempfile::TempDir,
}

impl HandshakeRun {
    async fn start(client_end: agent_client_protocol::Channel) -> Self {
        Self::start_reopening(client_end, None).await
    }

    /// [`Self::start`] for a conversation that already has the agent
    /// session `session_id`, which the handshake reopens.
    async fn start_reopening(
        client_end: agent_client_protocol::Channel,
        session_id: Option<&str>,
    ) -> Self {
        Self::start_as(client_end, "test-window", session_id, BTreeMap::new()).await
    }

    /// [`Self::start_reopening`] for the window `owner`, with the option
    /// values the user saved.
    async fn start_as(
        client_end: agent_client_protocol::Channel,
        owner: &str,
        session_id: Option<&str>,
        preferred_config_values: BTreeMap<String, String>,
    ) -> Self {
        let env = BTreeMap::new();
        let launch = (AgentType::OpenClaw, &env);
        Self::start_launched(client_end, launch, owner, session_id, preferred_config_values).await
    }

    /// [`Self::start_as`] of an agent launched with an environment. It has to
    /// be one codeg forwards no MCP servers to, so the handshake reads no MCP
    /// config from the machine running the test.
    async fn start_launched(
        client_end: agent_client_protocol::Channel,
        (agent_type, env): (AgentType, &BTreeMap<String, String>),
        owner: &str,
        session_id: Option<&str>,
        preferred_config_values: BTreeMap<String, String>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path().to_path_buf();
        let mut state = SessionState::new(
            "conn-handshake".to_string(),
            agent_type,
            Some(cwd.clone()),
            owner.to_string(),
            None,
        );
        crate::acp::dialect::dialect_for(agent_type).seed_session_state(
            &crate::acp::dialect::Spawn {
                agent: agent_type,
                family: agent_type,
                knob_env: env,
                runtime_env: env,
                cwd: &cwd,
                session_id,
            },
            &mut state,
        );
        let state = Arc::new(RwLock::new(state));
        let session_id = session_id.map(str::to_string);
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let handshake = CancellationToken::new();
        let (ended_tx, ended) = oneshot::channel();
        let runtime = tokio::runtime::Handle::current();
        let (run_state, run_handshake) = (Arc::clone(&state), handshake.clone());
        std::thread::Builder::new()
            .name("acp-conn-handshake-test".to_string())
            .stack_size(crate::driver::shell::CONNECTION_STACK_SIZE)
            .spawn(move || {
                let shell = ConnectionShell::new("conn-handshake", cmd_rx);
                run_state.blocking_write().mirror = Some(Mirror::new(
                    shell.publisher(&EventEmitter::Noop),
                    crate::driver::shell::testing::launch(),
                    "s0",
                    None,
                ));
                let ended = runtime.block_on(run_connection(
                    client_end,
                    "conn-handshake".to_string(),
                    agent_type,
                    Some(cwd.to_string_lossy().into_owned()),
                    session_id,
                    &shell,
                    run_handshake,
                    EventEmitter::Noop,
                    run_state,
                    BTreeMap::new(),
                    TerminalShellRuntimeConfig::new(),
                    None,
                    preferred_config_values,
                    None,
                    FsAccessPolicy::from_env(&cwd, agent_type, &BTreeMap::new()),
                    HostToolsPolicy::from_env(&BTreeMap::new()),
                    crate::parsers::AgentEnv::inherited(),
                    Arc::new(StderrTail::new()),
                    &crate::acp::ext_launch::LaunchExtensions::default(),
                ));
                let _ = ended_tx.send(ended);
            })
            .expect("connection thread");
        Self {
            cmd_tx,
            handshake,
            state,
            events,
            ended,
            _dir: dir,
        }
    }

    /// Admit a prompt the way `send_prompt_inner` does, then hand it over.
    async fn prompt(&self, text: &str) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the connection is running");
    }

    /// As [`Self::prompt`], with a receipt riding the prompt.
    async fn prompt_with_receipt(
        &self,
        text: &str,
        receipt: crate::acp::prompt_receipt::PromptReceipt,
    ) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: Some(receipt),
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the connection is running");
    }

    /// Wait for the turn in flight to end; its stop reason.
    async fn turn_ended_as(&mut self) -> String {
        loop {
            let envelope =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("the turn ends")
                    .expect("event stream");
            if let AcpEvent::TurnComplete { stop_reason, .. } = &envelope.payload {
                return stop_reason.clone();
            }
        }
    }

    /// Everything emitted up to and including the turn's `TurnComplete`.
    async fn events_until_turn_end(&mut self) -> Vec<AcpEvent> {
        let mut seen = Vec::new();
        loop {
            let envelope =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("the turn ends")
                    .expect("event stream");
            let done = matches!(envelope.payload, AcpEvent::TurnComplete { .. });
            seen.push(envelope.payload.clone());
            if done {
                return seen;
            }
        }
    }

    /// Wait for the turn in flight to end.
    async fn turn_completed(&mut self) {
        loop {
            let envelope =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("the turn ends")
                    .expect("event stream");
            if matches!(envelope.payload, AcpEvent::TurnComplete { .. }) {
                return;
            }
        }
    }

    /// How the connection ended — which has to be soon — and what it
    /// emitted on the way.
    async fn ended(mut self) -> (Result<(), AcpError>, Vec<AcpEvent>) {
        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.ended)
            .await
            .expect("the connection ends promptly")
            .expect("the connection thread reports how it ended");
        let mut emitted = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(envelope) => emitted.push(envelope.payload.clone()),
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        (ended, emitted)
    }
}

/// Reopen the session `s-old` with an agent following `script`, and return
/// how the handshake ended, what it emitted, and every request the agent
/// got.
async fn reopen_with(
    script: HandshakeScript,
) -> (Result<(), AcpError>, Vec<AcpEvent>, Vec<String>) {
    reopen_with_quiet_gap(script, std::time::Duration::from_millis(500)).await
}

/// [`reopen_with`], taking the handshake as over once codeg has sent the
/// agent nothing for `quiet_gap` — longer than any pause it makes between
/// two requests of its own.
async fn reopen_with_quiet_gap(
    script: HandshakeScript,
    quiet_gap: std::time::Duration,
) -> (Result<(), AcpError>, Vec<AcpEvent>, Vec<String>) {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(agent_end, script);
    let run = HandshakeRun::start_reopening(client_end, Some("s-old")).await;
    let mut requests = vec![agent.next_request().await];
    // A `session/new` fallback is held by the agent until released: let
    // the handshake go there, as `a_cancelled_handshake_stops_waiting_for_the_session`.
    // One that comes later leaves the handshake waiting, so `ended` fails.
    while let Ok(Some(next)) = tokio::time::timeout(quiet_gap, agent.seen.recv()).await {
        let fallback = next == "session/new";
        requests.push(next);
        if fallback {
            run.handshake.cancel();
            break;
        }
    }
    let (ended, emitted) = run.ended().await;
    while let Ok(next) = agent.seen.try_recv() {
        requests.push(next);
    }
    agent.closed().await;
    (ended, emitted, requests)
}

/// [`reopen_with`] an agent that answers session/load with `load_error`.
async fn reopen_failing_with(
    load_error: serde_json::Value,
) -> (Result<(), AcpError>, Vec<AcpEvent>, Vec<String>) {
    reopen_with(HandshakeScript {
        load_error: Some(load_error),
        ..Default::default()
    })
    .await
}

/// [`reopen_with`] an agent that, as claude-agent-acp does, offers
/// session/resume and answers it and session/load with the same `error`.
async fn reopen_resume_and_load_failing_with(
    error: serde_json::Value,
) -> (Result<(), AcpError>, Vec<AcpEvent>, Vec<String>) {
    reopen_with(HandshakeScript {
        load_error: Some(error.clone()),
        resume_error: Some(error),
        ..Default::default()
    })
    .await
}

fn stdio_server(name: &str) -> McpServer {
    McpServer::Stdio(McpServerStdio::new(
        name,
        std::path::PathBuf::from("/usr/local/bin/node"),
    ))
}

fn event_meta(event: &AcpEvent) -> Option<&serde_json::Value> {
    match event {
        AcpEvent::ToolCall { meta, .. } | AcpEvent::ToolCallUpdate { meta, .. } => {
            meta.as_ref()
        }
        _ => None,
    }
}

// ---- the AIR tool-call contract (claude 0.82.0 / codex 2.0.0) --------
//
// Every frame below is copied from the adapters' own scenario harnesses,
// re-run with codeg's exact `clientCapabilities` against the new pins.

/// Drive `frames` (raw `session/update` payloads) through
/// `emit_conversation_update` on one connection and return every emitted
/// tool-call event, in order.
async fn drive_tool_frames(
    agent: AgentType,
    cb: &mut CodeBuddyLiveState,
    frames: Vec<serde_json::Value>,
) -> (Arc<RwLock<SessionState>>, Vec<AcpEvent>) {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-air".to_string(),
        agent,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    for frame in frames {
        let update: SessionUpdate =
            serde_json::from_value(frame).expect("recorded wire shape parses");
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            agent,
            update,
            None,
            &mut cache,
            cb,
        )
        .await;
    }
    let events = state
        .read()
        .await
        .in_process_events_after(0)
        .expect("events recorded")
        .into_iter()
        .map(|e| e.payload.clone())
        .filter(|e| matches!(e, AcpEvent::ToolCall { .. } | AcpEvent::ToolCallUpdate { .. }))
        .collect();
    (state, events)
}

/// Drive one `SessionUpdate` through `emit_conversation_update` and return
/// the tool-call event fields the pi bridge tests assert on. Shared so each
/// case reads as wire-in / card-out.
async fn pi_emit(
    agent_type: AgentType,
    cache: &mut ToolCallOutputCache,
    cb: &mut CodeBuddyLiveState,
    wire: serde_json::Value,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<bool>,
) {
    let st = SessionState::new(
        "conn-pi".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    );
    let state = Arc::new(RwLock::new(st));
    let emitter = EventEmitter::Noop;
    let update: SessionUpdate =
        serde_json::from_value(wire).expect("valid tool-call wire shape");

    emit_conversation_update(&state, &emitter, agent_type, update, None, cache, cb).await;

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCall {
                content,
                raw_input,
                raw_output,
                ..
            } => Some((
                content.clone(),
                raw_input.clone(),
                raw_output.clone(),
                None,
            )),
            AcpEvent::ToolCallUpdate {
                content,
                raw_input,
                raw_output,
                raw_output_append,
                ..
            } => Some((
                content.clone(),
                raw_input.clone(),
                raw_output.clone(),
                *raw_output_append,
            )),
            _ => None,
        })
        .expect("a tool-call event is emitted")
}

struct TestConversationDepthLookup;

#[async_trait::async_trait]
impl crate::acp::delegation::broker::ConversationDepthLookup for TestConversationDepthLookup {
    async fn parent_of(
        &self,
        _id: i32,
    ) -> Result<Option<i32>, crate::acp::delegation::types::DelegationError> {
        Ok(None)
    }
}

struct TestNoQuestions;

#[async_trait::async_trait]
impl crate::acp::question::SessionQuestionAccess for TestNoQuestions {
    async fn register_question(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
    ) -> Option<crate::acp::question::RegisteredQuestion> {
        None
    }

    async fn cancel_question(&self, _parent_connection_id: &str, _question_id: &str) {}

    async fn cancel_questions_by_parent(&self, _parent_connection_id: &str) {}
}

struct TestNoPlanApprovals;

#[async_trait::async_trait]
impl crate::acp::plan_approval::SessionPlanApprovalAccess for TestNoPlanApprovals {
    async fn register_plan_approval(
        &self,
        _parent_connection_id: &str,
        _tool_call_id: String,
        _plan_markdown: String,
    ) -> Option<crate::acp::plan_approval::RegisteredPlanApproval> {
        None
    }

    async fn cancel_plan_approvals_by_parent(&self, _parent_connection_id: &str) {}
}

struct TestAllAgentsAvailable;

#[async_trait::async_trait]
impl AgentAvailabilityLookup for TestAllAgentsAvailable {
    async fn disabled_agent_wire_slugs(&self) -> Vec<String> {
        Vec::new()
    }
}

fn test_delegation_injection(
    agent_availability: Arc<dyn AgentAvailabilityLookup>,
) -> DelegationInjection {
    use crate::acp::delegation::broker::DelegationBroker;
    use crate::acp::delegation::listener::TokenRegistry;
    use crate::acp::delegation::spawner::{mock::MockSpawner, ConnectionSpawner};

    let broker = Arc::new(DelegationBroker::new(
        Arc::new(MockSpawner::default()) as Arc<dyn ConnectionSpawner>,
        Arc::new(TestConversationDepthLookup)
            as Arc<dyn crate::acp::delegation::broker::ConversationDepthLookup>,
    ));
    DelegationInjection {
        broker,
        tokens: Arc::new(TokenRegistry::default()),
        socket_path: std::path::PathBuf::from("/tmp/codeg-mcp.sock"),
        agent_availability,
        feedback: crate::acp::feedback::FeedbackRuntimeConfig::new(),
        ask: crate::acp::question::QuestionRuntimeConfig::new(),
        sessions: crate::acp::session_info::SessionInfoRuntimeConfig::new(),
        authoring: crate::acp::chat_authoring::ChatAuthoringRuntimeConfig::new(),
        browser: crate::acp::browser_tools::BrowserToolsRuntimeConfig::new(),
        computer: crate::acp::computer_tools::ComputerToolsRuntimeConfig::new(),
        questions: Arc::new(TestNoQuestions)
            as Arc<dyn crate::acp::question::SessionQuestionAccess>,
        plan_approvals: Arc::new(TestNoPlanApprovals)
            as Arc<dyn crate::acp::plan_approval::SessionPlanApprovalAccess>,
    }
}

// ── Boolean config options (cline 3.0.50 `auto_approve`) ──

/// The exact `configOptions` entry cline 3.0.50 ships. Before codeg's schema
/// could parse boolean options (then behind `unstable_boolean_config`,
/// stable in the 1.x schema) this failed to deserialize with
/// `unknown variant 'boolean', expected 'select'` — and because
/// `SessionConfigOption::kind` is a required flattened field, that one entry
/// failed the WHOLE `session/new` response and left cline unusable.
fn cline_auto_approve_json() -> serde_json::Value {
    serde_json::json!({
        "type": "boolean",
        "id": "auto_approve",
        "name": "Auto-approve tools",
        "description": "Automatically approve all tool calls without asking for permission",
        "currentValue": false
    })
}

/// One establishment against a fake Antigravity 1.5.2 whose answer to the
/// session request runs in `current` mode, as both its `modes` and its
/// `mode` selector report it. Like 1.5.2 it answers `set_mode` with `{}` and
/// pushes nothing. Returns the requests it received (`set_mode:<id>` or
/// `<configId>:<value>`), and the session's mode and mode selector after.
async fn establish_antigravity_with_saved_mode(
    current: &str,
    preferred_mode_id: Option<&str>,
    preferred: BTreeMap<String, String>,
) -> (Vec<String>, String, Option<String>) {
    use agent_client_protocol::schema::v1::{
        SetSessionConfigOptionResponse, SetSessionModeResponse,
    };

    fn mode_options(current: &str) -> serde_json::Value {
        serde_json::json!([{
            "type": "select",
            "id": "mode",
            "name": "Session Mode",
            "category": "mode",
            "currentValue": current,
            "options": [
                {"value": "default", "name": "Default"},
                {"value": "auto_edit", "name": "Auto Edit"},
                {"value": "yolo", "name": "YOLO"},
            ],
        }, {
            "type": "select",
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": "gemini-3.8-flash",
            "options": [{"value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash"}],
        }])
    }
    let answer: NewSessionResponse = serde_json::from_value(serde_json::json!({
        "sessionId": "s1",
        "modes": {
            "currentModeId": current,
            "availableModes": [
                {"id": "default", "name": "Default"},
                {"id": "auto_edit", "name": "Auto Edit"},
                {"id": "yolo", "name": "YOLO"},
            ],
        },
        "configOptions": mode_options(current),
    }))
    .expect("parses");
    let received = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let (mode_received, option_received) = (Arc::clone(&received), Arc::clone(&received));
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent_answer = answer.clone();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async move |_req: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx: ConnectionTo<Client>| {
                    responder.respond(agent_answer.clone())
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionModeRequest,
                            responder: Responder<SetSessionModeResponse>,
                            _cx: ConnectionTo<Client>| {
                    mode_received
                        .lock()
                        .unwrap()
                        .push(format!("set_mode:{}", req.mode_id));
                    responder.respond(SetSessionModeResponse::new())
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx: ConnectionTo<Client>| {
                    let wire = serde_json::to_value(&req).expect("serializes");
                    let value = wire["value"].as_str().unwrap_or_default().to_string();
                    option_received.lock().unwrap().push(format!(
                        "{}:{value}",
                        wire["configId"].as_str().unwrap_or_default()
                    ));
                    responder.respond(SetSessionConfigOptionResponse::new(
                        serde_json::from_value::<Vec<SessionConfigOption>>(mode_options(
                            &value,
                        ))
                        .expect("parses"),
                    ))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });

    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-antigravity-mode".to_string(),
        AgentType::Antigravity,
        None,
        "antigravity-mode-replay".to_string(),
        None,
    )));
    let establishment_state = Arc::clone(&state);
    let preferred_mode_id = preferred_mode_id.map(str::to_string);
    Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let raw = cx
                .send_request_to(
                    Agent,
                    UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                )
                .block_task()
                .await?;
            let response: NewSessionResponse = serde_json::from_value(raw)
                .map_err(agent_client_protocol::Error::into_internal_error)?;
            let initial = response.config_options.clone().unwrap_or_default();
            let session = AgentSession::attach(&cx, response)?;
            emit_session_modes(&establishment_state, &EventEmitter::Noop, session.modes())
                .await;
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &establishment_state,
                &EventEmitter::Noop,
                AgentType::Antigravity,
                None,
                None,
                preferred_mode_id.as_deref(),
                &preferred,
                initial,
            )
            .await?;
            Ok(())
        })
        .await
        .expect("the establishment runs");
    agent.abort();

    let received = received.lock().unwrap().clone();
    let state = state.read().await;
    let mode = state.modes.as_ref().expect("modes").current_mode_id.clone();
    let option =
        current_config_option_values(state.config_options.as_deref().unwrap_or_default())
            .get("mode")
            .cloned();
    (received, mode, option)
}

// ── Grok background workflows and the turns Grok starts itself (#859) ───
//
// Driven through `run_conversation_loop` over the real runtime and an
// in-memory pipe. The scripted agent replays frames captured from grok
// 1.0.41 running `/workflow <name>` against a two-phase, one-agent script.

/// One scripted Grok frame: JSON-RPC method + params.
type GrokFrame = (&'static str, serde_json::Value);

/// What the scripted Grok sends, and when.
#[derive(Default)]
struct GrokScript {
    /// While the prompt is open, before its response.
    in_turn: Vec<GrokFrame>,
    /// Hold the prompt response until the test releases it.
    hold_response: bool,
    /// `_meta.promptId` on the prompt response.
    prompt_id: &'static str,
    /// After the response, once the test has seen the turn end — frames of
    /// the prompt's turn that the IDLE loop reads. Grok sends them just
    /// before the response, but the turn loop picks a ready response over
    /// queued updates at random, so this is where they can end up.
    after_response: Vec<GrokFrame>,
    /// On the test's go-ahead: work Grok does on its own between turns.
    later: Vec<GrokFrame>,
    /// When the client sends `session/cancel`.
    on_cancel: Vec<GrokFrame>,
    /// When the client asks for a fork: sent while the request is
    /// outstanding, before it is answered with an error.
    on_fork: Vec<GrokFrame>,
    /// Whether the session can be forked.
    forks: bool,
    /// Refuse this many prompts first, as Kimi Code refuses one while a
    /// turn of its own runs (`turn.agent_busy`).
    refuse_busy: usize,
    /// Right after each such refusal.
    on_busy: Vec<GrokFrame>,
}

fn grok_frame(
    method: &'static str,
    update: serde_json::Value,
    meta: serde_json::Value,
) -> GrokFrame {
    (
        method,
        serde_json::json!({"sessionId": "s1", "update": update, "_meta": meta}),
    )
}

/// The turns Grok runs on its own, as its dialect remembers them in `cb`.
fn grok_turns(cb: &mut CodeBuddyLiveState) -> &mut crate::acp::dialect::AgentTurns {
    crate::acp::dialect::dialect_for(AgentType::Grok)
        .agent_turns(&mut cb.dialect_state)
        .expect("Grok runs turns of its own")
}

/// A streamed chunk. Grok stamps the running prompt's id on every chunk's
/// OUTER `_meta` — except a straggler it flushes after cancelling a turn.
fn grok_chunk(kind: &str, text: &str, prompt_id: Option<&str>) -> GrokFrame {
    let mut meta = serde_json::json!({"eventId": "s1-chunk", "totalTokens": 2597});
    if let Some(prompt_id) = prompt_id {
        meta["promptId"] = prompt_id.into();
    }
    grok_frame(
        "session/update",
        serde_json::json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}}),
        meta,
    )
}

/// The last frame of a script: its `AvailableCommands` event tells the
/// test that everything before it has been through the loop.
fn grok_barrier() -> GrokFrame {
    grok_frame(
        "session/update",
        serde_json::json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
        serde_json::json!({}),
    )
}

/// The method of a scripted frame sent as a request rather than a
/// notification: the agent asks for permission and waits, off the handler,
/// for an answer it then ignores.
const PERMISSION_REQUEST_FRAME: &str = "session/request_permission";

fn send_grok_frames(
    cx: &ConnectionTo<Client>,
    frames: &[GrokFrame],
) -> Result<(), agent_client_protocol::Error> {
    for (method, params) in frames {
        if *method == PERMISSION_REQUEST_FRAME {
            let request: RequestPermissionRequest = serde_json::from_value(params.clone())
                .map_err(agent_client_protocol::Error::into_internal_error)?;
            let answer = cx.send_request_to(Client, request);
            tokio::spawn(async move {
                let _ = answer.block_task().await;
            });
            continue;
        }
        cx.send_notification(UntypedMessage::new(method, params.clone())?)?;
    }
    Ok(())
}

/// Records the connections whose parked questions / plan approvals were
/// reclaimed — what a loop test can see of `DelegationInjection`'s ask
/// registries.
#[derive(Default)]
struct RecordingAsks {
    questions: std::sync::Mutex<Vec<String>>,
    plan_approvals: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crate::acp::question::SessionQuestionAccess for RecordingAsks {
    async fn register_question(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
    ) -> Option<crate::acp::question::RegisteredQuestion> {
        None
    }

    async fn cancel_question(&self, _parent_connection_id: &str, _question_id: &str) {}

    async fn cancel_questions_by_parent(&self, parent_connection_id: &str) {
        self.questions
            .lock()
            .unwrap()
            .push(parent_connection_id.to_string());
    }
}

#[async_trait::async_trait]
impl crate::acp::plan_approval::SessionPlanApprovalAccess for RecordingAsks {
    async fn register_plan_approval(
        &self,
        _parent_connection_id: &str,
        _tool_call_id: String,
        _plan_markdown: String,
    ) -> Option<crate::acp::plan_approval::RegisteredPlanApproval> {
        None
    }

    async fn cancel_plan_approvals_by_parent(&self, parent_connection_id: &str) {
        self.plan_approvals
            .lock()
            .unwrap()
            .push(parent_connection_id.to_string());
    }
}

/// `session/set_model` as the agent receives it, the raw params object.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_model", response = serde_json::Value)]
#[serde(transparent)]
struct TestSetModelRequest(serde_json::Value);

/// `_x.ai/session/fork` as the agent receives it, the raw params object.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "_x.ai/session/fork", response = serde_json::Value)]
#[serde(transparent)]
struct TestGrokForkRequest(serde_json::Value);

/// `_x.ai/interject` as the agent receives it, the raw params object.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "_x.ai/interject", response = serde_json::Value)]
#[serde(transparent)]
struct TestInterjectRequest(serde_json::Value);

/// `run_conversation_loop` for a Grok session, attached to a scripted agent.
struct GrokLoop {
    state: Arc<RwLock<SessionState>>,
    asks: Arc<RecordingAsks>,
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    /// Every event the loop emitted so far, in order.
    seen: Vec<AcpEvent>,
    /// Every `session/set_model` the agent received, in order.
    set_models: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    /// Every `_x.ai/interject` the agent received, in order.
    interjections: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    /// How many `session/prompt` requests the agent received.
    prompts: Arc<std::sync::atomic::AtomicUsize>,
    go: Arc<tokio::sync::Notify>,
    respond: Arc<tokio::sync::Notify>,
    after: Arc<tokio::sync::Notify>,
    client: tokio::task::JoinHandle<()>,
    agent: tokio::task::JoinHandle<()>,
}

impl GrokLoop {
    async fn start(script: GrokScript) -> Self {
        Self::start_for(script, AgentType::Grok).await
    }

    async fn start_for(script: GrokScript, agent_type: AgentType) -> Self {
        use agent_client_protocol::schema::v1::PromptResponse;

        let supports_fork = script.forks;
        let script = Arc::new(script);
        let go = Arc::new(tokio::sync::Notify::new());
        let respond = Arc::new(tokio::sync::Notify::new());
        let after = Arc::new(tokio::sync::Notify::new());
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();

        let prompt_script = Arc::clone(&script);
        let cancel_script = Arc::clone(&script);
        let fork_script = Arc::clone(&script);
        let agent_go = Arc::clone(&go);
        let agent_respond = Arc::clone(&respond);
        let agent_after = Arc::clone(&after);
        let set_models = Arc::new(std::sync::Mutex::new(Vec::new()));
        let agent_set_models = Arc::clone(&set_models);
        let interjections = Arc::new(std::sync::Mutex::new(Vec::new()));
        let agent_interjections = Arc::clone(&interjections);
        let prompts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let agent_prompts = Arc::clone(&prompts);
        let agent = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async |_req: NewSessionRequest,
                           responder: Responder<NewSessionResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder.respond(NewSessionResponse::new(SessionId::new("s1")))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: TestSetModelRequest,
                                responder: Responder<serde_json::Value>,
                                _cx: ConnectionTo<Client>| {
                        agent_set_models.lock().unwrap().push(req.0);
                        responder.respond(serde_json::json!({}))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: TestInterjectRequest,
                                responder: Responder<serde_json::Value>,
                                _cx: ConnectionTo<Client>| {
                        agent_interjections.lock().unwrap().push(req.0);
                        responder.respond(serde_json::json!({"result": {"status": "queued"}}))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx: ConnectionTo<Client>| {
                        let seen = agent_prompts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if seen < prompt_script.refuse_busy {
                            responder.respond_with_error(
                                agent_client_protocol::Error::new(
                                    -32600,
                                    "Invalid request: another turn is already in progress",
                                )
                                .data(serde_json::json!({"code": "turn.agent_busy"})),
                            )?;
                            return send_grok_frames(&cx, &prompt_script.on_busy);
                        }
                        send_grok_frames(&cx, &prompt_script.in_turn)?;
                        let script = Arc::clone(&prompt_script);
                        let respond = Arc::clone(&agent_respond);
                        let after = Arc::clone(&agent_after);
                        // Off the handler, so a held response doesn't hold
                        // up the agent's other incoming messages.
                        tokio::spawn(async move {
                            if script.hold_response {
                                respond.notified().await;
                            }
                            let mut meta = serde_json::Map::new();
                            meta.insert("promptId".into(), script.prompt_id.into());
                            responder.respond(PromptResponse::new(StopReason::EndTurn).meta(meta))?;
                            if script.after_response.is_empty() {
                                return Ok(());
                            }
                            after.notified().await;
                            send_grok_frames(&cx, &script.after_response)
                        });
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .on_receive_notification(
                    async move |_cancel: CancelNotification, cx: ConnectionTo<Client>| {
                        send_grok_frames(&cx, &cancel_script.on_cancel)
                    },
                    on_receive_notification!(),
                )
                .on_receive_request(
                    async move |_req: TestGrokForkRequest,
                                responder: Responder<serde_json::Value>,
                                cx: ConnectionTo<Client>| {
                        send_grok_frames(&cx, &fork_script.on_fork)?;
                        responder.respond_with_error(
                            agent_client_protocol::Error::internal_error()
                                .data("scripted fork failure"),
                        )
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async move |cx: ConnectionTo<Client>| {
                    agent_go.notified().await;
                    send_grok_frames(&cx, &script.later)?;
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });

        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-grok".to_string(),
            agent_type,
            None,
            "win".to_string(),
            None,
        )));
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let shell = ConnectionShell::new("conn-grok", cmd_rx);
        let loop_state = Arc::clone(&state);
        let catalog_state = Arc::clone(&state);
        let asks = Arc::new(RecordingAsks::default());
        let injection = DelegationInjection {
            questions: Arc::clone(&asks) as Arc<dyn crate::acp::question::SessionQuestionAccess>,
            plan_approvals: Arc::clone(&asks)
                as Arc<dyn crate::acp::plan_approval::SessionPlanApprovalAccess>,
            ..test_delegation_injection(
                Arc::new(TestAllAgentsAvailable) as Arc<dyn AgentAvailabilityLookup>
            )
        };
        let client = tokio::spawn(async move {
            let _ = Client
                .builder()
                // As `run_connection` registers it: the catalog broadcast
                // names no session, so no session router sees it.
                .with_handler(DialectConnectionFrames {
                    dialect: crate::acp::dialect::dialect_for(AgentType::Grok),
                    state: catalog_state,
                    emitter: EventEmitter::Noop,
                })
                .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                    let raw = cx
                        .send_request_to(
                            Agent,
                            UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                        )
                        .block_task()
                        .await?;
                    let response: NewSessionResponse = serde_json::from_value(raw)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    let mut session = AgentSession::attach(&cx, response)?;
                    let perms = PendingPermissions::default();
                    let stderr_tail = Arc::new(StderrTail::new());
                    run_conversation_loop(
                        &mut session,
                        "conn-grok",
                        &EventEmitter::Noop,
                        &loop_state,
                        agent_type,
                        &perms,
                        &shell,
                        Arc::new(TerminalRuntime::with_base_env(BTreeMap::new())),
                        "/tmp",
                        supports_fork,
                        &[],
                        Some(&injection),
                        &stderr_tail,
                    )
                    .await?;
                    Ok(())
                })
                .await;
        });

        Self {
            state,
            asks,
            cmd_tx,
            events,
            seen: Vec::new(),
            set_models,
            interjections,
            prompts,
            go,
            respond,
            after,
            client,
            agent,
        }
    }

    /// Admit a prompt the way `send_prompt_inner` does, then hand it over.
    async fn prompt(&self, text: &str) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the loop is running");
    }

    async fn send(&self, cmd: ConnectionCommand) {
        self.cmd_tx.send(cmd).await.expect("the loop is running");
    }

    /// Steer the running turn the way `submit_feedback_native` does.
    async fn steer(&self, text: &str) -> Result<SteerOutcome, AcpError> {
        let (reply, outcome) = oneshot::channel();
        let admitted_turns_completed = self.state.read().await.turns_completed;
        self.send(ConnectionCommand::Steer {
            note_id: "note".to_string(),
            admitted_turns_completed,
            recorded: oneshot::channel().1,
            blocks: vec![PromptInputBlock::Text { text: text.into() }],
            expect_turns_completed: None,
            extension_frames: Vec::new(),
            reply,
        })
        .await;
        outcome.await.expect("the loop answers")
    }

    /// Let the scripted agent send its between-turns frames.
    fn release_later(&self) {
        self.go.notify_one();
    }

    /// Let a held prompt response go out.
    fn release_response(&self) {
        self.respond.notify_one();
    }

    /// How many times this connection's parked questions and plan
    /// approvals were reclaimed.
    fn reclaimed_asks(&self) -> (usize, usize) {
        let count = |log: &std::sync::Mutex<Vec<String>>| {
            log.lock().unwrap().iter().filter(|c| *c == "conn-grok").count()
        };
        (count(&self.asks.questions), count(&self.asks.plan_approvals))
    }

    /// Wait for the prompt's turn to end, then let the frames the idle
    /// loop is to read after it go out; returns the turn end's index.
    async fn after_turn_end(&mut self) -> usize {
        let end = self
            .until("the prompt's turn end", |e| {
                matches!(e, AcpEvent::TurnComplete { .. })
            })
            .await;
        self.after.notify_one();
        end
    }

    /// Record events until one matches, and return its index in `seen`.
    async fn until(&mut self, what: &str, matches: impl Fn(&AcpEvent) -> bool) -> usize {
        let deadline = std::time::Duration::from_secs(10);
        loop {
            let envelope = tokio::time::timeout(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; saw {:#?}", self.seen))
                .expect("event stream");
            self.seen.push(envelope.payload.clone());
            if matches(&envelope.payload) {
                return self.seen.len() - 1;
            }
        }
    }

    async fn until_barrier(&mut self) -> usize {
        self.until("the script's barrier", |e| {
            matches!(e, AcpEvent::AvailableCommands { .. })
        })
        .await
    }

    async fn shutdown(self) {
        let _ = self.cmd_tx.send(ConnectionCommand::Disconnect).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.client).await;
        self.agent.abort();
    }
}

fn turn_completes(seen: &[AcpEvent]) -> Vec<(usize, String)> {
    seen.iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            AcpEvent::TurnComplete { stop_reason, .. } => Some((i, stop_reason.clone())),
            _ => None,
        })
        .collect()
}

fn prompting_edges(seen: &[AcpEvent]) -> Vec<usize> {
    seen.iter()
        .enumerate()
        .filter(|(_, e)| {
            matches!(
                e,
                AcpEvent::StatusChanged {
                    status: ConnectionStatus::Prompting
                }
            )
        })
        .map(|(i, _)| i)
        .collect()
}

// ── Grok's model catalog broadcast, `_x.ai/models/update` (#876) ────────
//
// Shapes captured live off `grok agent stdio` (1.0.40): the broadcast is
// connection-level — NO `sessionId` — and grok repeats it within a few
// milliseconds. Its per-model `_meta.reasoningEffort` is the CATALOG
// default, while the same field in a handshake's `models` folds in the
// session's own effort. The catalog and the picker it refreshes are the
// dialect's fixtures.

fn grok_models_update_frame(current: &str, models: Vec<serde_json::Value>) -> GrokFrame {
    (
        "_x.ai/models/update",
        serde_json::json!({"currentModelId": current, "availableModels": models}),
    )
}

fn select_values(option: &SessionConfigOptionInfo) -> Vec<String> {
    expect_select(&option.kind)
        .options
        .iter()
        .map(|o| o.value.clone())
        .collect()
}

fn config_option_events(seen: &[AcpEvent]) -> Vec<Vec<SessionConfigOptionInfo>> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::SessionConfigOptions { config_options } => Some(config_options.clone()),
            _ => None,
        })
        .collect()
}

/// `_session/steering` as the agent receives it, the raw params object.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "_session/steering", response = serde_json::Value)]
#[serde(transparent)]
struct TestSteeringRequest(serde_json::Value);

/// A claude connection's conversation loop behind an agent that holds each
/// prompt response until told to answer and accepts every steer — for the
/// places a question parked by codeg's `ask_user_question` is swept.
struct AskSweepLoop {
    state: Arc<RwLock<SessionState>>,
    asks: Arc<RecordingAsks>,
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    respond: Arc<tokio::sync::Notify>,
    /// How many question sweeps had run when each steer reached the agent.
    sweeps_at_steer: Arc<std::sync::Mutex<Vec<usize>>>,
    client: tokio::task::JoinHandle<()>,
    agent: tokio::task::JoinHandle<()>,
}

impl AskSweepLoop {
    const CONN: &'static str = "conn-claude";

    async fn start() -> Self {
        use agent_client_protocol::schema::v1::PromptResponse;

        let asks = Arc::new(RecordingAsks::default());
        let respond = Arc::new(tokio::sync::Notify::new());
        let sweeps_at_steer = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();

        let agent_respond = Arc::clone(&respond);
        let agent_asks = Arc::clone(&asks);
        let agent_sweeps = Arc::clone(&sweeps_at_steer);
        let agent = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async |_req: NewSessionRequest,
                           responder: Responder<NewSessionResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder.respond(NewSessionResponse::new(SessionId::new("s1")))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: PromptRequest,
                                responder: Responder<PromptResponse>,
                                _cx: ConnectionTo<Client>| {
                        let respond = Arc::clone(&agent_respond);
                        // Off the handler, so the held response doesn't hold
                        // up the steer behind it.
                        tokio::spawn(async move {
                            respond.notified().await;
                            responder.respond(PromptResponse::new(StopReason::EndTurn))
                        });
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: TestSteeringRequest,
                                responder: Responder<serde_json::Value>,
                                _cx: ConnectionTo<Client>| {
                        let swept = agent_asks.questions.lock().unwrap().len();
                        agent_sweeps.lock().unwrap().push(swept);
                        responder.respond(serde_json::json!({"outcome": "injected"}))
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });

        let state = Arc::new(RwLock::new(SessionState::new(
            Self::CONN.to_string(),
            AgentType::ClaudeCode,
            None,
            "win".to_string(),
            None,
        )));
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let shell = ConnectionShell::new(Self::CONN, cmd_rx);
        let loop_state = Arc::clone(&state);
        let injection = DelegationInjection {
            questions: Arc::clone(&asks)
                as Arc<dyn crate::acp::question::SessionQuestionAccess>,
            plan_approvals: Arc::clone(&asks)
                as Arc<dyn crate::acp::plan_approval::SessionPlanApprovalAccess>,
            ..test_delegation_injection(
                Arc::new(TestAllAgentsAvailable) as Arc<dyn AgentAvailabilityLookup>
            )
        };
        let client = tokio::spawn(async move {
            let _ = Client
                .builder()
                .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                    let raw = cx
                        .send_request_to(
                            Agent,
                            UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                        )
                        .block_task()
                        .await?;
                    let response: NewSessionResponse = serde_json::from_value(raw)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    let mut session = AgentSession::attach(&cx, response)?;
                    let perms = PendingPermissions::default();
                    let stderr_tail = Arc::new(StderrTail::new());
                    run_conversation_loop(
                        &mut session,
                        Self::CONN,
                        &EventEmitter::Noop,
                        &loop_state,
                        AgentType::ClaudeCode,
                        &perms,
                        &shell,
                        Arc::new(TerminalRuntime::with_base_env(BTreeMap::new())),
                        "/tmp",
                        false,
                        &[],
                        Some(&injection),
                        &stderr_tail,
                    )
                    .await?;
                    Ok(())
                })
                .await;
        });

        Self {
            state,
            asks,
            cmd_tx,
            events,
            respond,
            sweeps_at_steer,
            client,
            agent,
        }
    }

    /// Admit a prompt the way `send_prompt_inner` does, hand it over, and
    /// wait until its turn is open.
    async fn open_turn(&mut self, text: &str) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the loop is running");
        self.until("the turn opening", |e| {
            matches!(
                e,
                AcpEvent::StatusChanged {
                    status: ConnectionStatus::Prompting
                }
            )
        })
        .await;
    }

    async fn steer(&self, text: &str) -> Result<SteerOutcome, AcpError> {
        let (reply, outcome) = oneshot::channel();
        let admitted_turns_completed = self.state.read().await.turns_completed;
        self.cmd_tx
            .send(ConnectionCommand::Steer {
                note_id: "note".to_string(),
                admitted_turns_completed,
                recorded: oneshot::channel().1,
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                expect_turns_completed: None,
                extension_frames: Vec::new(),
                reply,
            })
            .await
            .expect("the loop is running");
        outcome.await.expect("the loop answers")
    }

    /// How many times this connection's parked questions were swept.
    fn question_sweeps(&self) -> usize {
        self.asks
            .questions
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == Self::CONN)
            .count()
    }

    /// Wait — bounded — until `count` question sweeps have run. The turn
    /// end's sweep follows `TurnComplete`, so seeing that event does not
    /// yet mean the sweep ran.
    async fn until_question_sweeps(&self, count: usize) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.question_sweeps() < count {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {count} question sweeps; saw {}",
                self.question_sweeps()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    async fn until(&mut self, what: &str, matches: impl Fn(&AcpEvent) -> bool) {
        let deadline = std::time::Duration::from_secs(10);
        loop {
            let envelope = tokio::time::timeout(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .expect("event stream");
            if matches(&envelope.payload) {
                return;
            }
        }
    }

    async fn shutdown(self) {
        let _ = self.cmd_tx.send(ConnectionCommand::Disconnect).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.client).await;
        self.agent.abort();
    }
}

/// `run_conversation_loop` for an agent that answers every prompt with one
/// `agent_message_chunk` and the `end_turn` response, written back to back.
struct ReplyLoop {
    state: Arc<RwLock<SessionState>>,
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    /// The text the agent answers the next prompt with.
    reply: Arc<std::sync::Mutex<String>>,
    client: tokio::task::JoinHandle<()>,
    agent: tokio::task::JoinHandle<()>,
}

impl ReplyLoop {
    async fn start() -> Self {
        use agent_client_protocol::schema::v1::PromptResponse;

        let reply = Arc::new(std::sync::Mutex::new(String::from("ok")));
        let agent_reply = Arc::clone(&reply);
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let agent = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async |_req: NewSessionRequest,
                           responder: Responder<NewSessionResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder.respond(NewSessionResponse::new(SessionId::new("s1")))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx: ConnectionTo<Client>| {
                        let text = agent_reply.lock().unwrap().clone();
                        cx.send_notification(UntypedMessage::new(
                            "session/update",
                            serde_json::json!({
                                "sessionId": req.session_id.0.to_string(),
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": {"type": "text", "text": text},
                                },
                            }),
                        )?)?;
                        responder.respond(PromptResponse::new(StopReason::EndTurn))
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });

        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-reply".to_string(),
            AgentType::Gemini,
            None,
            "win".to_string(),
            None,
        )));
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let shell = ConnectionShell::new("conn-reply", cmd_rx);
        let loop_state = Arc::clone(&state);
        let client = tokio::spawn(async move {
            let _ = Client
                .builder()
                .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                    let raw = cx
                        .send_request_to(
                            Agent,
                            UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                        )
                        .block_task()
                        .await?;
                    let response: NewSessionResponse = serde_json::from_value(raw)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    let mut session = AgentSession::attach(&cx, response)?;
                    let perms = PendingPermissions::default();
                    let stderr_tail = Arc::new(StderrTail::new());
                    run_conversation_loop(
                        &mut session,
                        "conn-reply",
                        &EventEmitter::Noop,
                        &loop_state,
                        AgentType::Gemini,
                        &perms,
                        &shell,
                        Arc::new(TerminalRuntime::with_base_env(BTreeMap::new())),
                        "/tmp",
                        false,
                        &[],
                        None,
                        &stderr_tail,
                    )
                    .await?;
                    Ok(())
                })
                .await;
        });

        Self {
            state,
            cmd_tx,
            events,
            reply,
            client,
            agent,
        }
    }

    /// Prompt with `text`, the agent answering `reply`, and return every
    /// event of the turn through its `TurnComplete`.
    async fn turn(&mut self, text: &str, reply: &str) -> Vec<AcpEvent> {
        *self.reply.lock().unwrap() = reply.to_string();
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the loop is running");
        let mut seen = Vec::new();
        loop {
            let envelope =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("the turn ends")
                    .expect("event stream");
            let done = matches!(envelope.payload, AcpEvent::TurnComplete { .. });
            seen.push(envelope.payload.clone());
            if done {
                return seen;
            }
        }
    }

    async fn shutdown(self) {
        drop(self.cmd_tx);
        self.client.abort();
        self.agent.abort();
    }
}

/// How the agent behind [`ForkTransition`] answers `session/close`.
#[derive(Clone, Copy)]
enum CloseAnswer {
    Closed,
    Refused,
    /// Never: the request stays open for the rest of the test.
    Unanswered,
}

/// One fork, the way `run_connection` drives it: `run_conversation_loop`
/// on `parent` until the fork, then `handle_fork_or_exit` on to the
/// session the agent forks to. The agent records every `session/close`,
/// and every `session/fork` and `session/resume` as it arrived.
struct ForkTransition {
    state: Arc<RwLock<SessionState>>,
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    closes: Arc<std::sync::Mutex<Vec<String>>>,
    close_seen: Arc<tokio::sync::Notify>,
    forks: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    resumes: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    /// The `Unanswered` closes' responders, kept alive so the requests
    /// stay open.
    _unanswered: Arc<
        std::sync::Mutex<
            Vec<Responder<agent_client_protocol::schema::v1::CloseSessionResponse>>,
        >,
    >,
    client: tokio::task::JoinHandle<()>,
    agent: tokio::task::JoinHandle<()>,
}

impl ForkTransition {
    async fn start(fork_id: &'static str, supports_close: bool, answer: CloseAnswer) -> Self {
        Self::start_with(
            AgentType::Codex,
            Vec::new(),
            fork_id,
            supports_close,
            answer,
        )
        .await
    }

    /// As [`ForkTransition::start`], for `agent_type` on a connection
    /// opened with `mcp_servers`.
    async fn start_with(
        agent_type: AgentType,
        mcp_servers: Vec<McpServer>,
        fork_id: &'static str,
        supports_close: bool,
        answer: CloseAnswer,
    ) -> Self {
        use agent_client_protocol::schema::v1::{
            CloseSessionResponse, ForkSessionRequest, ForkSessionResponse, PromptResponse,
        };

        let forks = Arc::new(std::sync::Mutex::new(Vec::new()));
        let resumes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let agent_forks = Arc::clone(&forks);
        let agent_resumes = Arc::clone(&resumes);
        let closes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let close_seen = Arc::new(tokio::sync::Notify::new());
        let unanswered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let agent_closes = Arc::clone(&closes);
        let agent_close_seen = Arc::clone(&close_seen);
        let agent_unanswered = Arc::clone(&unanswered);
        let agent = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async |_req: NewSessionRequest,
                           responder: Responder<NewSessionResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder.respond(NewSessionResponse::new(SessionId::new("parent")))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: ForkSessionRequest,
                                responder: Responder<ForkSessionResponse>,
                                _cx: ConnectionTo<Client>| {
                        // The first fork answers `fork_id`, a later one
                        // `<fork_id>-<n>`, so a fork of a fork moves on.
                        let n = {
                            let mut forks = agent_forks.lock().unwrap();
                            forks.push(serde_json::to_value(&req).expect("serializes"));
                            forks.len()
                        };
                        let id = if n == 1 {
                            fork_id.to_string()
                        } else {
                            format!("{fork_id}-{n}")
                        };
                        responder.respond(ForkSessionResponse::new(SessionId::new(id)))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: ResumeSessionRequest,
                                responder: Responder<ResumeSessionResponse>,
                                _cx: ConnectionTo<Client>| {
                        agent_resumes
                            .lock()
                            .unwrap()
                            .push(serde_json::to_value(&req).expect("serializes"));
                        responder.respond(ResumeSessionResponse::new())
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: CloseSessionRequest,
                                responder: Responder<CloseSessionResponse>,
                                _cx: ConnectionTo<Client>| {
                        agent_closes
                            .lock()
                            .unwrap()
                            .push(req.session_id.0.to_string());
                        agent_close_seen.notify_one();
                        match answer {
                            CloseAnswer::Closed => {
                                responder.respond(CloseSessionResponse::new())
                            }
                            CloseAnswer::Refused => responder.respond_with_error(
                                agent_client_protocol::util::internal_error("not closing"),
                            ),
                            CloseAnswer::Unanswered => {
                                agent_unanswered.lock().unwrap().push(responder);
                                Ok(())
                            }
                        }
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async |_req: PromptRequest,
                           responder: Responder<PromptResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder.respond(PromptResponse::new(StopReason::EndTurn))
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });

        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-fork".to_string(),
            agent_type,
            None,
            "win".to_string(),
            None,
        )));
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let shell = ConnectionShell::new("conn-fork", cmd_rx);
        let loop_state = Arc::clone(&state);
        let client = tokio::spawn(async move {
            let _ = Client
                .builder()
                .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                    let raw = cx
                        .send_request_to(
                            Agent,
                            UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                        )
                        .block_task()
                        .await?;
                    let response: NewSessionResponse = serde_json::from_value(raw)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    let mut session = AgentSession::attach(&cx, response)?;
                    let perms = PendingPermissions::default();
                    let stderr_tail = Arc::new(StderrTail::new());
                    let terminals = Arc::new(TerminalRuntime::with_base_env(BTreeMap::new()));
                    let loop_result = run_conversation_loop(
                        &mut session,
                        "conn-fork",
                        &EventEmitter::Noop,
                        &loop_state,
                        agent_type,
                        &perms,
                        &shell,
                        Arc::clone(&terminals),
                        "/tmp",
                        true,
                        &mcp_servers,
                        None,
                        &stderr_tail,
                    )
                    .await;
                    drop(session);
                    handle_fork_or_exit(
                        loop_result,
                        "conn-fork",
                        &EventEmitter::Noop,
                        &loop_state,
                        agent_type,
                        &perms,
                        &shell,
                        terminals,
                        Path::new("/tmp"),
                        "/tmp",
                        true,
                        supports_close,
                        &mcp_servers,
                        None,
                        &stderr_tail,
                    )
                    .await
                })
                .await;
        });

        Self {
            state,
            cmd_tx,
            events,
            closes,
            close_seen,
            forks,
            resumes,
            _unanswered: unanswered,
            client,
            agent,
        }
    }

    /// Fork the session the loop is on; returns the reply's `(forked,
    /// original)` session ids.
    async fn fork(&self) -> (String, String) {
        let (reply, answer) = oneshot::channel();
        self.cmd_tx
            .send(ConnectionCommand::Fork {
                fork_point: None,
                extensions: Default::default(),
                reply,
            })
            .await
            .expect("the loop is running");
        let forked = answer
            .await
            .expect("the loop answers")
            .expect("the fork succeeds");
        (forked.forked_session_id, forked.original_session_id)
    }

    /// The first event that matches, waiting for it if need be.
    async fn until(&mut self, what: &str, matches: impl Fn(&AcpEvent) -> bool) -> AcpEvent {
        loop {
            let envelope =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await
                    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                    .expect("event stream");
            if matches(&envelope.payload) {
                return envelope.payload.clone();
            }
        }
    }

    /// Prompt the session the loop is on and wait out the turn; returns
    /// the session it ran on and its stop reason. The agent answers every
    /// prompt with `end_turn` and nothing else, which codeg reports as
    /// `empty` — what counts is that the answer arrives.
    async fn prompt_to_end(&mut self) -> (String, String) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text {
                    text: "go on".into(),
                }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the loop is running");
        match self
            .until("the turn's end", |e| {
                matches!(e, AcpEvent::TurnComplete { .. })
            })
            .await
        {
            AcpEvent::TurnComplete {
                session_id,
                stop_reason,
                ..
            } => (session_id, stop_reason),
            _ => unreachable!(),
        }
    }

    /// Wait until the agent has been asked to close a session.
    async fn close_requested(&self) {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.close_seen.notified(),
        )
        .await
        .expect("timed out waiting for a session/close");
    }

    /// End the loop, then the agent; returns every session the agent was
    /// asked to close while the connection lasted.
    async fn shutdown(self) -> Vec<String> {
        let _ = self.cmd_tx.send(ConnectionCommand::Disconnect).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.client).await;
        self.agent.abort();
        let closes = self.closes.lock().unwrap().clone();
        closes
    }
}

/// What [`ForkTransition::prompt_to_end`] returns for a turn the agent
/// answered on `session`.
fn answered(session: &str) -> (String, String) {
    (session.to_string(), "empty".to_string())
}

fn fork_test_servers() -> Vec<McpServer> {
    vec![McpServer::Stdio(McpServerStdio::new(
        "codeg-mcp",
        "/bin/codeg-mcp",
    ))]
}

// ── A custom agent's history and the idle loop (#903) ───────────────────
//
// A custom agent has no store of its own for codeg to parse later: its
// history IS the ACP transcript this connection writes as frames go by.
// Work the agent does between prompts — the follow-up to a background job,
// the late completion of a call an earlier turn started — reaches codeg on
// the IDLE loop with no `session/prompt` around it. Driven over the real
// runtime with the scripted-agent plumbing of the Grok loop tests above.

/// The custom agent these loop tests drive. Deliberately unregistered:
/// nothing on the recording path looks the id up.
const IDLE_PROBE_AGENT: &str = "idle-probe";

fn custom_update(update: serde_json::Value) -> GrokFrame {
    (
        "session/update",
        serde_json::json!({"sessionId": "s1", "update": update}),
    )
}

fn custom_text(text: &str) -> GrokFrame {
    custom_update(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text},
    }))
}

/// One line per turn, for assertions that read like the conversation.
fn turn_shape(turns: &[crate::models::message::MessageTurn]) -> Vec<String> {
    use crate::models::message::ContentBlock as Block;
    turns
        .iter()
        .map(|turn| {
            let blocks: Vec<String> = turn
                .blocks
                .iter()
                .map(|block| match block {
                    Block::Text { text } => format!("text {text:?}"),
                    Block::ToolUse {
                        tool_use_id,
                        tool_name,
                        ..
                    } => format!("call {} {tool_name}", tool_use_id.as_deref().unwrap_or("?")),
                    Block::ToolResult {
                        tool_use_id,
                        output_preview,
                        ..
                    } => format!(
                        "result {} {:?}",
                        tool_use_id.as_deref().unwrap_or("?"),
                        output_preview.as_deref().unwrap_or("")
                    ),
                    other => format!("{other:?}"),
                })
                .collect();
            format!("{:?}: {}", turn.role, blocks.join(" | "))
        })
        .collect()
}

/// `run_conversation_loop` for a custom agent. Each prompt streams the next
/// turn of the script, then holds its response until the test releases it,
/// so every frame of a prompted turn is read INSIDE that turn. Frames handed
/// to [`CustomLoop::agent_sends`] go out at once, outside any prompt.
struct CustomLoop {
    state: Arc<RwLock<SessionState>>,
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    /// Every event the loop emitted so far, in order.
    seen: Vec<AcpEvent>,
    unprompted: tokio::sync::mpsc::UnboundedSender<Vec<GrokFrame>>,
    respond: Arc<tokio::sync::Notify>,
    /// What the agent answers the next `_session/steering` requests with,
    /// in order; `injected` once these run out.
    steer_outcomes: Arc<std::sync::Mutex<VecDeque<serde_json::Value>>>,
    client: tokio::task::JoinHandle<()>,
    agent: tokio::task::JoinHandle<()>,
}

impl CustomLoop {
    async fn start(turns: Vec<Vec<GrokFrame>>) -> Self {
        let agent_type = AgentType::custom(IDLE_PROBE_AGENT).expect("a valid custom id");
        Self::start_for(agent_type, turns).await
    }

    async fn start_for(agent_type: AgentType, turns: Vec<Vec<GrokFrame>>) -> Self {
        Self::start_with_usages(agent_type, turns, Vec::new()).await
    }

    async fn start_with_usages(
        agent_type: AgentType,
        turns: Vec<Vec<GrokFrame>>,
        usages: Vec<Option<agent_client_protocol::schema::v1::Usage>>,
    ) -> Self {
        let responses = usages
            .into_iter()
            .map(|usage| {
                let mut response = agent_client_protocol::schema::v1::PromptResponse::new(
                    StopReason::EndTurn,
                );
                response.usage = usage;
                response
            })
            .collect();
        Self::start_with_responses(agent_type, turns, responses).await
    }

    /// Each prompt is answered with the next of `responses`, or with a bare
    /// `end_turn` once they run out.
    async fn start_with_responses(
        agent_type: AgentType,
        turns: Vec<Vec<GrokFrame>>,
        responses: Vec<agent_client_protocol::schema::v1::PromptResponse>,
    ) -> Self {
        Self::start_with_results(agent_type, turns, responses.into_iter().map(Ok).collect()).await
    }

    async fn start_with_results(
        agent_type: AgentType,
        turns: Vec<Vec<GrokFrame>>,
        responses: Vec<Result<agent_client_protocol::schema::v1::PromptResponse, agent_client_protocol::Error>>,
    ) -> Self {
        use agent_client_protocol::schema::v1::PromptResponse;
        let turns = Arc::new(std::sync::Mutex::new(VecDeque::from(turns)));
        let responses = Arc::new(std::sync::Mutex::new(VecDeque::from(responses)));
        let respond = Arc::new(tokio::sync::Notify::new());
        let agent_respond = Arc::clone(&respond);
        let steer_outcomes = Arc::new(std::sync::Mutex::new(VecDeque::new()));
        let agent_steer_outcomes = Arc::clone(&steer_outcomes);
        let (unprompted, mut unprompted_rx) =
            tokio::sync::mpsc::unbounded_channel::<Vec<GrokFrame>>();
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();

        let agent = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async |_req: NewSessionRequest,
                           responder: Responder<NewSessionResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder.respond(NewSessionResponse::new(SessionId::new("s1")))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx: ConnectionTo<Client>| {
                        if let Some(id) = req.meta.as_ref().and_then(|m| m.get("cognition.ai/clientMessageId")) {
                            for block in &req.prompt {
                                let echo = custom_update(serde_json::json!({
                                    "sessionUpdate": "user_message_chunk", "content": block,
                                    "_meta": { "cognition.ai/clientMessageId": id },
                                }));
                                send_grok_frames(&cx, &[echo])?;
                            }
                        }
                        let frames = turns.lock().unwrap().pop_front().unwrap_or_default();
                        let response = responses
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or_else(|| Ok(PromptResponse::new(StopReason::EndTurn)));
                        let response = match response {
                            Ok(response) => response,
                            Err(error) => return responder.respond_with_error(error),
                        };
                        send_grok_frames(&cx, &frames)?;
                        let respond = Arc::clone(&agent_respond);
                        // Off the handler, so a held response doesn't hold
                        // up the agent's other incoming messages.
                        tokio::spawn(async move {
                            respond.notified().await;
                            responder.respond(response)
                        });
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |_req: TestSteeringRequest,
                                responder: Responder<serde_json::Value>,
                                _cx: ConnectionTo<Client>| {
                        let outcome = agent_steer_outcomes
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or_else(|| serde_json::json!({"outcome": "injected"}));
                        responder.respond(outcome)
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async move |cx: ConnectionTo<Client>| {
                    while let Some(frames) = unprompted_rx.recv().await {
                        send_grok_frames(&cx, &frames)?;
                    }
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });

        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-custom".to_string(),
            agent_type,
            None,
            "win".to_string(),
            None,
        )));
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let shell = ConnectionShell::new("conn-custom", cmd_rx);
        let loop_state = Arc::clone(&state);
        // One queue for the loop and for the permission requests the agent
        // sends (`PERMISSION_REQUEST_FRAME`), which the production handler
        // parks there.
        let perms = PendingPermissions::default();
        let loop_perms = Arc::clone(&perms);
        let permission_state = Arc::clone(&state);
        let client = tokio::spawn(async move {
            let _ = Client
                .builder()
                .on_receive_request(
                    async move |req: RequestPermissionRequest,
                                responder: Responder<RequestPermissionResponse>,
                                cx: ConnectionTo<Agent>| {
                        handle_permission_request(
                            &cx,
                            &permission_state,
                            &EventEmitter::Noop,
                            &perms,
                            "/tmp",
                            agent_type,
                            req,
                            responder,
                        )
                        .await;
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                    let raw = cx
                        .send_request_to(
                            Agent,
                            UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                        )
                        .block_task()
                        .await?;
                    let response: NewSessionResponse = serde_json::from_value(raw)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    let mut session = AgentSession::attach(&cx, response)?;
                    let perms = loop_perms;
                    let stderr_tail = Arc::new(StderrTail::new());
                    run_conversation_loop(
                        &mut session,
                        "conn-custom",
                        &EventEmitter::Noop,
                        &loop_state,
                        agent_type,
                        &perms,
                        &shell,
                        Arc::new(TerminalRuntime::with_base_env(BTreeMap::new())),
                        "/tmp",
                        false,
                        &[],
                        None,
                        &stderr_tail,
                    )
                    .await?;
                    Ok(())
                })
                .await;
        });

        Self {
            state,
            cmd_tx,
            events,
            seen: Vec::new(),
            unprompted,
            respond,
            steer_outcomes,
            client,
            agent,
        }
    }

    /// Have the agent send `frames` now, outside any prompt.
    fn agent_sends(&self, frames: Vec<GrokFrame>) {
        self.unprompted.send(frames).expect("the agent is running");
    }

    /// Run one prompted turn to its end: admit the prompt the way
    /// `send_prompt_inner` does, wait until `last_text` has been read
    /// inside the turn, then release the response and wait for the end.
    async fn run_turn(&mut self, prompt: &str, last_text: &str) {
        self.open_turn(prompt, last_text).await;
        self.close_turn().await;
    }

    /// The first half of [`Self::run_turn`]: the turn stays open.
    async fn open_turn(&mut self, prompt: &str, last_text: &str) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text {
                    text: prompt.into(),
                }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the loop is running");
        self.until_text(last_text).await;
    }

    /// The second half of [`Self::run_turn`].
    async fn close_turn(&mut self) {
        self.respond.notify_one();
        self.until("the turn end", |e| {
            matches!(e, AcpEvent::TurnComplete { .. })
        })
        .await;
    }

    async fn until_text(&mut self, text: &str) -> usize {
        self.until(
            "the reply",
            |e| matches!(e, AcpEvent::ContentDelta { text: delta, .. } if delta == text),
        )
        .await
    }

    /// Steer the running turn the way `submit_feedback_native` does.
    async fn steer(&self, text: &str) -> Result<SteerOutcome, AcpError> {
        self.steer_turn(text, None).await
    }

    /// [`Self::steer`], aimed at the turn `expect` names.
    async fn steer_turn(
        &self,
        text: &str,
        expect: Option<u64>,
    ) -> Result<SteerOutcome, AcpError> {
        let (reply, outcome) = oneshot::channel();
        let admitted_turns_completed = self.state.read().await.turns_completed;
        self.cmd_tx
            .send(ConnectionCommand::Steer {
                note_id: "note".to_string(),
                admitted_turns_completed,
                recorded: oneshot::channel().1,
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                expect_turns_completed: expect,
                extension_frames: Vec::new(),
                reply,
            })
            .await
            .expect("the loop is running");
        outcome.await.expect("the loop answers")
    }

    /// Record events until one matches, and return its index in `seen`.
    async fn until(&mut self, what: &str, matches: impl Fn(&AcpEvent) -> bool) -> usize {
        let deadline = std::time::Duration::from_secs(10);
        loop {
            let envelope = tokio::time::timeout(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for {what}; saw {:#?}", self.seen)
                })
                .expect("event stream");
            self.seen.push(envelope.payload.clone());
            if matches(&envelope.payload) {
                return self.seen.len() - 1;
            }
        }
    }

    /// Wait until a [`grok_barrier`] the agent sent has been through the
    /// loop — and with it every frame sent before it.
    async fn until_barrier(&mut self) -> usize {
        self.until("the agent's barrier", |e| {
            matches!(e, AcpEvent::AvailableCommands { .. })
        })
        .await
    }

    async fn shutdown(self) {
        let _ = self.cmd_tx.send(ConnectionCommand::Disconnect).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.client).await;
        self.agent.abort();
    }
}

fn prompt_command(text: &str) -> ConnectionCommand {
    ConnectionCommand::Prompt {
        blocks: vec![PromptInputBlock::Text { text: text.into() }],
        user_message: None,
        internal_suffix: Vec::new(),
        reply_token: None,
        receipt: None,
        extension_frames: Vec::new(),
        origin: None,
    }
}

/// Wait until everything the probe session recorded is on disk, then
/// rebuild its history the way a reopened conversation does.
///
/// Everything goes through the one writer thread, which takes its queue in
/// order and writes a turn end before the next job, so a turn end queued
/// after the session's records lands only once they have. Waiting for that
/// one with room for a stalled CI runner — the loop's own wait on its turn
/// end gives up after 2s — is what lets the read see the whole file.
async fn recorded_custom_turns() -> Vec<crate::models::message::MessageTurn> {
    use crate::parsers::AgentParser as _;

    let root = crate::paths::codeg_acp_transcripts_root();
    let barrier = crate::acp_transcript::record_entry_in(
        &root,
        IDLE_PROBE_AGENT,
        "writer-barrier",
        crate::acp_transcript::EntryKind::TurnEnd,
        serde_json::json!({"stopReason": "end_turn"}),
    );
    tokio::time::timeout(std::time::Duration::from_secs(30), barrier)
        .await
        .expect("the transcript writer kept up")
        .expect("the barrier record landed");

    crate::parsers::acp_native::AcpNativeParser::new_in(
        AgentType::custom(IDLE_PROBE_AGENT).expect("a valid custom id"),
        root,
    )
    .get_conversation("s1")
    .expect("the session has a transcript")
    .turns
}

/// Answers every question with its first option the moment it is asked.
struct AnswersFirstOption;

#[async_trait::async_trait]
impl crate::acp::question::SessionQuestionAccess for AnswersFirstOption {
    async fn register_question(
        &self,
        _parent_connection_id: &str,
        questions: Vec<crate::acp::question::QuestionSpec>,
    ) -> Option<crate::acp::question::RegisteredQuestion> {
        let (tx, rx) = oneshot::channel();
        let answers = questions
            .iter()
            .map(|q| crate::acp::question::QuestionAnsweredItem {
                question: q.question.clone(),
                header: q.header.clone(),
                multi_select: q.multi_select,
                selected: q.options.iter().take(1).map(|o| o.label.clone()).collect(),
            })
            .collect();
        let _ = tx.send(crate::acp::question::QuestionOutcome {
            answers,
            declined: false,
        });
        Some(crate::acp::question::RegisteredQuestion {
            question_id: "q-1".to_string(),
            answer_rx: rx,
        })
    }

    async fn cancel_question(&self, _parent_connection_id: &str, _question_id: &str) {}

    async fn cancel_questions_by_parent(&self, _parent_connection_id: &str) {}
}

/// Drive one form `elicitation/create` from `agent_type` through
/// `handle_elicitation_request`, answered by [`AnswersFirstOption`]: the
/// reply the agent got, the events codeg recorded on the way, and the
/// session state they were recorded in.
async fn answer_form_elicitation(
    agent_type: AgentType,
    form: serde_json::Value,
) -> (serde_json::Value, Vec<AcpEvent>, Arc<RwLock<SessionState>>) {
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    )));
    let ask_config = crate::acp::question::QuestionRuntimeConfig::new();
    ask_config
        .set(crate::acp::question::QuestionConfig { enabled: true })
        .await;
    let access: Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )> = Some((Arc::new(AnswersFirstOption), ask_config));

    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async move |cx: ConnectionTo<Client>| {
            cx.send_request_to(Client, CodexElicitationRequest(form))
                .block_task()
                .await
        },
    ));
    let client = tokio::spawn({
        let state = Arc::clone(&state);
        let perms = PendingPermissions::default();
        Client
            .builder()
            .on_receive_request(
                async move |req: CodexElicitationRequest,
                            responder: Responder<serde_json::Value>,
                            cx: ConnectionTo<Agent>| {
                    handle_elicitation_request(
                        &cx,
                        &access,
                        &perms,
                        &state,
                        &EventEmitter::Noop,
                        "conn-test",
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                },
                on_receive_request!(),
            )
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
    });

    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the answered elicitation is replied to")
        .expect("agent task")
        .expect("a response, not an error");
    client.abort();
    let events = state
        .read()
        .await
        .in_process_events_after(0)
        .map(|events| events.iter().map(|e| e.payload.clone()).collect())
        .unwrap_or_default();
    (reply, events, state)
}
