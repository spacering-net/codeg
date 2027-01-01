//! Tests of the `permissions` area.

use super::*;

/// Admit `id` into `queue`; returns the card the queue says to publish now.
fn admit_stub(
    queue: &mut PermissionQueue<StubResponder>,
    log: &StubLog,
    id: &str,
) -> Option<QueuedPermission> {
    admit_stub_with_marker(queue, log, id, Default::default())
}

/// [`admit_stub`] with the handle that marks `id` withdrawn — what a
/// `$/cancel_request` does to a real responder, ahead of its watcher.
fn admit_stub_with_marker(
    queue: &mut PermissionQueue<StubResponder>,
    log: &StubLog,
    id: &str,
    withdrawn: Arc<std::sync::atomic::AtomicBool>,
) -> Option<QueuedPermission> {
    queue.admit(
        StubResponder {
            request_id: id.to_string(),
            log: Arc::clone(log),
            withdrawn,
        },
        QueuedPermission {
            request_id: id.to_string(),
            tool_call: serde_json::json!({ "toolCallId": id }),
            options: vec![],
        },
    )
}

// ── Extension permission chain (extensions plan §7.4, stream X1) ────────
//
// A request an extension decides first keeps its FIFO place without a
// card; its result settles through the one settle path or hands it to the
// user in place. Driven on the stub queue, with a real `SessionState` to
// read the published events back from.

fn x1_options() -> Vec<PermissionOptionInfo> {
    vec![
        PermissionOptionInfo {
            option_id: "yes".to_string(),
            name: "Allow".to_string(),
            kind: "allow_once".to_string(),
            meta: None,
        },
        PermissionOptionInfo {
            option_id: "no".to_string(),
            name: "Reject".to_string(),
            kind: "reject_once".to_string(),
            meta: None,
        },
    ]
}

/// Admit `id` as "an extension is deciding" (with `x1_options`); `true`
/// when it took the head of the queue.
fn admit_deciding_stub(
    queue: &mut PermissionQueue<StubResponder>,
    log: &StubLog,
    id: &str,
    withdrawn: Arc<std::sync::atomic::AtomicBool>,
) -> bool {
    queue.admit_deciding(
        StubResponder {
            request_id: id.to_string(),
            log: Arc::clone(log),
            withdrawn,
        },
        QueuedPermission {
            request_id: id.to_string(),
            tool_call: serde_json::json!({ "toolCallId": format!("call-{id}") }),
            options: x1_options(),
        },
        None,
    )
}

fn x1_state() -> Arc<RwLock<SessionState>> {
    Arc::new(RwLock::new(SessionState::new(
        "conn".to_string(),
        AgentType::Codex,
        None,
        "main".to_string(),
        None,
    )))
}

fn x1_bridge(
    hooks: &Arc<codeg_extension::testing::FakeHooks>,
) -> crate::acp::ext_bridge::ExtensionBridge {
    crate::acp::ext_bridge::ExtensionBridge {
        hooks: hooks.clone() as Arc<dyn codeg_extension::hooks::ExtensionHooks>,
        ..crate::acp::ext_bridge::ExtensionBridge::noop()
    }
}

async fn x1_events(state: &Arc<RwLock<SessionState>>) -> Vec<AcpEvent> {
    state
        .read()
        .await
        .in_process_events_after(0)
        .unwrap_or_default()
        .iter()
        .map(|envelope| envelope.payload.clone())
        .collect()
}

fn x1_shown(events: &[AcpEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            AcpEvent::PermissionRequest { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .collect()
}

fn x1_answer(by: &str, option_id: &str) -> crate::acp::ext_permission::ChainOutcome {
    crate::acp::ext_permission::ChainOutcome::Answer {
        option_id: option_id.to_string(),
        origin: PermissionAnswerOrigin::Extension {
            instance: codeg_extension::testing::instance(by),
        },
        reason: None,
    }
}

fn x1_ask() -> crate::acp::ext_permission::ChainOutcome {
    crate::acp::ext_permission::ChainOutcome::Ask {
        reason: codeg_extension::hooks::AskReason::NoDecision,
    }
}

/// The requests behind the card on screen are open in the transcript, whose
/// card counts them, and leave it with the queue.
#[tokio::test]
async fn the_transcript_has_the_requests_that_wait() {
    use codeg_protocol::agent::request::{AnswerOrigin, RequestAnswer, RespondOutcome};

    let state = x1_state();
    let (_commands, rx) = mpsc::channel::<ConnectionCommand>(1);
    let shell = ConnectionShell::new("conn", rx);
    state.write().await.mirror = Some(Mirror::new(
        shell.publisher(&EventEmitter::Noop),
        crate::driver::shell::testing::launch(),
        "s0",
        None,
    ));
    let open = || -> Vec<String> {
        shell.read_transcript(|transcript| {
            transcript
                .open_requests()
                .iter()
                .map(|request| request.request_id.to_string())
                .collect()
        })
    };
    let answer = async |perms: &tokio::sync::Mutex<PermissionQueue<StubResponder>>, id: &str| {
        let settled = resolve_permission_locked(
            &mut *perms.lock().await,
            &state,
            &EventEmitter::Noop,
            None,
            id.to_string(),
            "yes".to_string(),
            PermissionAnswerOrigin::User,
            None,
            None,
        )
        .await;
        assert!(settled.is_settled());
    };

    let (mut queue, log) = stub_queue();
    let shown = admit_stub(&mut queue, &log, "a").expect("the screen was free");
    let event = AcpEvent::PermissionRequest {
        request_id: shown.request_id,
        tool_call: shown.tool_call,
        options: shown.options,
        queued: 0,
    };
    emit_with_state(&state, &EventEmitter::Noop, event).await;
    admit_stub(&mut queue, &log, "b");
    admit_deciding_stub(&mut queue, &log, "c", Default::default());
    let marker = Arc::new(std::sync::atomic::AtomicBool::new(false));
    admit_stub_with_marker(&mut queue, &log, "d", Arc::clone(&marker));
    publish_waiting(&mut queue, &state).await;
    // An extension is deciding "c".
    assert_eq!(open(), ["a", "b", "d"]);

    let perms = tokio::sync::Mutex::new(queue);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        None,
        "c",
        x1_ask(),
        None,
        None,
    )
    .await;
    assert_eq!(open(), ["a", "b", "d", "c"]);
    answer(&perms, "a").await;
    assert_eq!(open(), ["b", "d", "c"]);
    // One behind the card is answered too: another client learns that, not
    // that it was withdrawn.
    answer(&perms, "c").await;
    assert_eq!(open(), ["b", "d"]);
    let publisher = shell.publisher(&EventEmitter::Noop);
    let late = publisher
        .requests
        .answer(
            publisher.fence,
            &codeg_protocol::agent::ids::RequestId::new("c"),
            RequestAnswer::Decline { feedback: None },
            AnswerOrigin::Other,
        )
        .expect_err("it is over");
    assert_eq!(late.outcome(), Some(RespondOutcome::AlreadyResolved));
    admit_stub(&mut *perms.lock().await, &log, "e");
    publish_waiting(&mut *perms.lock().await, &state).await;

    // The agent took "d" back: it is passed over.
    marker.store(true, std::sync::atomic::Ordering::SeqCst);
    answer(&perms, "b").await;
    assert_eq!(open(), ["e"]);
    drain_permissions_locked(&mut *perms.lock().await, &state, &EventEmitter::Noop).await;
    assert!(open().is_empty());
}

/// A person's "no" to a request that offers none: the agent is answered
/// `Cancelled`, the next card comes up, and the transcript says it was
/// declined, not that the agent took it back. An extension's leaves the card.
#[tokio::test]
async fn a_request_without_a_refusal_can_be_declined() {
    use codeg_protocol::agent::request::{AnswerOrigin, RequestAnswer, RespondOutcome};

    let state = x1_state();
    let (_commands, rx) = mpsc::channel::<ConnectionCommand>(1);
    let shell = ConnectionShell::new("conn", rx);
    state.write().await.mirror = Some(Mirror::new(
        shell.publisher(&EventEmitter::Noop),
        crate::driver::shell::testing::launch(),
        "s0",
        None,
    ));
    let (mut queue, log) = stub_queue();
    let shown = admit_stub(&mut queue, &log, "a").expect("the screen was free");
    let event = AcpEvent::PermissionRequest {
        request_id: shown.request_id,
        tool_call: shown.tool_call,
        options: shown.options,
        queued: 0,
    };
    emit_with_state(&state, &EventEmitter::Noop, event).await;
    admit_stub(&mut queue, &log, "b");
    publish_waiting(&mut queue, &state).await;

    let perms = tokio::sync::Mutex::new(queue);
    let reject = async |origin: PermissionAnswerOrigin| {
        resolve_permission_decision(
            &perms,
            &state,
            &EventEmitter::Noop,
            None,
            "a".to_string(),
            codeg_extension::hooks::PermissionDecision::RejectOnce,
            None,
            origin,
        )
        .await
        .0
    };
    let extension = PermissionAnswerOrigin::Extension {
        instance: codeg_extension::testing::instance("acme.guard"),
    };
    assert!(matches!(
        reject(extension).await,
        crate::acp::ext_permission::PermissionSettlement::InvalidState { .. }
    ));
    assert!(log.lock().unwrap().is_empty());

    assert!(reject(PermissionAnswerOrigin::User).await.is_settled());
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("a".to_string(), StubSettled::Cancelled)]
    );
    assert_eq!(x1_shown(&x1_events(&state).await), ["a", "b"]);
    let open: Vec<String> = shell.read_transcript(|transcript| {
        let requests = transcript.open_requests().iter();
        requests.map(|request| request.request_id.to_string()).collect()
    });
    assert_eq!(open, ["b"]);
    let publisher = shell.publisher(&EventEmitter::Noop);
    let late = publisher
        .requests
        .answer(
            publisher.fence,
            &codeg_protocol::agent::ids::RequestId::new("a"),
            RequestAnswer::Decline { feedback: None },
            AnswerOrigin::Other,
        )
        .expect_err("it is over");
    assert_eq!(late.outcome(), Some(RespondOutcome::AlreadyResolved));
    // Twice declined is once.
    assert!(!reject(PermissionAnswerOrigin::User).await.is_settled());
}

