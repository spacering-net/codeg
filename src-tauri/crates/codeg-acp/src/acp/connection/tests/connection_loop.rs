//! Tests that drive `run_connection` / `run_conversation_loop` as a whole.

use super::*;

// ── ConnectionCleanupGuard ──────────────────────────────────────────────
//
// The driver thread drops its guard after `block_on` returns, i.e. outside
// any runtime context. With the map locked at that moment the guard has to
// defer the removal to a task; doing that via `tokio::spawn` panicked
// ("there is no reactor running") and leaked the entry.

/// The exact production failure: map lock held elsewhere, guard dropped on
/// a thread that never entered the runtime. The drop must not panic, and
/// the entry must be gone once the lock is released.
#[test]
fn cleanup_guard_dropped_outside_runtime_while_map_locked_removes_entry() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let connections = Arc::new(tokio::sync::Mutex::new(HashMap::from([
        ("conn".to_string(), ()),
        ("other".to_string(), ()),
    ])));
    let held = Arc::clone(&connections)
        .try_lock_owned()
        .expect("lock is free");
    let guard = ConnectionCleanupGuard {
        connections: Arc::clone(&connections),
        connection_id: "conn".to_string(),
        runtime: rt.handle().clone(),
    };

    std::thread::spawn(move || drop(guard))
        .join()
        .expect("dropping the guard outside the runtime must not panic");
    assert!(
        held.contains_key("conn"),
        "removal must wait for the lock, not race it"
    );
    drop(held);

    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while connections.lock().await.contains_key("conn") {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("deferred removal never ran");
    });
    assert!(connections.blocking_lock().contains_key("other"));
}

/// Uncontended lock: the entry is removed synchronously, before `drop`
/// returns, wherever the guard drops.
#[test]
fn cleanup_guard_removes_entry_synchronously_when_map_unlocked() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let connections = Arc::new(tokio::sync::Mutex::new(HashMap::from([(
        "conn".to_string(),
        (),
    )])));
    drop(ConnectionCleanupGuard {
        connections: Arc::clone(&connections),
        connection_id: "conn".to_string(),
        runtime: rt.handle().clone(),
    });
    assert!(connections.blocking_lock().is_empty());
}

// --- live ACP session title (`session_info_update.title`) --------------

/// Drive one `session_info_update` carrying `title` through
/// `emit_conversation_update`.
async fn drive_session_info_title(state: &Arc<RwLock<SessionState>>, title: &str) {
    drive_session_info_title_from(state, AgentType::CodeBuddy, title).await;
}

/// A changed title emits; the SAME title arriving again does not. CodeBuddy
/// (`sendPendingTitleUpdate`) resends its 80-code-unit fallback after every
/// completed prompt with no last-sent guard of its own, and that string
/// differs from the 100-char title our own parser derives from the same
/// first message — so without this skip the sidebar name would flip on
/// every turn (live write, then session-file parse, repeat).
#[tokio::test]
async fn session_info_title_emits_once_and_skips_an_identical_repeat() {
    let state = title_test_state(Some(7));

    drive_session_info_title(&state, "Fix the login flow").await;
    drive_session_info_title(&state, "Fix the login flow").await;
    drive_session_info_title(&state, "  Fix the login flow  ").await; // same after trim
    drive_session_info_title(&state, "Fix the signup flow").await;

    assert_eq!(
        emitted_native_titles(&state).await,
        vec![
            "Fix the login flow".to_string(),
            "Fix the signup flow".to_string()
        ],
        "only a CHANGED title may reach the lifecycle worker"
    );
}

