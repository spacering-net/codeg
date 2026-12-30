//! Tests of the `fork_rewind` area.

use super::*;
use crate::parsers::COMPACTION_SUMMARY_META_KEY;

/// A load's replayed compaction is history the shown transcript already
/// holds; only a custom agent's hydration, which has no other copy, keeps
/// it. Everything else in the replay is left to the drain as before.
#[test]
fn a_replayed_compaction_is_forwarded_only_while_hydrating() {
    let dialect = crate::acp::dialect::dialect_for(AgentType::ClaudeCode);
    let compaction = || {
        async_task_notif(serde_json::json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "cmp_1",
            "status": "completed",
            "summary": [{"type": "text", "text": "PROBE SUMMARY"}],
            "_meta": {"jetbrains": {"air": {"version": 1, "contextCompaction": {"version": 1}}}},
        }))
    };
    assert!(matches!(
        replayed_compaction(dialect, &compaction(), false),
        ReplayedCompaction::Drop
    ));
    assert!(matches!(
        replayed_compaction(dialect, &compaction(), true),
        ReplayedCompaction::Forward(ref event)
            if matches!(**event, AcpEvent::ToolCallUpdate { ref tool_call_id, .. } if tool_call_id == "cmp_1")
    ));
    let chunk = async_task_notif(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "hi"},
    }));
    for hydrating in [false, true] {
        assert!(matches!(
            replayed_compaction(dialect, &chunk, hydrating),
            ReplayedCompaction::NotCompaction
        ));
    }
}

/// What a custom agent's transcript takes of a compaction: ACP's own two
/// updates, as they came, and nothing else.
#[test]
fn a_compaction_update_goes_into_the_transcript_as_it_came() {
    let update = |kind: &str| {
        serde_json::json!({
            "sessionUpdate": kind,
            "compactionId": "cmp_1",
            "status": "completed",
            "content": {"type": "text", "text": "kept"},
        })
    };
    for kind in ["compaction_update", "compaction_summary_chunk"] {
        let frame = compaction_frame(&async_task_notif(update(kind))).expect(kind);
        assert_eq!(frame.session_id.0.as_ref(), "s");
        assert!(
            crate::parsers::acp_native::is_recorded_update(&frame.update),
            "{kind}"
        );
    }
    assert!(compaction_frame(&async_task_notif(update("agent_message_chunk"))).is_none());
}

/// A load's replay is read the way the live loops read a frame: the dialect's
/// own compaction first (forwarded only while hydrating, like any other), and
/// its internal frames dropped either way.
#[test]
fn a_replayed_frame_is_read_by_the_dialect_first() {
    use crate::acp::dialect::{AcpDialect, FrameFlag, RawFrame};
    struct Reads;
    impl AcpDialect for Reads {
        fn frame_flag(&self, flag: FrameFlag, frame: &RawFrame<'_>) -> bool {
            flag == FrameFlag::Internal && frame.params.pointer("/update/_meta/internal").is_some()
        }
        fn compaction_frame(&self, frame: &RawFrame<'_>) -> Option<AcpEvent> {
            frame.params.pointer("/update/_meta/compacted")?;
            Some(AcpEvent::SelectorsReady)
        }
    }
    let frame = |meta: serde_json::Value| {
        async_task_notif(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "hi"},
            "_meta": meta,
        }))
    };
    let compacted = frame(serde_json::json!({"compacted": true}));
    assert!(matches!(
        replayed_compaction(&Reads, &compacted, true),
        ReplayedCompaction::Forward(ref event) if matches!(**event, AcpEvent::SelectorsReady)
    ));
    assert!(matches!(
        replayed_compaction(&Reads, &compacted, false),
        ReplayedCompaction::Drop
    ));
    let internal = frame(serde_json::json!({"internal": true}));
    for hydrating in [false, true] {
        assert!(matches!(
            replayed_compaction(&Reads, &internal, hydrating),
            ReplayedCompaction::Drop
        ));
    }
    let plain = frame(serde_json::json!({}));
    assert!(matches!(
        replayed_compaction(&Reads, &plain, true),
        ReplayedCompaction::NotCompaction
    ));
}