/// What background work asks is not the turn's: the end of a turn leaves it
/// parked, and its cards open. A Stop takes everything down, and so does the
/// end of a turn of any other agent.
#[tokio::test]
async fn a_request_of_background_work_outlives_the_turn() {
    for (agent, stop_reason, stays) in [
        (AgentType::Copilot, "end_turn", true),
        (AgentType::Copilot, "cancelled", false),
        (AgentType::Codex, "end_turn", false),
    ] {
        let state = Arc::new(RwLock::new(SessionState::new(
            "conn".to_string(),
            agent,
            None,
            "main".to_string(),
            None,
        )));
        let (_commands, rx) = mpsc::channel::<ConnectionCommand>(1);
        let shell = ConnectionShell::new("conn", rx);
        state.write().await.mirror = Some(Mirror::new(
            shell.publisher(&EventEmitter::Noop),
            crate::driver::shell::testing::launch(),
            "s0",
            None,
        ));
        let prompting = AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        };
        emit_with_state(&state, &EventEmitter::Noop, prompting).await;
        let (mut queue, log) = stub_queue();
        let shown = admit_stub(&mut queue, &log, "a").expect("the screen was free");
        let event = AcpEvent::PermissionRequest {
            request_id: shown.request_id,
            tool_call: shown.tool_call,
            options: shown.options,
            queued: 0,
        };
        emit_with_state(&state, &EventEmitter::Noop, event).await;
        admit_stub(&mut queue, &log, "b");
        publish_waiting(&mut queue, &state).await;

        let perms = tokio::sync::Mutex::new(queue);
        end_turn_over_permissions(
            &perms,
            &state,
            &EventEmitter::Noop,
            agent,
            AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "s1".to_string(),
                stop_reason: stop_reason.to_string(),
                agent_type: agent.to_string(),
            },
        )
        .await;
        let open: Vec<String> = shell.read_transcript(|transcript| {
            transcript
                .open_requests()
                .iter()
                .map(|request| request.request_id.to_string())
                .collect()
        });
        let card = state.read().await.pending_permission.clone();
        let card = card.map(|card| card.request_id);
        let events = x1_events(&state).await;
        let end = events
            .iter()
            .position(|event| matches!(event, AcpEvent::TurnComplete { .. }))
            .expect("the turn ended");
        if stays {
            assert_eq!(open, ["a", "b"]);
            assert_eq!(card.as_deref(), Some("a"));
            assert_eq!(x1_shown(&events[end..]), ["a"]);
            assert!(log.lock().unwrap().is_empty());
        } else {
            assert!(open.is_empty(), "{agent} {stop_reason}: {open:?}");
            assert_eq!(card, None);
            assert!(x1_shown(&events[end..]).is_empty());
            assert_eq!(log.lock().unwrap().len(), 2);
        }
    }
}

#[test]
fn ext_permission_queued_request_keeps_its_fifo_place_while_an_extension_decides() {
    let (mut q, log) = stub_queue();
    // The first request is parked for an extension: no card, but the head
    // of the queue is taken.
    assert!(admit_deciding_stub(&mut q, &log, "a", Default::default()));
    assert_eq!(q.showing.as_deref(), Some("a"));
    // The second arrives and waits behind it, unshown.
    assert!(admit_stub(&mut q, &log, "b").is_none());
    assert_eq!(q.waiting_len(), 1);
    // The chain hands the first to the user: shown first, in its place.
    assert!(q.finish_deciding("a", None));
    let shown = q.release_held("a").expect("the first card goes up now");
    assert_eq!(shown.request_id, "a");
    // Answering it promotes the second: the order they arrived in.
    let resolved = q.resolve("a", "yes".to_string());
    assert_eq!(
        resolved.next.map(|card| card.request_id).as_deref(),
        Some("b")
    );

    // A deciding request behind a card never jumps ahead, and is held —
    // not shown — when its turn comes while the chain still runs.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "x");
    assert!(!admit_deciding_stub(&mut q, &log, "y", Default::default()));
    admit_stub(&mut q, &log, "z");
    let Some(Departure::Shown { next }) = q.withdraw("x") else {
        panic!("x was on screen");
    };
    assert!(next.is_none(), "y is held, not published");
    assert_eq!(q.showing.as_deref(), Some("y"));
    assert!(q.finish_deciding("y", None));
    assert_eq!(
        q.release_held("y").map(|card| card.request_id).as_deref(),
        Some("y")
    );
    let resolved = q.resolve("y", "no".to_string());
    assert_eq!(
        resolved.next.map(|card| card.request_id).as_deref(),
        Some("z")
    );
}

#[tokio::test(start_paused = true)]
async fn ext_permission_slow_hook_does_not_block_acp_updates() {
    // A 5 s chain runs on its own task and holds no lock meanwhile: the
    // queue (and so every other request and answer) stays usable.
    let hooks = codeg_extension::testing::FakeHooks::new();
    hooks.delay(
        codeg_extension::capability::HookEvent::PermissionRequest,
        std::time::Duration::from_secs(5),
    );
    let bridge: &'static crate::acp::ext_bridge::ExtensionBridge =
        Box::leak(Box::new(x1_bridge(&hooks)));
    let log: StubLog = Default::default();
    let perms = Arc::new(tokio::sync::Mutex::new(
        PermissionQueue::<StubResponder>::default(),
    ));
    assert!(admit_deciding_stub(
        &mut *perms.lock().await,
        &log,
        "a",
        Default::default()
    ));
    let state = x1_state();
    let decision = ExtensionDecision {
        chain: crate::acp::ext_permission::hook_chain_for(bridge).expect("a chain"),
        input: crate::acp::ext_permission::hook_input(
            None,
            None,
            AgentType::Codex,
            "a",
            &serde_json::json!({}),
            &x1_options(),
        ),
    };
    let chain = tokio::spawn({
        let (perms, state) = (Arc::clone(&perms), Arc::clone(&state));
        async move {
            run_permission_chain(
                bridge,
                decision,
                perms.as_ref(),
                &state,
                &EventEmitter::Noop,
                "a".to_string(),
            )
            .await
        }
    });
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        hooks.call_count(codeg_extension::capability::HookEvent::PermissionRequest),
        1
    );
    assert!(!chain.is_finished());
    // Meanwhile another request comes and goes.
    {
        let mut queue = perms.lock().await;
        assert!(admit_stub(&mut queue, &log, "b").is_none());
        assert!(queue.resolve("b", "yes".to_string()).answered);
    }
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    chain.await.expect("join");
    // No extension took a position: the user decides, in place.
    assert_eq!(x1_shown(&x1_events(&state).await), ["a"]);
}

#[tokio::test]
async fn ext_permission_withdrawn_request_while_deciding_is_never_shown() {
    let state = x1_state();
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);
    // Withdrawn and retired while the chain runs.
    let log: StubLog = Default::default();
    let perms = tokio::sync::Mutex::new(PermissionQueue::<StubResponder>::default());
    let marker = Arc::new(std::sync::atomic::AtomicBool::new(false));
    admit_deciding_stub(&mut *perms.lock().await, &log, "a", Arc::clone(&marker));
    marker.store(true, std::sync::atomic::Ordering::SeqCst);
    let departure = perms.lock().await.withdraw("a");
    assert!(matches!(departure, Some(Departure::Held { next: None })));
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("a".to_string(), StubSettled::Cancelled)]
    );
    // Withdrawn but not retired yet when the chain hands it over: still
    // never shown; its watcher retires it.
    let marker = Arc::new(std::sync::atomic::AtomicBool::new(false));
    admit_deciding_stub(&mut *perms.lock().await, &log, "b", Arc::clone(&marker));
    marker.store(true, std::sync::atomic::Ordering::SeqCst);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "b",
        x1_ask(),
        None,
        None,
    )
    .await;
    assert!(matches!(
        perms.lock().await.withdraw("b"),
        Some(Departure::Held { next: None })
    ));
    let events = x1_events(&state).await;
    assert!(x1_shown(&events).is_empty(), "{events:?}");
    assert!(!events
        .iter()
        .any(|event| matches!(event, AcpEvent::PermissionResolved { .. })));
}