/// A title published before the first prompt binds the row has nowhere to
/// land, so it is dropped — and deliberately NOT remembered, so the resend
/// that follows `ConversationLinked` is still accepted. Guards the
/// `conversation_id.is_some()` half of the skip: a stale cache here would
/// leave the row "Untitled" for the rest of the connection.
#[tokio::test]
async fn session_info_title_dropped_while_unbound_is_accepted_after_link() {
    let state = title_test_state(None);

    drive_session_info_title(&state, "Fix the login flow").await;
    assert!(
        emitted_native_titles(&state).await.is_empty(),
        "no row to write to yet"
    );
    assert!(
        state.read().await.last_native_title.is_none(),
        "a dropped title must not poison the skip-cache"
    );

    state.write().await.apply_event(&AcpEvent::ConversationLinked {
        conversation_id: 7,
        folder_id: 1,
        parent_conversation_id: None,
        parent_tool_use_id: None,
    });

    drive_session_info_title(&state, "Fix the login flow").await;
    assert_eq!(
        emitted_native_titles(&state).await,
        vec!["Fix the login flow".to_string()],
        "the same title must be accepted once the row exists"
    );
}

/// The family lookup must never touch the identity the rest of the app
/// keys on: a custom agent stays `Custom(id)` everywhere it matters.
#[test]
fn the_family_never_rewrites_the_agent_identity() {
    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
        NpxSpec,
    };
    let _guard = hydrate_test_guard();
    let def = CustomAgentDef {
        registry_id: "my-deepseek".to_string(),
        name: "My DeepSeek".to_string(),
        description: String::new(),
        version: String::new(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: "deepseek-acp@0.15.0".to_string(),
                cmd: Some("deepseek-acp".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        icon_url: None,
        skills_shared_store: false,
        skills_dir: None,
        source: Default::default(),
        version_probe: None,
        supports_mcp: true,
        client_capabilities: Default::default(),
    };
    assert!(hydrate(&[def]).is_empty());
    // A CLI that still speaks ACP (codex-acp is driven natively now, so the
    // family table leaves a custom codex-acp `Custom`).
    let agent = AgentType::Custom("my-deepseek");
    assert_eq!(
        crate::acp::agent_family::builtin_family(agent),
        AgentType::DeepSeek
    );
    assert_eq!(
        crate::acp::dialect::dialect_for(agent).name(),
        std::any::type_name::<crate::acp::dialect::deepseek::DeepSeek>()
    );
    // …and the identity is what the metadata still reports.
    assert_eq!(registry::get_agent_meta(agent).agent_type, agent);
    assert!(agent.is_custom());
    assert_eq!(agent.custom_id(), Some("my-deepseek"));
    hydrate(&[]);
}

#[test]
fn strict_fs_policy_is_only_a_boundary_once_the_terminal_is_withheld() {
    // Pins the condition behind the connect-time warning: `strict` gates
    // reads, but that gate is walkable through a shell for as long as codeg
    // serves one. The two knobs are orthogonal — this asserts the predicate
    // pair the warning keys off, so the warning can't silently stop firing.
    let strict = FsAccessPolicy::strict(Path::new("/workspace"));
    assert!(strict.confines_reads());
    assert!(HostToolsPolicy::Default.hosts_channels());
    assert!(!HostToolsPolicy::Agent.hosts_channels());

    // The default policy leaves reads open, so there is no false promise to
    // warn about — only writes are rooted.
    let permissive =
        FsAccessPolicy::permissive(Path::new("/workspace"), AgentType::Grok, &BTreeMap::new());
    assert!(!permissive.confines_reads());
}

/// A connection let go while its agent has not answered Initialize stops
/// there. The `Disconnect` command goes unread until the conversation loop
/// starts and Initialize waits up to 60 s, so it used to sit that wait out
/// — with the agent process kept running for nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_handshake_stops_waiting_for_initialize() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(
        agent_end,
        HandshakeScript {
            stall_initialize: true,
            ..Default::default()
        },
    );
    let run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");

    run.handshake.cancel();

    let (ended, emitted) = run.ended().await;
    assert!(ended.is_ok(), "being let go is not a failure: {ended:?}");
    assert!(
        !emitted.iter().any(|e| matches!(e, AcpEvent::Error { .. })),
        "{emitted:#?}"
    );
    agent.closed().await;
}