/// A failed compaction's reason is a SIBLING of `status` on the wire but a
/// member of the card's payload, so it has to be folded in where the card
/// looks — otherwise the divider says "failed" with no reason.
#[test]
fn a_failed_compaction_carries_its_error_into_the_card_payload() {
    let event = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "cmp_2",
        "status": "failed",
        "error": "Codex ended the turn before compaction completed.",
    })))
    .expect("compaction event");
    let AcpEvent::ToolCallUpdate { meta, .. } = event else {
        panic!("expected a ToolCallUpdate");
    };
    assert_eq!(
        meta.as_ref()
            .and_then(|m| m.get("contextCompaction"))
            .and_then(|p| p.get("error"))
            .and_then(|v| v.as_str()),
        Some("Codex ended the turn before compaction completed.")
    );
}

/// The frame codex-acp 2.1.1 sent live (its id aside) when the
/// compaction's model request got an HTTP 400 whose body is a service
/// error envelope: the same turn's failure banner already read the
/// message, and the card reads it too.
#[test]
fn a_failed_compaction_reads_a_service_error_envelope_down_to_its_message() {
    let event = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "019d3c1e-2f0a-7a52-9b1e-6f2d1c9e8a10",
        "status": "failed",
        "error": "{\"type\": \"error\", \"status\": 400, \"error\": {\"type\": \"invalid_request_error\", \"message\": \"The 'fake-model' model is not supported when using Codex with a ChatGPT account.\"}}",
    })))
    .expect("compaction event");
    let AcpEvent::ToolCallUpdate { meta, .. } = event else {
        panic!("expected a ToolCallUpdate");
    };
    assert_eq!(
        meta.as_ref()
            .and_then(|m| m.get("contextCompaction"))
            .and_then(|p| p.get("error"))
            .and_then(|v| v.as_str()),
        Some(
            "The 'fake-model' model is not supported when using Codex with a ChatGPT account."
        )
    );
}

/// The retained summary is the one thing the legacy presentation could
/// never carry. It rides `raw_output` — the streamed chunks APPEND — and
/// every translated update claims that channel with the codeg marker the
/// card expands on, because a bare `raw_output` is exactly what a legacy
/// call fills with its metadata object.
#[test]
fn a_compaction_summary_is_carried_on_raw_output_and_claimed_by_the_marker() {
    let event = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "cmp_3",
        "status": "completed",
        "summary": [{"type": "text", "text": "We refactored the parser."}],
    })))
    .expect("compaction event");
    let AcpEvent::ToolCallUpdate {
        raw_output,
        raw_output_append,
        meta,
        ..
    } = event
    else {
        panic!("expected a ToolCallUpdate");
    };
    assert_eq!(raw_output.as_deref(), Some("We refactored the parser."));
    assert_eq!(raw_output_append, None, "the settled summary REPLACES");
    assert_eq!(
        meta.as_ref().and_then(|m| m.get(COMPACTION_SUMMARY_META_KEY)),
        Some(&serde_json::Value::Bool(true))
    );

    // The opening frame carries no summary yet, but it is the frame that
    // opens the card, so it has to make the claim too.
    let opening = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "cmp_3",
        "status": "in_progress",
    })))
    .expect("opening frame");
    let AcpEvent::ToolCallUpdate {
        raw_output, meta, ..
    } = opening
    else {
        panic!("expected a ToolCallUpdate");
    };
    assert_eq!(raw_output, None);
    assert_eq!(
        meta.as_ref().and_then(|m| m.get(COMPACTION_SUMMARY_META_KEY)),
        Some(&serde_json::Value::Bool(true))
    );

    let chunk = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_summary_chunk",
        "compactionId": "cmp_3",
        "content": {"type": "text", "text": " Then the tests."},
    })))
    .expect("summary chunk");
    let AcpEvent::ToolCallUpdate {
        tool_call_id,
        status,
        raw_output,
        raw_output_append,
        meta,
        ..
    } = chunk
    else {
        panic!("expected a ToolCallUpdate");
    };
    assert_eq!(tool_call_id, "cmp_3");
    assert_eq!(status, None, "a summary chunk must not touch the status");
    assert_eq!(raw_output.as_deref(), Some(" Then the tests."));
    assert_eq!(raw_output_append, Some(true), "chunks append");
    // `_meta` is replace-on-update, and the lifecycle frames own it.
    assert_eq!(meta, None, "a summary chunk must not touch the meta");
}