#[tokio::test]
async fn ext_permission_turn_cancel_drains_a_request_still_deciding() {
    let state = x1_state();
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    assert!(!admit_deciding_stub(&mut q, &log, "b", Default::default()));
    // The drain answers both, and has no card on screen to compensate.
    assert_eq!(q.drain(), None);
    let mut settled = log.lock().unwrap().clone();
    settled.sort();
    assert_eq!(
        settled,
        [
            ("a".to_string(), StubSettled::Cancelled),
            ("b".to_string(), StubSettled::Cancelled)
        ]
    );
    // The chain's late result settles nothing.
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    assert!(x1_events(&state).await.is_empty());
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn ext_permission_first_answer_wins_between_hook_and_user() {
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);

    // The user first (the request was handed over and shown): the
    // chain's later allow finds nothing.
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    let user = resolve_permission_locked(
        &mut q,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a".to_string(),
        "no".to_string(),
        PermissionAnswerOrigin::User,
        None,
        None,
    )
    .await;
    assert_eq!(
        user,
        crate::acp::ext_permission::PermissionSettlement::Settled
    );
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    let origins: Vec<Option<PermissionAnswerOrigin>> = x1_events(&state)
        .await
        .into_iter()
        .filter_map(|event| match event {
            AcpEvent::PermissionResolved { origin, .. } => Some(origin),
            _ => None,
        })
        .collect();
    assert_eq!(origins, [Some(PermissionAnswerOrigin::User)]);
    assert_eq!(log.lock().unwrap().len(), 1);

    // The chain first: the user's later answer is NotFound.
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "b", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "b",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    let user = resolve_permission_locked(
        &mut *perms.lock().await,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "b".to_string(),
        "no".to_string(),
        PermissionAnswerOrigin::User,
        None,
        None,
    )
    .await;
    assert_eq!(
        user,
        crate::acp::ext_permission::PermissionSettlement::NotFound
    );
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("b".to_string(), StubSettled::Selected)]
    );
}

#[tokio::test]
async fn ext_permission_refused_extension_answer_moves_the_request_to_the_user_in_place() {
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    admit_stub(&mut q, &log, "b");
    let perms = tokio::sync::Mutex::new(q);
    // An option this request does not offer: InvalidState, and the
    // request is shown in its own place — the head — not left stuck.
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "maybe"),
        None,
        None,
    )
    .await;
    assert_eq!(x1_shown(&x1_events(&state).await), ["a"]);
    assert!(log.lock().unwrap().is_empty(), "nothing answered the agent");
    {
        let queue = perms.lock().await;
        assert_eq!(queue.showing.as_deref(), Some("a"));
        assert_eq!(queue.waiting_len(), 1);
    }

    // The switch turned off between the chain starting and its result:
    // the same, for a request waiting behind a card — shown when promoted.
    let state = x1_state();
    let instance = codeg_extension::testing::instance("acme.guard");
    hooks.set_auto_answer(instance, false);
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "c");
    admit_deciding_stub(&mut q, &log, "d", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "d",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    let resolved = perms.lock().await.resolve("c", "yes".to_string());
    assert_eq!(
        resolved.next.map(|card| card.request_id).as_deref(),
        Some("d")
    );
}

#[tokio::test]
async fn ext_permission_extension_answer_records_its_origin_and_approval() {
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    let events = x1_events(&state).await;
    let instance = codeg_extension::testing::instance("acme.guard");
    assert!(events.iter().any(|event| matches!(
        event,
        AcpEvent::PermissionResolved {
            origin: Some(PermissionAnswerOrigin::Extension { instance: who }),
            option_id: Some(option),
            ..
        } if *who == instance && option == "yes"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        AcpEvent::ToolApproval { approval }
            if approval.origin == "extension"
                && approval.tool_call_id == "call-a"
                && approval.option_kind == "allow_once"
                && approval.option_name.contains("acme.guard")
    )));
    // The record on the call says it; no notice does as well.
    assert!(!events
        .iter()
        .any(|event| matches!(event, AcpEvent::SessionNotice { .. })));
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("a".to_string(), StubSettled::Selected)]
    );
    // Never shown: it was decided before its card went up.
    assert!(x1_shown(&events).is_empty());
}

#[tokio::test]
async fn ext_permission_revoked_activation_result_is_not_used() {
    // The deciding extension was disabled between its result and its
    // use: the gate refuses the commit and the request goes to the user.
    let hooks = codeg_extension::testing::FakeHooks::new();
    let gone = codeg_extension::testing::activation("acme.gone", "g1");
    hooks.on_permission(codeg_extension::testing::hooks::permission_allowed(
        &gone, "yes", false,
    ));
    let bridge = x1_bridge(&hooks);
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    let decision = ExtensionDecision {
        chain: crate::acp::ext_permission::hook_chain_for(&bridge).expect("a chain"),
        input: crate::acp::ext_permission::hook_input(
            None,
            None,
            AgentType::Codex,
            "a",
            &serde_json::json!({}),
            &x1_options(),
        ),
    };
    run_permission_chain(
        &bridge,
        decision,
        &perms,
        &state,
        &EventEmitter::Noop,
        "a".to_string(),
    )
    .await;
    let events = x1_events(&state).await;
    assert_eq!(x1_shown(&events), ["a"]);
    assert!(!events
        .iter()
        .any(|event| matches!(event, AcpEvent::PermissionResolved { .. })));
    assert!(log.lock().unwrap().is_empty());

    // Published (current) activation: the same result is used.
    bridge
        .gate
        .publish(gone.clone(), || Ok::<(), ()>(()))
        .expect("publish");
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "b", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    let decision = ExtensionDecision {
        chain: crate::acp::ext_permission::hook_chain_for(&bridge).expect("a chain"),
        input: crate::acp::ext_permission::hook_input(
            None,
            None,
            AgentType::Codex,
            "b",
            &serde_json::json!({}),
            &x1_options(),
        ),
    };
    run_permission_chain(
        &bridge,
        decision,
        &perms,
        &state,
        &EventEmitter::Noop,
        "b".to_string(),
    )
    .await;
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("b".to_string(), StubSettled::Selected)]
    );
}

#[tokio::test]
async fn ext_permission_answer_revoked_before_its_claim_is_refused_and_keeps_the_mark() {
    // Revoked after the chain answered but before the responder is
    // claimed: the claim (inside the gate's commit) refuses it, the
    // request goes to the user in place, and the chain's "cannot allow"
    // mark stays on it for a later extension allow.
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);
    let dep = codeg_extension::testing::activation("acme.guard", "g1");
    bridge
        .gate
        .publish(dep.clone(), || Ok::<(), ()>(()))
        .expect("publish");
    let _revocation = bridge
        .gate
        .revoke(
            &dep.instance,
            &codeg_extension::gate::ExpectedActivation::Current,
        )
        .expect("revoke");
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "yes"),
        None,
        Some(std::slice::from_ref(&dep)),
    )
    .await;
    assert!(log.lock().unwrap().is_empty(), "nothing answered the agent");
    let events = x1_events(&state).await;
    assert_eq!(x1_shown(&events), ["a"]);
    assert!(!events
        .iter()
        .any(|event| matches!(event, AcpEvent::PermissionResolved { .. })));

    // A stale result's "cannot allow" mark is still recorded.
    let gone = codeg_extension::testing::activation("acme.gone", "g1");
    let mut result =
        codeg_extension::testing::hooks::permission_allowed(&gone, "yes", false);
    result.cannot_allow = Some(codeg_extension::hooks::CannotAllowReason::RawInputTruncated);
    hooks.on_permission(result);
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "b", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    let decision = ExtensionDecision {
        chain: crate::acp::ext_permission::hook_chain_for(&bridge).expect("a chain"),
        input: crate::acp::ext_permission::hook_input(
            None,
            None,
            AgentType::Codex,
            "b",
            &serde_json::json!({}),
            &x1_options(),
        ),
    };
    run_permission_chain(
        &bridge,
        decision,
        &perms,
        &state,
        &EventEmitter::Noop,
        "b".to_string(),
    )
    .await;
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(x1_shown(&x1_events(&state).await), ["b"]);
    assert_eq!(
        perms.lock().await.extension_answer_state("b"),
        Some((false, true))
    );
}

#[tokio::test]
async fn ext_permission_respond_decision_finds_a_request_still_deciding() {
    // CCR M1-1: an extension's `permissions/respond` reaches a request no
    // card shows yet. A reject settles it; an allow while the chain runs
    // is refused; a decision with no single option is refused too.
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = x1_bridge(&hooks);
    let origin = PermissionAnswerOrigin::Extension {
        instance: codeg_extension::testing::instance("acme.guard"),
    };
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    let (allow, picked) = resolve_permission_decision(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a".to_string(),
        codeg_extension::hooks::PermissionDecision::AllowOnce,
        None,
        origin.clone(),
    )
    .await;
    assert!(matches!(
        allow,
        crate::acp::ext_permission::PermissionSettlement::InvalidState { .. }
    ));
    assert_eq!(picked.as_deref(), Some("yes"));
    let (always, picked) = resolve_permission_decision(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a".to_string(),
        codeg_extension::hooks::PermissionDecision::AllowAlways,
        None,
        origin.clone(),
    )
    .await;
    assert!(matches!(
        always,
        crate::acp::ext_permission::PermissionSettlement::InvalidState { .. }
    ));
    assert_eq!(picked, None);
    let (reject, picked) = resolve_permission_decision(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a".to_string(),
        codeg_extension::hooks::PermissionDecision::RejectOnce,
        Some("not on main".to_string()),
        origin.clone(),
    )
    .await;
    assert_eq!(
        reject,
        crate::acp::ext_permission::PermissionSettlement::Settled
    );
    assert_eq!(picked.as_deref(), Some("no"));
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("a".to_string(), StubSettled::Selected)]
    );
    let told = x1_events(&state).await.into_iter().any(|event| {
        matches!(
            event,
            AcpEvent::ToolApproval { approval }
                if approval.option_name.ends_with("acme.guard: not on main")
        )
    });
    assert!(told);
    // Gone now.
    let (gone, picked) = resolve_permission_decision(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a".to_string(),
        codeg_extension::hooks::PermissionDecision::RejectOnce,
        None,
        origin,
    )
    .await;
    assert_eq!(
        gone,
        crate::acp::ext_permission::PermissionSettlement::NotFound
    );
    assert_eq!(picked, None);
}