/// The same once Initialize is answered and the agent is opening the
/// session — the longer wait for an agent that starts its CLI and its MCP
/// servers there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_handshake_stops_waiting_for_the_session() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(agent_end, HandshakeScript::default());
    let run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");

    run.handshake.cancel();

    let (ended, emitted) = run.ended().await;
    assert!(ended.is_ok(), "being let go is not a failure: {ended:?}");
    assert!(
        !emitted
            .iter()
            .any(|e| matches!(e, AcpEvent::SessionStarted { .. } | AcpEvent::Error { .. })),
        "{emitted:#?}"
    );
    agent.closed().await;
}

/// Why the handshake has a signal of its own rather than reading the
/// command channel: a prompt sent before the session is up waits in that
/// channel, and has to reach the agent once the session is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_sent_during_the_handshake_reaches_the_agent() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(agent_end, HandshakeScript::default());
    let mut run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");

    run.prompt("hello").await;
    agent.open_session.notify_one();

    assert_eq!(agent.next_request().await, "session/prompt: hello");
    // The agent reports the prompt before it answers, so let the answer
    // reach codeg before letting go (see `HandshakeAgent::closed`).
    run.turn_completed().await;
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    agent.closed().await;
}

/// What the loop says of a turn is the transcript the clients render: the
/// turns it runs, the agent's words in them, and the end it reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_loop_s_turns_are_the_transcript_s() {
    use codeg_protocol::agent::{ItemBody, StopReason};

    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let script = HandshakeScript {
        reply: Some("Hello.".to_string()),
        ..Default::default()
    };
    let mut agent = HandshakeAgent::start(agent_end, script);
    let mut run = HandshakeRun::start(client_end).await;
    agent.open_session.notify_one();
    for text in ["one", "two"] {
        run.prompt(text).await;
        run.turn_completed().await;
    }
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let state = Arc::clone(&run.state);
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    while agent.seen.try_recv().is_ok() {}
    agent.closed().await;

    let mirror = state.read().await.mirror.clone().expect("a mirror");
    let (ends, replies, session) = mirror.read(|transcript| {
        let ends: Vec<_> = transcript.turns().map(|turn| turn.stop_reason).collect();
        let replies: Vec<_> = transcript
            .items()
            .filter_map(|item| match &item.body {
                ItemBody::AssistantText { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        (ends, replies, transcript.session().session_id.clone())
    });
    assert_eq!(ends, [Some(StopReason::EndTurn); 2]);
    assert_eq!(replies, ["Hello."; 2]);
    assert_eq!(session.as_deref(), Some("s1"));
}

/// A receipt that records what the connection told it, refusing the send
/// when `refuse`.
pub(super) struct RecordingReceipt {
    refuse: bool,
    pub(super) log: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crate::acp::prompt_receipt::PromptReceiptSink for RecordingReceipt {
    async fn attempted(&self, op_id: &str) -> Result<(), String> {
        self.log.lock().unwrap().push(format!("attempted {op_id}"));
        if self.refuse {
            Err("withdrawn".into())
        } else {
            Ok(())
        }
    }

    async fn received(&self, op_id: &str, via: crate::acp::prompt_receipt::ReceiptVia) {
        self.log
            .lock()
            .unwrap()
            .push(format!("received {op_id} {}", via.as_str()));
    }

    fn put_off(&self) {
        self.log.lock().unwrap().push("put off".to_owned());
    }
}

pub(super) fn recording_receipt(
    refuse: bool,
) -> (Arc<RecordingReceipt>, crate::acp::prompt_receipt::PromptReceipt) {
    let sink = Arc::new(RecordingReceipt {
        refuse,
        log: std::sync::Mutex::new(Vec::new()),
    });
    let receipt = crate::acp::prompt_receipt::PromptReceipt {
        op_id: "pa-op-1".into(),
        sink: sink.clone(),
    };
    (sink, receipt)
}

/// A prompt carrying a receipt: the receipt hears "about to write it"
/// before the agent gets the request, and "the agent answered" from the
/// agent's own response to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_receipt_hears_the_send_attempted_and_then_answered() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(agent_end, HandshakeScript::default());
    let mut run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");
    agent.open_session.notify_one();
    let (sink, receipt) = recording_receipt(false);
    run.prompt_with_receipt("hello", receipt).await;
    assert_eq!(agent.next_request().await, "session/prompt: hello");
    // The scripted agent answers with nothing said: codeg reads that as
    // an empty turn — the agent's answer all the same.
    assert_eq!(run.turn_ended_as().await, "empty");
    assert_eq!(
        *sink.log.lock().unwrap(),
        vec![
            "attempted pa-op-1".to_string(),
            "received pa-op-1 prompt_response".to_string()
        ]
    );
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    agent.closed().await;
}

/// codex-acp 2.14.0 rejects a prompt that hit a usage or spend limit with
/// `-32003` and the turn's AIR record in `error.data._meta` (the body below
/// is the one measured live). The record is the report — the failure line
/// keeps its words and `limit` category — and no generic Error repeats it;
/// the turn ends as rejected and the session stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_carrying_an_air_record_reports_the_record() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(
        agent_end,
        HandshakeScript {
            prompt_error: Some(serde_json::json!({
                "code": -32003,
                "message": "Your API project has reached its spend limit.",
                "data": {"_meta": {"jetbrains": {"air": {"version": 1, "sessionFailure": {
                    "id": "01a2749e-e091-73a2-9637-2cffb5ce45ad:error",
                    "revision": 1, "category": "limit", "severity": "error",
                    "title": "Your API project has reached its spend limit.",
                    "actions": []
                }}}}}
            })),
            ..Default::default()
        },
    );
    let mut run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");
    agent.open_session.notify_one();
    run.prompt("hello").await;
    assert_eq!(agent.next_request().await, "session/prompt: hello");
    let events = run.events_until_turn_end().await;
    let records: Vec<&SessionFailureRecord> = events
        .iter()
        .filter_map(|event| match event {
            AcpEvent::SessionFailure { record } => Some(record),
            _ => None,
        })
        .collect();
    assert_eq!(records.len(), 1, "{events:?}");
    assert_eq!(records[0].category, "limit");
    assert_eq!(
        records[0].title,
        "Your API project has reached its spend limit."
    );
    assert!(records[0].actions.is_empty());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AcpEvent::Error { .. })),
        "{events:?}"
    );
    assert!(matches!(
        events.last(),
        Some(AcpEvent::TurnComplete { stop_reason, .. }) if stop_reason == "rejected"
    ));
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    agent.closed().await;
}