/// `emit_session_modes` is a no-op for a modes-less session, so
/// `current_mode` outlives a transition into one. Without the parent's
/// capability gate a fork would hand that ancestor's mode to a child that
/// does advertise modes.
#[test]
fn a_modes_less_parent_does_not_pass_an_ancestors_mode_to_the_fork() {
    let mut st = SessionState::new(
        "conn-fork-mode".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    );
    st.apply_event(&AcpEvent::ModeChanged {
        mode_id: "bypassPermissions".to_string(),
    });
    assert_eq!(st.current_mode.as_deref(), Some("bypassPermissions"));

    assert_eq!(
        live_mode_for_fork(&st, None),
        None,
        "a parent with no modes has no mode to inherit, stale value or not"
    );

    let modes = SessionModeState::new(
        "default".to_string(),
        vec![agent_client_protocol::schema::v1::SessionMode::new(
            "bypassPermissions",
            "Bypass",
        )],
    );
    assert_eq!(
        live_mode_for_fork(&st, Some(&modes)).as_deref(),
        Some("bypassPermissions"),
        "the event-tracked mode is inherited, not the attach-time snapshot's"
    );
}

/// The parent a fork leaves is closed on the agent — nothing else is: the
/// child the loop moves on to stays open and keeps working.
#[tokio::test]
async fn a_fork_closes_the_session_it_leaves() {
    let mut fork = ForkTransition::start("child", true, CloseAnswer::Closed).await;
    assert_eq!(
        fork.fork().await,
        ("child".to_string(), "parent".to_string())
    );
    fork.close_requested().await;
    fork.until(
        "the child's start",
        |e| matches!(e, AcpEvent::SessionStarted { session_id } if session_id == "child"),
    )
    .await;
    assert_eq!(fork.prompt_to_end().await, answered("child"));
    assert_eq!(fork.shutdown().await, vec!["parent".to_string()]);
}

/// An agent whose resume mounts the servers keeps a bare fork: naming them
/// on the fork too would start them twice.
#[tokio::test]
async fn a_deepseek_fork_leaves_the_servers_to_its_resume() {
    let mut fork = ForkTransition::start_with(
        AgentType::DeepSeek,
        fork_test_servers(),
        "child",
        true,
        CloseAnswer::Closed,
    )
    .await;
    fork.fork().await;
    fork.until(
        "the child's start",
        |e| matches!(e, AcpEvent::SessionStarted { session_id } if session_id == "child"),
    )
    .await;
    let forks = fork.forks.lock().unwrap().clone();
    let resumes = fork.resumes.lock().unwrap().clone();
    assert_eq!(
        forks,
        vec![serde_json::json!({"sessionId": "parent", "cwd": "/tmp"})]
    );
    assert_eq!(resumes.len(), 1);
    assert_eq!(resumes[0]["mcpServers"][0]["name"], "codeg-mcp");
    fork.shutdown().await;
}

/// An agent that does not advertise `session/close` is never sent one.
#[tokio::test]
async fn a_fork_sends_no_close_the_agent_did_not_advertise() {
    let mut fork = ForkTransition::start("child", false, CloseAnswer::Closed).await;
    fork.fork().await;
    fork.until(
        "the child's start",
        |e| matches!(e, AcpEvent::SessionStarted { session_id } if session_id == "child"),
    )
    .await;
    assert_eq!(fork.prompt_to_end().await, answered("child"));
    let closed = fork.shutdown().await;
    assert!(closed.is_empty(), "closed {closed:?}");
}