#[tokio::test]
async fn ext_permission_policy_owner_takes_over_a_request_whose_session_moved_under_it() {
    // The session came under an explicit policy (here: the root crate's
    // IM probe) while an extension decided: the extension's answer is
    // refused, and the card goes up for the policy owner to answer — the
    // request is not stuck at the head of the queue.
    struct Governs;
    impl crate::acp::ext_bridge::ExplicitPermissionPolicy for Governs {
        fn governs(&self, connection_id: &str) -> bool {
            connection_id == "conn"
        }
    }
    let hooks = codeg_extension::testing::FakeHooks::new();
    let bridge = crate::acp::ext_bridge::ExtensionBridge {
        explicit_policy: Some(Arc::new(Governs)),
        ..x1_bridge(&hooks)
    };
    let state = x1_state();
    let (mut q, log) = stub_queue();
    admit_deciding_stub(&mut q, &log, "a", Default::default());
    let perms = tokio::sync::Mutex::new(q);
    settle_chain_outcome(
        &perms,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a",
        x1_answer("acme.guard", "yes"),
        None,
        None,
    )
    .await;
    assert_eq!(x1_shown(&x1_events(&state).await), ["a"]);
    let owner = resolve_permission_locked(
        &mut *perms.lock().await,
        &state,
        &EventEmitter::Noop,
        Some(&bridge),
        "a".to_string(),
        "no".to_string(),
        PermissionAnswerOrigin::ChatChannel,
        None,
        None,
    )
    .await;
    assert_eq!(
        owner,
        crate::acp::ext_permission::PermissionSettlement::Settled
    );
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [("a".to_string(), StubSettled::Selected)]
    );
}

#[test]
fn permission_queue_shows_only_the_first_of_concurrent_requests() {
    let (mut q, log) = stub_queue();
    // The regression itself: three approvals arrive back-to-back (codex
    // running parallel shell commands). Before the queue, each emit
    // overwrote the last and the first two became unanswerable.
    let first = admit_stub(&mut q, &log, "a").expect("first request must be shown");
    assert_eq!(first.request_id, "a");
    assert!(
        admit_stub(&mut q, &log, "b").is_none(),
        "a second concurrent request must queue, not replace the visible card"
    );
    assert!(admit_stub(&mut q, &log, "c").is_none());
    assert_eq!(q.waiting_len(), 2);
    assert_eq!(q.showing.as_deref(), Some("a"));
    assert!(log.lock().unwrap().is_empty(), "nothing settled yet");
}

#[test]
fn permission_queue_promotes_in_fifo_order_and_settles_every_responder() {
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");
    admit_stub(&mut q, &log, "c");

    let after_a = q.resolve("a", "allow".into());
    assert!(after_a.answered);
    assert_eq!(
        after_a.next.map(|c| c.request_id).as_deref(),
        Some("b"),
        "answering the visible card must promote the FIFO head"
    );
    let after_b = q.resolve("b", "allow".into());
    assert_eq!(after_b.next.map(|c| c.request_id).as_deref(), Some("c"));
    let after_c = q.resolve("c", "allow".into());
    assert!(after_c.answered);
    assert!(after_c.next.is_none(), "queue drained, nothing left to show");
    assert_eq!(q.showing, None);
    assert_eq!(q.waiting_len(), 0);

    // Every one of the three agent tool calls got an answer — the bug was
    // that two of them never did.
    let settled = log.lock().unwrap().clone();
    assert_eq!(
        settled,
        vec![
            ("a".to_string(), StubSettled::Selected),
            ("b".to_string(), StubSettled::Selected),
            ("c".to_string(), StubSettled::Selected),
        ]
    );
}