/// A rejection without a record, and with no standard code to make one of,
/// still reports the agent's own words.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_without_a_record_reports_the_agents_words() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(
        agent_end,
        HandshakeScript {
            prompt_error: Some(serde_json::json!({
                "code": -32603,
                "message": "Quota exceeded.",
                "data": {"_meta": {"quota": {"total_credits": 1.5}}}
            })),
            ..Default::default()
        },
    );
    let mut run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");
    agent.open_session.notify_one();
    run.prompt("hello").await;
    assert_eq!(agent.next_request().await, "session/prompt: hello");
    let events = run.events_until_turn_end().await;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AcpEvent::SessionFailure { .. })),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            AcpEvent::Error { message, .. } if message.contains("Quota exceeded.")
        )),
        "{events:?}"
    );
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    agent.closed().await;
}

/// A receipt that refuses keeps the request from ever being written: the
/// turn ends as rejected, and the next prompt is the next thing the agent
/// sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusing_receipt_keeps_the_request_from_being_written() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = HandshakeAgent::start(agent_end, HandshakeScript::default());
    let mut run = HandshakeRun::start(client_end).await;
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");
    agent.open_session.notify_one();
    let (sink, receipt) = recording_receipt(true);
    run.prompt_with_receipt("never", receipt).await;
    assert_eq!(run.turn_ended_as().await, "rejected");
    assert!(!run.state.read().await.turn_in_flight, "the gate is clear");
    run.prompt("next").await;
    assert_eq!(agent.next_request().await, "session/prompt: next");
    run.turn_completed().await;
    assert_eq!(*sink.log.lock().unwrap(), vec!["attempted pa-op-1".to_string()]);
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    agent.closed().await;
}