/// A fork that answers with the parent's own id has not left it, so
/// nothing is closed — closing would close the session the loop goes on with.
#[tokio::test]
async fn a_fork_onto_the_same_session_closes_nothing() {
    let mut fork = ForkTransition::start("parent", true, CloseAnswer::Closed).await;
    assert_eq!(
        fork.fork().await,
        ("parent".to_string(), "parent".to_string())
    );
    assert_eq!(fork.prompt_to_end().await, answered("parent"));
    let closed = fork.shutdown().await;
    assert!(closed.is_empty(), "closed {closed:?}");
}

/// Nothing waits on the close: an agent that never answers it still runs
/// the child's first turn.
#[tokio::test]
async fn an_unanswered_close_does_not_hold_up_the_fork() {
    let mut fork = ForkTransition::start("child", true, CloseAnswer::Unanswered).await;
    fork.fork().await;
    fork.close_requested().await;
    assert_eq!(fork.prompt_to_end().await, answered("child"));
    assert_eq!(fork.shutdown().await, vec!["parent".to_string()]);
}

/// The close is best-effort: an agent refusing it leaves the connection,
/// and the child on it, working.
#[tokio::test]
async fn a_refused_close_leaves_the_fork_working() {
    let mut fork = ForkTransition::start("child", true, CloseAnswer::Refused).await;
    fork.fork().await;
    fork.close_requested().await;
    assert_eq!(fork.prompt_to_end().await, answered("child"));
    assert_eq!(fork.shutdown().await, vec!["parent".to_string()]);
}

/// An agent that offers a rewind, a fork and a message during a turn and then
/// knows none of the methods: none of the three is offered again, and the
/// message is told to go out as a prompt.
#[tokio::test]
async fn a_method_the_agent_does_not_know_is_offered_no_more() {
    let agent_type = AgentType::DeepSeek;
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async |_cx: ConnectionTo<Client>| {
            std::future::pending::<Result<(), agent_client_protocol::Error>>().await
        },
    ));
    let mut offered = SessionState::new(
        "conn-test".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    );
    offered.rewind_supported = true;
    offered.fork_supported = true;
    offered.native_steering = Some(NativeSteering::SessionSteering);
    let state = Arc::new(RwLock::new(offered));
    let loop_state = Arc::clone(&state);
    let client = Client.builder().connect_with(
        client_end,
        async move |cx: ConnectionTo<Agent>| {
            let emitter = EventEmitter::Noop;
            let sid = SessionId::new("s1");
            let (reply, rewound) = oneshot::channel();
            dispatch::rewind(
                cx.clone(),
                sid.clone(),
                "before:u1".to_string(),
                reply,
                &loop_state,
                &emitter,
                agent_type,
            )
            .await;
            let (reply, steered) = oneshot::channel();
            let (release, recorded) = oneshot::channel();
            drop(release);
            dispatch::steer(
                cx.clone(),
                sid.clone(),
                vec![PromptInputBlock::Text {
                    text: "use tabs".into(),
                }],
                Vec::new(),
                reply,
                recorded,
                &loop_state,
                &emitter,
                agent_type,
            )
            .await;
            let (reply, forked) = oneshot::channel();
            dispatch::fork(
                cx,
                sid,
                None,
                Default::default(),
                reply,
                None,
                agent_type,
                "conn-test",
                "/tmp",
                &[],
                &loop_state,
                &emitter,
            )
            .await;
            Ok((rewound.await, steered.await, forked.await))
        },
    );
    let (rewound, steered, forked) =
        tokio::time::timeout(std::time::Duration::from_secs(10), client)
            .await
            .expect("every request is answered")
            .expect("the connection holds");
    agent.abort();

    assert!(rewound.expect("a reply").is_err());
    assert!(matches!(
        steered.expect("a reply"),
        Ok(SteerOutcome::PromptRequired)
    ));
    assert!(forked.expect("a reply").is_err());
    let state = state.read().await;
    assert!(!state.rewind_supported);
    assert!(!state.fork_supported);
    assert_eq!(state.native_steering, None);
}