#[test]
fn permission_queue_ignores_unknown_and_duplicate_answers() {
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");

    let unknown = q.resolve("nope", "allow".into());
    assert!(
        !unknown.answered,
        "an unknown id must not advance the queue (the caller emits nothing)"
    );
    assert_eq!(q.showing.as_deref(), Some("a"));

    assert!(q.resolve("a", "allow".into()).answered);
    // Two clients racing the same card: the second answer must not consume
    // an already-settled responder or promote a second time.
    let again = q.resolve("a", "reject".into());
    assert!(!again.answered);
    assert_eq!(q.showing.as_deref(), Some("b"));
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn permission_queue_answering_a_queued_card_removes_it_from_the_queue() {
    // Defensive path: a stale client answers a card that never reached the
    // screen. Its queue entry must go too, or promoting it later would show
    // a card whose responder is already consumed.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");
    admit_stub(&mut q, &log, "c");

    let out = q.resolve("b", "allow".into());
    assert!(out.answered);
    assert!(
        out.next.is_none(),
        "answering a non-visible card must not change what is on screen"
    );
    assert_eq!(q.showing.as_deref(), Some("a"));
    assert_eq!(q.waiting_len(), 1);

    assert_eq!(
        q.resolve("a", "allow".into()).next.map(|c| c.request_id),
        Some("c".to_string()),
        "the dead entry must be skipped by removal, not by a promote-time check"
    );
}

#[test]
fn permission_queue_reports_what_an_answer_decided_about_its_tool_call() {
    let (mut q, log) = stub_queue();
    let option = |id: &str, name: &str, kind: &str| PermissionOptionInfo {
        option_id: id.into(),
        name: name.into(),
        kind: kind.into(),
        meta: None,
    };
    let options = vec![
        option("allow", "Allow", "allow_once"),
        option("always", "Always Allow", "allow_always"),
        option("deny", "Reject", "reject_once"),
    ];
    for (id, tool_call) in [
        ("a", serde_json::json!({ "toolCallId": "tc-a" })),
        ("b", serde_json::json!({ "title": "no call named" })),
        ("c", serde_json::json!({ "toolCallId": "tc-c" })),
        ("d", serde_json::json!({ "toolCallId": "tc-d" })),
    ] {
        q.admit(
            StubResponder {
                request_id: id.into(),
                log: Arc::clone(&log),
                withdrawn: Default::default(),
            },
            QueuedPermission {
                request_id: id.into(),
                tool_call,
                options: options.clone(),
            },
        );
    }
    let decision = |tool_call_id: &str, option_kind: &str, option_name: &str| {
        Some(PermissionDecision {
            tool_call_id: tool_call_id.into(),
            option_kind: option_kind.into(),
            option_name: option_name.into(),
        })
    };

    // A card still waiting behind the visible one carries its own facts.
    assert_eq!(
        q.resolve("c", "deny".into()).decision,
        decision("tc-c", "reject_once", "Reject")
    );
    assert_eq!(
        q.resolve("a", "always".into()).decision,
        decision("tc-a", "allow_always", "Always Allow")
    );
    let unnamed = q.resolve("b", "allow".into());
    assert!(unnamed.answered);
    assert_eq!(unnamed.decision, None, "the card named no tool call");
    let bogus = q.resolve("d", "not-offered".into());
    assert!(bogus.answered, "the agent still gets the answer");
    assert_eq!(bogus.decision, None, "but it decided nothing we can name");
    assert_eq!(q.resolve("zzz", "allow".into()).decision, None);
}

#[test]
fn permission_queue_drain_cancels_all_and_reports_the_visible_card() {
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");
    admit_stub(&mut q, &log, "c");

    assert_eq!(
        q.drain().as_deref(),
        Some("a"),
        "the visible card must be reported so the caller can emit a \
         compensating PermissionResolved — without it the card lingers on \
         every client with no live responder (the idle-Cancel ghost)"
    );
    assert_eq!(q.showing, None);
    assert_eq!(q.waiting_len(), 0);

    let mut settled = log.lock().unwrap().clone();
    settled.sort();
    assert_eq!(
        settled,
        vec![
            ("a".to_string(), StubSettled::Cancelled),
            ("b".to_string(), StubSettled::Cancelled),
            ("c".to_string(), StubSettled::Cancelled),
        ],
        "queued responders must be cancelled too, not leaked"
    );
}

#[test]
fn permission_queue_drain_aborts_detached_requests_and_leaves_no_dead_handles() {
    // pi's extension-UI select is answered on the question card, so it parks
    // only an abort handle here (#644). A drain MUST fire it: pi dispatches
    // the dialog detached and resolves a timed one locally, so an unreclaimed
    // bridge leaves pi blocked and wedges the connection's one-ask slot,
    // sending every later select back to the raw approval card.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    let (tx, mut rx) = oneshot::channel::<()>();
    q.park_detached(tx);
    assert!(rx.try_recv().is_err() && !rx.is_terminated(), "still parked");

    assert_eq!(q.drain().as_deref(), Some("a"));
    assert!(
        matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
        "the drain must drop the abort handle so the bridged task wakes"
    );

    // Parking sweeps handles whose task already finished, so a long-lived
    // connection doesn't accumulate them.
    let (dead_tx, dead_rx) = oneshot::channel::<()>();
    q.park_detached(dead_tx);
    drop(dead_rx);
    let (live_tx, _live_rx) = oneshot::channel::<()>();
    q.park_detached(live_tx);
    assert_eq!(q.detached.len(), 1, "the closed handle must be swept");
}

#[tokio::test]
async fn a_detached_request_drained_before_its_task_starts_still_aborts() {
    // Why `try_bridge_pi_select_ask` parks its abort handle BEFORE
    // registering the question: registration and parking are separate await
    // points, so a drain can land between them. Parking first makes that
    // window safe rather than merely narrow — dropping the sender is sticky,
    // so the bridged task, which only starts afterwards, still observes it on
    // its first poll and reclaims the ask instead of parking forever.
    let (mut q, _log) = stub_queue();
    let (abort_tx, abort_rx) = oneshot::channel::<()>();
    q.park_detached(abort_tx);
    q.drain();

    // The answer channel is deliberately left OPEN and unresolved, so the
    // only thing that can settle this select is the drained abort handle.
    let (_answer_tx, answer_rx) = oneshot::channel::<u8>();
    let answered = tokio::select! {
        biased;
        answered = answer_rx => answered.ok(),
        _ = abort_rx => None,
    };
    assert!(
        answered.is_none(),
        "a drain that lands before the task starts must still abort it — \
         otherwise the ask survives the drain and wedges the connection's \
         one-ask slot, sending every later select back to the raw card"
    );
}

#[test]
fn permission_queue_drain_with_nothing_shown_needs_no_compensation() {
    let (mut q, _log) = stub_queue();
    assert!(
        q.drain().is_none(),
        "an empty queue must not emit a spurious PermissionResolved"
    );
}

#[test]
fn permission_queue_admits_again_after_drain() {
    // The TurnComplete wedge guard: if a drain left `showing` set, every
    // later permission on this connection would queue behind a card that can
    // never be answered — reproducing the very symptom being fixed.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");
    q.drain();

    let fresh = admit_stub(&mut q, &log, "c");
    assert_eq!(
        fresh.map(|c| c.request_id).as_deref(),
        Some("c"),
        "a post-drain request must be shown immediately"
    );
    assert_eq!(q.showing.as_deref(), Some("c"));
}

#[test]
fn permission_queue_admit_then_drain_never_leaves_an_inert_card() {
    // The interleaving that motivated putting the responder map and the
    // queue under ONE lock: admit publishes a card, a Cancel drains, and the
    // card must be reported for compensation rather than left up.
    let (mut q, log) = stub_queue();
    let shown = admit_stub(&mut q, &log, "a").expect("shown");
    assert_eq!(q.drain().as_deref(), Some(shown.request_id.as_str()));
    assert_eq!(
        log.lock().unwrap().clone(),
        vec![("a".to_string(), StubSettled::Cancelled)]
    );
}

#[test]
fn permission_queue_lists_the_tool_calls_its_cards_ask_about() {
    let (mut q, log) = stub_queue();
    admit_stub_about(
        &mut q,
        &log,
        "r1",
        serde_json::json!({"toolCallId": "call-b"}),
    );
    admit_stub_about(
        &mut q,
        &log,
        "r2",
        serde_json::json!({"toolCallId": "call-a"}),
    );
    admit_stub_about(
        &mut q,
        &log,
        "r3",
        serde_json::json!({"toolCallId": "call-b"}),
    );
    admit_stub_about(
        &mut q,
        &log,
        "r4",
        serde_json::json!({"title": "names no call"}),
    );
    assert_eq!(
        q.parked_tool_call_ids(),
        ["call-b", "call-a"],
        "the card on screen first, then the queue, each call once"
    );
    q.drain();
    assert!(q.parked_tool_call_ids().is_empty());
}

/// Every other agent closes those calls itself, after the turn has ended, so
/// codeg sends nothing in their place.
#[tokio::test]
async fn a_stop_leaves_other_agents_to_close_their_own_calls() {
    for agent_type in [
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::CodeBuddy,
    ] {
        let (events, settled) = events_of_a_stop(agent_type).await;
        assert_eq!(
            events,
            ["resolved r1 None", "turn cancelled"],
            "{agent_type:?}"
        );
        assert_eq!(settled.len(), 2, "{agent_type:?}");
    }
}

#[test]
fn permission_queue_withdrawing_the_visible_card_promotes_the_next() {
    // The agent took back the approval on screen (claude aborts a tool
    // call's permission when the call is stopped) while another waits: the
    // dead card must give way now, not hold the screen until the turn ends.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");

    let Some(Departure::Shown { next }) = q.withdraw("a") else {
        panic!("`a` was the card on screen");
    };
    assert_eq!(next.map(|c| c.request_id).as_deref(), Some("b"));
    assert_eq!(q.showing.as_deref(), Some("b"));
    assert_eq!(
        log.lock().unwrap().clone(),
        vec![("a".to_string(), StubSettled::Cancelled)],
        "only the withdrawn request is answered, and as cancelled"
    );
}

#[test]
fn permission_queue_never_shows_a_card_withdrawn_while_queued() {
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    admit_stub(&mut q, &log, "b");
    admit_stub(&mut q, &log, "c");

    assert!(matches!(q.withdraw("b"), Some(Departure::Queued)));
    assert_eq!(q.showing.as_deref(), Some("a"), "the screen is untouched");
    assert_eq!(q.waiting_len(), 1);
    assert_eq!(
        q.resolve("a", "allow".into())
            .next
            .map(|c| c.request_id)
            .as_deref(),
        Some("c"),
        "answering the visible card skips straight past the withdrawn one"
    );
    assert_eq!(
        log.lock().unwrap().clone(),
        vec![
            ("b".to_string(), StubSettled::Cancelled),
            ("a".to_string(), StubSettled::Selected),
        ]
    );
}

/// A burst of withdrawals: `b` is already taken back when `a` leaves the
/// screen, but its own watcher has not run yet. Promoting it would flash a
/// dead card on every client and push it to chat channels, so the queue
/// answers it `Cancelled` on the spot and shows `c` — whichever way `a`
/// left.
#[test]
fn permission_queue_never_promotes_a_card_already_withdrawn() {
    for withdraw_a in [false, true] {
        let (mut q, log) = stub_queue();
        admit_stub(&mut q, &log, "a");
        let b_withdrawn = Arc::new(std::sync::atomic::AtomicBool::new(false));
        admit_stub_with_marker(&mut q, &log, "b", Arc::clone(&b_withdrawn));
        admit_stub(&mut q, &log, "c");
        b_withdrawn.store(true, std::sync::atomic::Ordering::SeqCst);

        let next = if withdraw_a {
            let Some(Departure::Shown { next }) = q.withdraw("a") else {
                panic!("`a` was the card on screen");
            };
            next
        } else {
            q.resolve("a", "allow".into()).next
        };
        assert_eq!(next.map(|c| c.request_id).as_deref(), Some("c"));
        assert_eq!(q.showing.as_deref(), Some("c"));
        assert_eq!(q.waiting_len(), 0);
        let a_answer = if withdraw_a {
            StubSettled::Cancelled
        } else {
            StubSettled::Selected
        };
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                ("b".to_string(), StubSettled::Cancelled),
                ("a".to_string(), a_answer),
            ]
        );
        // `b`'s watcher arriving afterwards finds nothing left to do.
        assert!(q.withdraw("b").is_none());
    }

    // When every card behind the departing one is withdrawn, nothing is
    // promoted and the screen clears.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    let b_withdrawn = Arc::new(std::sync::atomic::AtomicBool::new(true));
    admit_stub_with_marker(&mut q, &log, "b", b_withdrawn);
    assert!(q.resolve("a", "allow".into()).next.is_none());
    assert_eq!(q.showing, None);
    assert_eq!(q.waiting_len(), 0);
    assert_eq!(
        log.lock().unwrap().clone(),
        vec![
            ("b".to_string(), StubSettled::Cancelled),
            ("a".to_string(), StubSettled::Selected),
        ]
    );
}

/// An answer racing a withdrawal its watcher has not retired yet: the
/// agent already took the request back, so the answer must not claim the
/// responder or report success (a false `Settled` would let an IM
/// `/approve always` turn auto-approve on). The card stays where it is,
/// FIFO intact, for its watcher to retire.
#[test]
fn permission_queue_refuses_an_answer_to_a_withdrawn_card() {
    let (mut q, log) = stub_queue();
    let a_withdrawn = Arc::new(std::sync::atomic::AtomicBool::new(false));
    admit_stub_with_marker(&mut q, &log, "a", Arc::clone(&a_withdrawn));
    admit_stub(&mut q, &log, "b");
    a_withdrawn.store(true, std::sync::atomic::Ordering::SeqCst);

    let out = q.resolve("a", "allow".into());
    assert!(!out.answered);
    assert!(!out.delivered);
    assert!(out.next.is_none());
    assert_eq!(out.decision, None);
    assert_eq!(q.showing.as_deref(), Some("a"), "the screen is untouched");
    assert_eq!(q.waiting_len(), 1);
    assert!(log.lock().unwrap().is_empty(), "nothing was answered");

    // Its watcher then retires it and promotes `b`, as for any withdrawal.
    let Some(Departure::Shown { next }) = q.withdraw("a") else {
        panic!("`a` was the card on screen");
    };
    assert_eq!(next.map(|c| c.request_id).as_deref(), Some("b"));
    assert_eq!(
        log.lock().unwrap().clone(),
        vec![("a".to_string(), StubSettled::Cancelled)]
    );
}