/// A Claude Code background job holds the session (measured: a live
/// non-interactive holder registered for it). It is busy, not gone, so the
/// conversation keeps it: the banner, and no `session/new` that would bind
/// the row to an empty session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_running_in_the_background_keeps_its_conversation() {
    let (ended, emitted, requests) = reopen_resume_and_load_failing_with(serde_json::json!({
        "code": -32603,
        "message": "Internal error: Error: That session is running in the background. \
            Run `claude agents` to find it and open it, or stop it there first to \
            resume it here. Add --fork-session to branch off a copy instead.",
        "data": { "startupFailureReason": "session_held_by_background" }
    }))
    .await;
    assert_eq!(requests, ["initialize", "session/resume", "session/load"]);
    assert!(ended.is_ok(), "{ended:?}");
    assert!(
        emitted.iter().any(|e| matches!(
            e,
            AcpEvent::SessionLoadFailed { session_id, code, .. }
                if session_id == "s-old" && code == "session_busy"
        )),
        "{emitted:#?}"
    );
}

/// The reasons a new sign-in fixes come as `authRequired`: no banner and no
/// `session/new`, which would be refused as well. The connection ends saying
/// that the agent needs a sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_startup_refusal_a_sign_in_fixes_keeps_the_auth_path() {
    let (ended, emitted, requests) = reopen_failing_with(serde_json::json!({
        "code": -32000,
        "message": "Authentication required: Your Claude apps gateway sign-in ended.",
        "data": { "startupFailureReason": "gateway_signin_required" }
    }))
    .await;
    assert_eq!(requests, ["initialize", "session/load"]);
    let failed = ended.expect_err("it says why it ended");
    assert_eq!(failed.code(), Some("agent_auth_required"));
    let says = failed.to_string();
    assert!(says.contains("Your Claude apps gateway sign-in ended."), "{says}");
    assert!(!says.contains(AUTH_REQUIRED_SENTINEL), "{says}");
    // The connection's end tells it, once.
    assert!(
        !emitted.iter().any(|e| matches!(
            e,
            AcpEvent::SessionLoadFailed { .. } | AcpEvent::Error { .. }
        )),
        "{emitted:#?}"
    );
}