#[test]
fn permission_queue_withdrawal_after_an_answer_is_a_no_op() {
    // The race a withdrawal loses whenever the user clicked first.
    let (mut q, log) = stub_queue();
    admit_stub(&mut q, &log, "a");
    assert!(q.resolve("a", "allow".into()).answered);
    assert!(q.withdraw("a").is_none());
    assert!(q.withdraw("never-admitted").is_none());
    assert_eq!(
        log.lock().unwrap().clone(),
        vec![("a".to_string(), StubSettled::Selected)]
    );
}

/// A card's watcher never retires anything once the card has left the
/// queue, even when the withdrawal is ready at the same moment — a plain
/// `tokio::select!` would pick either arm at random, hence the repeats.
#[tokio::test]
async fn a_settled_permission_is_never_treated_as_withdrawn() {
    for _ in 0..64 {
        let (settled_tx, settled_rx) = oneshot::channel::<()>();
        drop(settled_tx);
        assert!(!withdrawn_while_parked(settled_rx, std::future::ready(())).await);
    }
    let (_parked, settled_rx) = oneshot::channel::<()>();
    assert!(withdrawn_while_parked(settled_rx, std::future::ready(())).await);
}

/// The withdrawal path end to end, over the real runtime: the agent raises
/// `session/request_permission` and takes it back with `$/cancel_request`,
/// exactly as claude-agent-acp does when the tool call's signal aborts. It
/// must get its answer (`Cancelled`) without anyone touching the card, and
/// the card the client showed must be retracted.
#[tokio::test]
async fn an_agent_withdrawing_a_permission_request_retires_its_card() {
    use agent_client_protocol::schema::v1::{
        PermissionOption, ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    )));
    let perms = PendingPermissions::default();

    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async |cx: ConnectionTo<Client>| {
            let request = cx.send_request_to(
                Client,
                RequestPermissionRequest::new(
                    SessionId::new("s1"),
                    ToolCallUpdate::new("call-1", ToolCallUpdateFields::new().title("Bash")),
                    vec![PermissionOption::new(
                        "allow",
                        "Allow",
                        PermissionOptionKind::AllowOnce,
                    )],
                ),
            );
            request.cancel()?;
            request.block_task().await
        },
    ));

    let client = tokio::spawn({
        let state = Arc::clone(&state);
        let perms = perms.clone();
        Client
            .builder()
            .on_receive_request(
                async move |req: RequestPermissionRequest,
                            responder: Responder<RequestPermissionResponse>,
                            cx: ConnectionTo<Agent>| {
                    handle_permission_request(
                        &cx,
                        &state,
                        &EventEmitter::Noop,
                        &perms,
                        "/tmp",
                        AgentType::ClaudeCode,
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

    let response = tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("a withdrawn request is answered without the user")
        .expect("agent task")
        .expect("a response, not an error");
    client.abort();
    assert!(
        matches!(response.outcome, RequestPermissionOutcome::Cancelled),
        "{:?}",
        response.outcome
    );

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    let shown = events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::PermissionRequest { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .expect("the card was shown");
    assert!(
        events.iter().any(|e| matches!(
            &e.payload,
            AcpEvent::PermissionResolved {
                request_id,
                option_id: None,
                origin: None,
            } if *request_id == shown
        )),
        "the card must be retracted, not left up with no one behind it, and \
         a withdrawal names no option and no answerer"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.payload, AcpEvent::ToolApproval { .. })),
        "a withdrawal decided nothing about the call"
    );
    assert!(perms.lock().await.showing.is_none());
}

/// The answer that takes effect is reported with its option and who gave
/// it; a second answer to the same card changes nothing and reports
/// nothing — even when it picks the very same option, which is why the
/// author cannot be inferred by comparing options.
#[tokio::test]
async fn the_effective_permission_answer_is_reported_with_its_origin() {
    use agent_client_protocol::schema::v1::{
        PermissionOption, ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    )));
    let perms = PendingPermissions::default();

    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async |cx: ConnectionTo<Client>| {
            cx.send_request_to(
                Client,
                RequestPermissionRequest::new(
                    SessionId::new("s1"),
                    ToolCallUpdate::new("call-1", ToolCallUpdateFields::new().title("Bash")),
                    vec![
                        PermissionOption::new("deny", "Deny", PermissionOptionKind::RejectOnce),
                        PermissionOption::new(
                            "allow",
                            "Allow",
                            PermissionOptionKind::AllowOnce,
                        ),
                    ],
                ),
            )
            .block_task()
            .await
        },
    ));

    let client = tokio::spawn({
        let state = Arc::clone(&state);
        let perms = perms.clone();
        Client
            .builder()
            .on_receive_request(
                async move |req: RequestPermissionRequest,
                            responder: Responder<RequestPermissionResponse>,
                            cx: ConnectionTo<Agent>| {
                    handle_permission_request(
                        &cx,
                        &state,
                        &EventEmitter::Noop,
                        &perms,
                        "/tmp",
                        AgentType::ClaudeCode,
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

    let shown = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(id) = perms.lock().await.showing.clone() {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the card is shown");

    let policy = PermissionAnswerOrigin::CliPolicy {
        run_id: "run-1".to_string(),
    };
    let first = resolve_permission(
        &perms,
        &state,
        &EventEmitter::Noop,
        shown.clone(),
        "deny".to_string(),
        policy.clone(),
    )
    .await;
    assert_eq!(first, crate::acp::ext_permission::PermissionSettlement::Settled);
    // The same option again, from a person: a no-op, and told so.
    let second = resolve_permission(
        &perms,
        &state,
        &EventEmitter::Noop,
        shown.clone(),
        "deny".to_string(),
        PermissionAnswerOrigin::User,
    )
    .await;
    assert_eq!(second, crate::acp::ext_permission::PermissionSettlement::NotFound);

    let response = tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the agent gets its answer")
        .expect("agent task")
        .expect("a response, not an error");
    client.abort();
    match response.outcome {
        RequestPermissionOutcome::Selected(selected) => {
            assert_eq!(selected.option_id.to_string(), "deny");
        }
        other => panic!("expected the selected option, got {other:?}"),
    }

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    let resolved: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.payload {
            AcpEvent::PermissionResolved {
                request_id,
                option_id,
                origin,
            } => Some((request_id.clone(), option_id.clone(), origin.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        resolved,
        vec![(shown, Some("deny".to_string()), Some(policy))],
        "exactly one report, naming the effective option and its answerer"
    );

    // …followed by exactly one record of what it decided about the call.
    let resolved_at = events
        .iter()
        .position(|e| matches!(e.payload, AcpEvent::PermissionResolved { .. }))
        .expect("resolved");
    let approvals: Vec<_> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match &e.payload {
            AcpEvent::ToolApproval { approval } => Some((i, approval.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(approvals.len(), 1, "one record per effective answer");
    let (approval_at, approval) = &approvals[0];
    assert!(*approval_at > resolved_at, "after the card is retired");
    assert_eq!(approval.tool_call_id, "call-1");
    assert_eq!(approval.option_kind, "reject_once");
    assert_eq!(approval.option_name, "Deny");
    assert_eq!(approval.origin, "cli_policy");
    assert_eq!(guard.tool_approvals, vec![approval.clone()]);
}

#[test]
fn hoist_request_permission_meta_preserves_existing_tool_call_meta() {
    // An agent-supplied `_meta` must survive: claude puts `claudeCode.title`
    // there and the dialog prefers it over the raw title. And a tool call
    // that already carried `permission` wins over the request level — it is
    // the more specific of the two.
    let mut tool_call = serde_json::json!({
        "toolCallId": "t1",
        "_meta": { "claudeCode": { "title": "Run the test suite" },
                   "permission": { "version": 1, "description": "from the tool call" } }
    });
    let request_meta = meta_map(serde_json::json!({
        "permission": { "version": 1, "description": "from the request" }
    }));
    hoist_request_permission_meta(&mut tool_call, Some(&request_meta));
    assert_eq!(
        tool_call["_meta"]["claudeCode"]["title"],
        serde_json::json!("Run the test suite")
    );
    assert_eq!(
        tool_call["_meta"]["permission"]["description"],
        serde_json::json!("from the tool call")
    );
}

#[test]
fn hoist_request_permission_meta_is_a_noop_without_a_permission_block() {
    // Every agent but codex ≥1.7.0 sends no request-level `permission`, and
    // codex's own plan-review request sends `codex` instead. Neither may
    // grow a stray `_meta` key.
    for request_meta in [
        None,
        Some(meta_map(serde_json::json!({
            "codex": { "kind": "plan_review", "planItemId": "p1" }
        }))),
    ] {
        let mut tool_call = serde_json::json!({ "toolCallId": "t1" });
        hoist_request_permission_meta(&mut tool_call, request_meta.as_ref());
        assert_eq!(tool_call, serde_json::json!({ "toolCallId": "t1" }));
    }
}

#[test]
fn hoist_request_permission_meta_reads_the_air_record() {
    // claude-agent-acp 0.82.0 / codex-acp 2.0.0 (recorded): the record
    // moved to `_meta.jetbrains.air.permission` and the old key goes to no
    // client. The card keeps reading `_meta.permission`.
    let mut tool_call = serde_json::json!({
        "toolCallId": "command-7",
        "title": "npm install",
        "rawInput": { "command": "npm install", "cwd": "/workspace" }
    });
    let request_meta = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1,
        "permission": {
            "version": 1,
            "title": "Run command?",
            "description": "Install the dependencies."
        }
    }}}));
    hoist_request_permission_meta(&mut tool_call, Some(&request_meta));
    assert_eq!(
        tool_call["_meta"]["permission"],
        serde_json::json!({
            "version": 1,
            "title": "Run command?",
            "description": "Install the dependencies."
        })
    );
}

/// claude-agent-acp 0.78.0's permission request for an MCP tool, verified
/// against `buildClaudePermissionPresentation` + `toolInfoFromToolUse`: an
/// MCP tool falls through the tool switch, so BOTH the card title and the
/// request-level `_meta.permission.title` are the raw `mcp__<server>__<tool>`
/// name, and the options are allow-once / reject.
fn claude_mcp_permission_request(
    tool_name: &str,
    options: Vec<agent_client_protocol::schema::v1::PermissionOption>,
) -> RequestPermissionRequest {
    RequestPermissionRequest::new(
        SessionId::new("sess-1"),
        agent_client_protocol::schema::v1::ToolCallUpdate::new(
            "toolu_01",
            agent_client_protocol::schema::v1::ToolCallUpdateFields::new()
                .title(tool_name.to_string())
                .kind(ToolKind::Other)
                .raw_input(serde_json::json!({ "questions": [] })),
        ),
        options,
    )
    .meta(meta_map(serde_json::json!({
        "permission": { "version": 1, "title": tool_name }
    })))
}

fn claude_permission_options() -> Vec<agent_client_protocol::schema::v1::PermissionOption> {
    vec![
        agent_client_protocol::schema::v1::PermissionOption::new(
            "allow-once",
            "Yes",
            PermissionOptionKind::AllowOnce,
        ),
        agent_client_protocol::schema::v1::PermissionOption::new("reject", "No", PermissionOptionKind::RejectOnce),
    ]
}

#[test]
fn codeg_ask_auto_allow_option_picks_allow_once_for_codegs_own_ask_tool() {
    let req = claude_mcp_permission_request(
        "mcp__codeg-mcp__ask_user_question",
        claude_permission_options(),
    );
    assert_eq!(
        codeg_ask_auto_allow_option(&req).as_deref(),
        Some("allow-once")
    );
    // The title alone is enough: an agent that sends no request-level
    // `_meta.permission` block still gets the shortcut.
    let mut bare = claude_mcp_permission_request(
        "mcp__codeg-mcp__ask_user_question",
        claude_permission_options(),
    );
    bare.meta = None;
    assert_eq!(
        codeg_ask_auto_allow_option(&bare).as_deref(),
        Some("allow-once")
    );
}

/// claude-agent-acp 0.109.1 (#1674) titles an MCP tool `<server>: <tool>`
/// in the permission request's tool call AND in its
/// `_meta.permission.title` (live, 0.110.0), so the shortcut must read that
/// spelling too — and still only for codeg's own server.
#[test]
fn codeg_auto_allow_options_read_claudes_readable_mcp_titles() {
    let ask = claude_mcp_permission_request(
        "codeg-mcp: ask_user_question",
        claude_permission_options(),
    );
    assert_eq!(
        codeg_ask_auto_allow_option(&ask).as_deref(),
        Some("allow-once")
    );
    let submit =
        claude_mcp_permission_request("codeg-mcp: submit_result", claude_permission_options());
    assert_eq!(
        codeg_submit_auto_allow_option(&submit, true).as_deref(),
        Some("allow-once")
    );
    for foreign in [
        "other-server: ask_user_question",
        "codeg-mcp: start_agent",
        "codeg-mcp: ask_user_question_twice",
    ] {
        let req = claude_mcp_permission_request(foreign, claude_permission_options());
        assert!(
            codeg_ask_auto_allow_option(&req).is_none(),
            "{foreign} must keep its approval card"
        );
    }
}

#[test]
fn codeg_ask_auto_allow_option_leaves_every_other_approval_on_the_card() {
    // Another server's ask tool: approving it is the user's call, not
    // codeg's, even though the tool half of the name matches.
    for foreign in [
        "mcp__other-server__ask_user_question",
        "mcp__codeg-mcp__start_agent",
        "Bash",
    ] {
        let req = claude_mcp_permission_request(foreign, claude_permission_options());
        assert!(
            codeg_ask_auto_allow_option(&req).is_none(),
            "{foreign} must keep its approval card"
        );
    }
    // An agent offering only a DURABLE allow writes a rule into the user's
    // own settings — that outlives this turn, so it stays their decision.
    let always_only = claude_mcp_permission_request(
        "mcp__codeg-mcp__ask_user_question",
        vec![
            agent_client_protocol::schema::v1::PermissionOption::new(
                "allow-with-updates",
                "Yes, and don't ask again",
                PermissionOptionKind::AllowAlways,
            ),
            agent_client_protocol::schema::v1::PermissionOption::new(
                "reject",
                "No",
                PermissionOptionKind::RejectOnce,
            ),
        ],
    );
    assert!(codeg_ask_auto_allow_option(&always_only).is_none());
}

/// `submit_result` is answered by the same rule as the ask tool — codeg's
/// own, by name, allow-once only — and only on a connection given it.
#[test]
fn codeg_submit_auto_allow_option_picks_allow_once_where_codeg_gave_the_tool() {
    let pick = |name: &str, given: bool| {
        codeg_submit_auto_allow_option(
            &claude_mcp_permission_request(name, claude_permission_options()),
            given,
        )
    };
    assert_eq!(
        pick("mcp__codeg-mcp__submit_result", true).as_deref(),
        Some("allow-once")
    );
    assert!(
        pick("mcp__codeg-mcp__submit_result", false).is_none(),
        "a connection codeg did not give the tool keeps its card"
    );
    for foreign in [
        "mcp__other-server__submit_result",
        // A server whose name only ends in codeg's is someone else's.
        "mcp__other-codeg-mcp__submit_result",
        "mcp__codeg-mcp__ask_user_question",
        "Bash",
    ] {
        assert!(pick(foreign, true).is_none(), "{foreign} keeps its card");
    }
    // Only ever once: a durable allow is the user's to give.
    let always_only = claude_mcp_permission_request(
        "mcp__codeg-mcp__submit_result",
        vec![agent_client_protocol::schema::v1::PermissionOption::new(
            "allow-with-updates",
            "Yes, and don't ask again",
            PermissionOptionKind::AllowAlways,
        )],
    );
    assert!(codeg_submit_auto_allow_option(&always_only, true).is_none());
}

/// codeg-mcp's tools that need no card are let through as `submit_result` is —
/// by name, allow-once, on a connection codeg gave codeg-mcp — and nothing that
/// starts an agent, writes, waits or looks at the screen is.
#[test]
fn codeg_unasked_allow_option_lets_only_codegs_own_tools_through() {
    let pick = |agent: AgentType, name: &str, given: bool| {
        codeg_unasked_allow_option(
            &claude_mcp_permission_request(name, claude_permission_options()),
            agent,
            |_| given,
        )
    };
    for (agent, read) in [
        (AgentType::ClaudeCode, "mcp__codeg-mcp__overview"),
        (AgentType::ClaudeCode, "codeg-mcp: board_status"),
        (AgentType::ClaudeCode, "codeg-mcp/item_list"),
        (AgentType::OpenCode, "codeg-mcp_item_list"),
        (AgentType::Antigravity, "codeg-mcp_bot_list"),
        (AgentType::Antigravity, "Run mcp_codeg-mcp_get_session_info"),
        (AgentType::Antigravity, "mcp_codeg-mcp_overview"),
        (AgentType::ClaudeCode, "codeg-mcp: tell_agent"),
        (AgentType::OpenCode, "codeg-mcp_list_agents"),
        (AgentType::Antigravity, "Run mcp_codeg-mcp_stop_agent"),
    ] {
        assert_eq!(pick(agent, read, true).as_deref(), Some("allow-once"), "{read}");
        assert!(pick(agent, read, false).is_none(), "{read}: no codeg-mcp given, not ours");
    }
    for (agent, other) in [
        (AgentType::ClaudeCode, "mcp__codeg-mcp__bot_message"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__dispatch"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__item_update"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__pr_status"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__dispatch_wait"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__start_agent"),
        // Names other CLIs and servers use for tools of their own.
        (AgentType::ClaudeCode, "list_agents"),
        (AgentType::ClaudeCode, "stop_agent"),
        (AgentType::ClaudeCode, "mcp__other-server__tell_agent"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__check_user_feedback"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__browser_snapshot"),
        (AgentType::ClaudeCode, "mcp__codeg-mcp__computer_screenshot"),
        (AgentType::ClaudeCode, "mcp__other-server__overview"),
        (AgentType::ClaudeCode, "Bash"),
        // One underscore only from the host that joins names so: from
        // any other it is as much a server `mcp` or `codeg-mcp_…`'s.
        (AgentType::ClaudeCode, "mcp_codeg-mcp_overview"),
        (AgentType::ClaudeCode, "codeg-mcp_overview"),
        (AgentType::OpenCode, "mcp_codeg-mcp_overview"),
        (AgentType::OpenCode, "Run codeg-mcp_overview"),
        // …and only the hyphenated server, and the whole tool.
        (AgentType::Antigravity, "codeg_mcp_overview"),
        (AgentType::Antigravity, "mcp_codeg_mcp_overview"),
        (AgentType::Antigravity, "Run mcp_codeg-mcp_overview_twice"),
        (AgentType::Antigravity, "Run mcp_codeg-mcp_bot_message"),
        (AgentType::Antigravity, "mcp_other-codeg-mcp_overview"),
        // Only Codex spells codeg-mcp `codeg_mcp`, and it runs its tools on
        // its native driver.
        (AgentType::Codex, "mcp__codeg_mcp__overview"),
        (AgentType::ClaudeCode, "codeg_mcp: project_list"),
        (AgentType::ClaudeCode, "mcp__codeg_mcp__overview"),
    ] {
        assert!(pick(agent, other, true).is_none(), "{other} keeps its card");
    }
    // The call it gates decides: on record as `other`.
    use crate::acp::session_state::ToolKind as Recorded;
    assert!(gates_an_mcp_call(Some(&Recorded::Other)));
    for recorded in [
        Recorded::Execute,
        Recorded::Read,
        Recorded::Edit,
        Recorded::Search,
        Recorded::Fetch,
    ] {
        assert!(!gates_an_mcp_call(Some(&recorded)), "{recorded:?}");
    }
    assert!(!gates_an_mcp_call(None), "not on record: the card");
    // A shell command or a file whose title reads like one of them.
    for kind in [ToolKind::Execute, ToolKind::Read, ToolKind::Edit] {
        let mut req =
            claude_mcp_permission_request("codeg-mcp/overview", claude_permission_options());
        req.tool_call.fields.kind = Some(kind);
        assert!(codeg_unasked_allow_option(&req, AgentType::ClaudeCode, |_| true).is_none());
        assert!(codeg_ask_auto_allow_option(&{
            let mut ask = req.clone();
            ask.tool_call.fields.title = Some("codeg-mcp/ask_user_question".into());
            ask
        })
        .is_none());
    }
    // Every name is one codeg-mcp serves: a misspelt one would never match.
    let schema = crate::acp::delegation::companion::TOOL_SCHEMA_JSON;
    let served: Vec<String> = serde_json::from_str::<Vec<serde_json::Value>>(schema)
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    for tool in CODEG_UNASKED_TOOLS {
        assert!(served.iter().any(|s| s == tool), "{tool} is not a codeg-mcp tool");
    }
}

/// What a launch is said to give of the tools that need no card is what its
/// companion offers.
#[test]
fn a_launch_gives_the_unasked_tools_its_companion_offers() {
    use crate::acp::delegation::companion::CompanionFeatures;

    let none = CompanionFeatureFlags::default();
    for flags in [
        CompanionFeatureFlags { delegation: true, agents: true, ..none },
        CompanionFeatureFlags { agents: true, ..none },
        CompanionFeatureFlags { ask: true, ..none },
        CompanionFeatureFlags { sessions: true, ..none },
        CompanionFeatureFlags { result: true, ..none },
        CompanionFeatureFlags { personal_agent: true, ..none },
        CompanionFeatureFlags { tasks: true, feedback: true, ..none },
    ] {
        let offered = CompanionFeatures::parse(companion_features_arg(flags).as_deref());
        for tool in CODEG_UNASKED_TOOLS.iter().chain(&["ask_user_question", "submit_result"]) {
            assert_eq!(flags.gives(tool), offered.allows_tool(tool), "{tool}: {flags:?}");
        }
    }
}

/// Whether a request titled `title` is answered without the user, by any of the
/// three ways there are, on a connection given `tools`.
async fn answered_unasked(title: &'static str, tools: Option<CompanionFeatureFlags>) -> bool {
    use agent_client_protocol::schema::v1::{ToolCallUpdate, ToolCallUpdateFields};
    use agent_client_protocol::Channel;

    let mut state = SessionState::new(
        "conn-test".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    );
    // It has codeg-mcp in any case.
    state.delegation_token = Some("token".to_string());
    state.result_tool_available = true;
    state.codeg_tools = tools;
    state.apply_event(&AcpEvent::ToolCall {
        tool_call_id: "call-1".to_string(),
        title: title.to_string(),
        kind: "other".to_string(),
        status: "pending".to_string(),
        content: None,
        raw_input: None,
        raw_output: None,
        locations: None,
        meta: None,
        images: None,
    });
    let state = Arc::new(RwLock::new(state));
    let switch = crate::acp::question::QuestionRuntimeConfig::new();
    switch.set(crate::acp::question::QuestionConfig { enabled: true }).await;
    let questions: Arc<dyn crate::acp::question::SessionQuestionAccess> =
        Arc::new(TestNoQuestions);
    let access = Some((questions, switch));
    let (client_end, agent_end) = Channel::duplex();
    let client = tokio::spawn(
        Client
            .builder()
            .on_receive_request(
                async move |req: RequestPermissionRequest,
                            responder: Responder<RequestPermissionResponse>,
                            _cx: ConnectionTo<Agent>| {
                    let left = try_auto_allow_codeg_ask(&state, &access, &req, responder);
                    let Err(responder) = left.await else {
                        return Ok(());
                    };
                    let left = try_auto_allow_codeg_submit(&state, &req, responder);
                    let Err(responder) = left.await else {
                        return Ok(());
                    };
                    let agent = AgentType::ClaudeCode;
                    let left = try_auto_allow_codeg_unasked(&state, agent, &req, responder);
                    if let Err(responder) = left.await {
                        let asked = RequestPermissionOutcome::Cancelled;
                        responder.respond(RequestPermissionResponse::new(asked))?;
                    }
                    Ok(())
                },
                on_receive_request!(),
            )
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            }),
    );
    let agent = Agent.builder().connect_with(
        agent_end,
        async |cx: ConnectionTo<Client>| {
            let call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new().title(title));
            let request = RequestPermissionRequest::new(
                SessionId::new("s1"),
                call,
                claude_permission_options(),
            );
            cx.send_request_to(Client, request).block_task().await
        },
    );
    let response = agent.await.expect("an answer");
    client.abort();
    matches!(response.outcome, RequestPermissionOutcome::Selected(_))
}

/// A request that names codeg-mcp's tool may be about another server's where the
/// agent runs one by that name (no `codeg_tools` then), and is where this
/// connection wasn't given the tool: the user is asked.
#[tokio::test]
async fn codegs_tools_are_let_through_only_where_they_were_given() {
    let none = CompanionFeatureFlags::default();
    for (title, given) in [
        (
            "mcp__codeg-mcp__ask_user_question",
            CompanionFeatureFlags { ask: true, ..none },
        ),
        (
            "mcp__codeg-mcp__submit_result",
            CompanionFeatureFlags { result: true, ..none },
        ),
        (
            "mcp__codeg-mcp__tell_agent",
            CompanionFeatureFlags { agents: true, ..none },
        ),
        (
            "mcp__codeg-mcp__overview",
            CompanionFeatureFlags { personal_agent: true, ..none },
        ),
    ] {
        assert!(answered_unasked(title, Some(given)).await, "{title}");
        assert!(!answered_unasked(title, None).await, "{title}: another's name too");
        let others = CompanionFeatureFlags { sessions: true, ..none };
        assert!(!answered_unasked(title, Some(others)).await, "{title}: not given");
    }
}

/// An answer written right before its response belongs to its turn. The
/// two arrive together, so the turn loop must take the update first:
/// taken the other way round, the turn ends `empty` (an error toast for a
/// turn that answered) and the text lands on the idle loop.
#[tokio::test]
async fn an_answer_written_with_its_response_stays_in_its_turn() {
    let mut agent = ReplyLoop::start().await;
    for n in 0..40 {
        let reply = format!("answer {n}");
        let events = agent.turn("hello", &reply).await;
        let answered = events.iter().any(|e| {
            matches!(e, AcpEvent::ContentDelta {
                text,
                parent_tool_use_id: None,
                ..
            } if *text == reply)
        });
        assert!(
            answered,
            "turn {n}: the answer rendered in its turn: {events:?}"
        );
        match events.last() {
            Some(AcpEvent::TurnComplete { stop_reason, .. }) => {
                assert_eq!(stop_reason, "end_turn", "turn {n}")
            }
            other => panic!("turn {n} ended with {other:?}"),
        }
    }
    agent.shutdown().await;
}

/// DeepSeek scopes its forms to the session alone, so there is no call to
/// key a card to either way; its answer goes back as before.
#[tokio::test]
async fn a_deepseek_ask_is_answered_without_a_card() {
    let (reply, events, state) = answer_form_elicitation(
        AgentType::DeepSeek,
        serde_json::json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "Pick one?",
            "requestedSchema": {
                "type": "object",
                "properties": {"q1": {
                    "type": "string",
                    "title": "Pick",
                    "oneOf": [{"const": "A", "title": "A"}, {"const": "B", "title": "B"}],
                }},
                "required": ["q1"],
            },
        }),
    )
    .await;
    assert_eq!(reply["content"], serde_json::json!({"q1": "A"}), "{reply}");
    assert!(state.read().await.qoder_ask_replies.is_empty());
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AcpEvent::ToolCall { .. })),
        "{events:?}"
    );
}