/// A [`HandshakeAgent`] that starts a terminal while opening the session,
/// and the pid the terminal's command reports once it runs.
#[cfg(unix)]
async fn agent_with_a_terminal(
    agent_end: agent_client_protocol::Channel,
    pid_file: &std::path::Path,
    fail_session_new: bool,
) -> (HandshakeAgent, i32) {
    let mut agent = HandshakeAgent::start(
        agent_end,
        HandshakeScript {
            terminal: Some(format!(
                "sh -c 'echo $$ > {}; exec sleep 120'",
                pid_file.display()
            )),
            fail_session_new,
            ..Default::default()
        },
    );
    assert_eq!(agent.next_request().await, "initialize");
    assert_eq!(agent.next_request().await, "session/new");
    assert_eq!(agent.next_request().await, "terminal started");
    for _ in 0..200 {
        if let Some(pid) = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|raw| raw.trim().parse::<i32>().ok())
        {
            // Running, so whatever ends it later is the teardown under test.
            // SAFETY: signal 0 only probes for existence; it sends no signal.
            assert_eq!(
                unsafe { libc::kill(pid, 0) },
                0,
                "the terminal exited on its own"
            );
            return (agent, pid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the terminal never reported its pid");
}

/// Whether `pid` is gone within a few seconds.
#[cfg(unix)]
async fn process_ends(pid: i32) -> bool {
    for _ in 0..200 {
        // SAFETY: signal 0 only probes for existence; it sends no signal.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    false
}

/// A terminal the agent starts while the session is being opened is
/// codeg's own child, not the agent's: stopping the agent leaves it running.
/// The conversation loop releases a session's terminals on its way out, but
/// a cancelled handshake never reaches the loop.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_handshake_ends_the_terminals_it_started() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let run = HandshakeRun::start(client_end).await;
    let (agent, pid) =
        agent_with_a_terminal(agent_end, &dir.path().join("terminal.pid"), false).await;

    run.handshake.cancel();

    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    assert!(
        process_ends(pid).await,
        "terminal process {pid} outlived its connection"
    );
    agent.closed().await;
}

/// The same when the handshake fails instead: the agent refuses the session
/// after starting a terminal for it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_handshake_ends_the_terminals_it_started() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let run = HandshakeRun::start(client_end).await;
    let (agent, pid) =
        agent_with_a_terminal(agent_end, &dir.path().join("terminal.pid"), true).await;

    agent.open_session.notify_one();

    let (ended, _) = run.ended().await;
    assert!(ended.is_err(), "the agent refused the session");
    assert!(
        process_ends(pid).await,
        "terminal process {pid} outlived its connection"
    );
    agent.closed().await;
}

/// The whole point of the fix: one boolean option must not take the session
/// down with it.
#[test]
fn new_session_response_with_a_boolean_option_parses() {
    let raw = serde_json::json!({
        "sessionId": "sess-1",
        "configOptions": [
            {
                "type": "select",
                "id": "model",
                "name": "Model",
                "currentValue": "anthropic/claude-sonnet-5",
                "options": [{"value": "anthropic/claude-sonnet-5", "name": "Claude Sonnet 5"}]
            },
            cline_auto_approve_json(),
        ]
    });
    let resp: NewSessionResponse = serde_json::from_value(raw).expect("must parse");
    assert_eq!(resp.config_options.map(|o| o.len()), Some(2));
}

/// An option kind newer than this build must cost its own selector, never
/// the whole response — a failed `session/new` parse would leave the agent
/// unusable. The schema (1.9+) guarantees that on every channel options
/// arrive on (`configOptions` skips an undecodable entry), and codeg relies
/// on it rather than sanitizing the raw JSON first, as it once had to. This
/// pins that guarantee through a schema bump: all five responses (new, load,
/// resume, fork, set_config_option) and the `config_option_update` push must
/// keep the known options and drop only the unknown one.
#[test]
fn an_unknown_config_option_kind_costs_only_its_own_selector() {
    use agent_client_protocol::schema::v1::{
        ForkSessionResponse, LoadSessionResponse, SetSessionConfigOptionResponse,
    };
    let options = serde_json::json!([
        {
            "type": "select",
            "id": "model",
            "name": "Model",
            "currentValue": "m1",
            "options": [{"value": "m1", "name": "M1"}]
        },
        cline_auto_approve_json(),
        // A kind newer than the schema — today this is what `boolean` was
        // before it was stabilized.
        {"type": "radio", "id": "future", "name": "Future", "currentValue": "a"},
    ]);
    let ids = |opts: &[SessionConfigOption]| {
        opts.iter().map(|o| o.id.to_string()).collect::<Vec<_>>()
    };
    let expected = vec!["model".to_string(), "auto_approve".to_string()];
    let response = serde_json::json!({"sessionId": "sess-1", "configOptions": options});

    let new: NewSessionResponse = serde_json::from_value(response.clone()).unwrap();
    assert_eq!(ids(new.config_options.as_deref().unwrap()), expected);
    let load: LoadSessionResponse = serde_json::from_value(response.clone()).unwrap();
    assert_eq!(ids(load.config_options.as_deref().unwrap()), expected);
    let resume: ResumeSessionResponse = serde_json::from_value(response.clone()).unwrap();
    assert_eq!(ids(resume.config_options.as_deref().unwrap()), expected);
    let fork: ForkSessionResponse = serde_json::from_value(response).unwrap();
    assert_eq!(ids(fork.config_options.as_deref().unwrap()), expected);
    let set: SetSessionConfigOptionResponse =
        serde_json::from_value(serde_json::json!({"configOptions": options})).unwrap();
    assert_eq!(ids(&set.config_options), expected);

    let push: SessionNotification = serde_json::from_value(serde_json::json!({
        "sessionId": "sess-1",
        "update": {"sessionUpdate": "config_option_update", "configOptions": options},
    }))
    .unwrap();
    let SessionUpdate::ConfigOptionUpdate(update) = push.update else {
        panic!("a config_option_update");
    };
    assert_eq!(ids(&update.config_options), expected);
}
