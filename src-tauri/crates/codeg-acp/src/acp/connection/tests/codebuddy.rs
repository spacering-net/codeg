//! CodeBuddy tests.

use super::*;

/// CodeBuddy's compaction divider frames, as 2.186.0 sends them on
/// `/compact` (`user-command`) and on the emergency compaction after a
/// prompt-too-long reply (`emergency-auto`).
fn codebuddy_compact_chunk(text: &str, compact_type: &str) -> Dispatch {
    let id = "compact-maxtoken-01a20eaa-46c5-7b65-b1dc-0994e3e388c4-1795542379487";
    async_task_notif(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": id,
        "content": {"type": "text", "text": text},
        "_meta": {
            "codebuddy.ai/isCompactInternal": true,
            "codebuddy.ai": {"messageId": id},
            "codebuddy.ai/compactType": compact_type,
            "timestamp": "2026-11-24T17:46:19.487Z",
        },
    }))
}

/// CodeBuddy's compaction divider becomes the shared compaction card
/// through the shared reader, for every agent: the marker is CodeBuddy's own
/// `_meta` namespace, and an extension agent running CodeBuddy (which reads
/// as the generic dialect) sends it too.
#[test]
fn a_codebuddy_compaction_divider_is_the_card_for_every_agent() {
    let opening =
        codebuddy_compact_chunk("<conversation_history_summary><summary>", "user-command");
    let Some(AcpEvent::ToolCallUpdate {
        tool_call_id,
        title,
        status,
        ..
    }) = session_compaction_event(&opening)
    else {
        panic!("expected the compaction card");
    };
    assert_eq!(
        tool_call_id,
        "compact-maxtoken-01a20eaa-46c5-7b65-b1dc-0994e3e388c4-1795542379487"
    );
    assert_eq!(title.as_deref(), Some(CONTEXT_COMPACTION_TITLE));
    assert_eq!(status.as_deref(), Some("in_progress"));

    let closing = codebuddy_compact_chunk(
        "<conversation_history_summary><summary>hello from fake model</summary></conversation_history_summary>",
        "emergency-auto",
    );
    let Some(AcpEvent::ToolCallUpdate {
        status,
        raw_output,
        ..
    }) = session_compaction_event(&closing)
    else {
        panic!("expected the compaction card");
    };
    assert_eq!(status.as_deref(), Some("completed"));
    assert_eq!(raw_output.as_deref(), Some("hello from fake model"));

    // A replay forwards the card only while hydrating, under any dialect.
    let generic: &dyn crate::acp::dialect::AcpDialect = &crate::acp::dialect::Generic;
    let codebuddy = crate::acp::dialect::dialect_for(AgentType::CodeBuddy);
    for dialect in [generic, codebuddy] {
        assert!(matches!(
            replayed_compaction(dialect, &closing, true),
            ReplayedCompaction::Forward(_)
        ));
        assert!(matches!(
            replayed_compaction(dialect, &closing, false),
            ReplayedCompaction::Drop
        ));
    }
}

/// Anything else CodeBuddy flags as part of a compaction (the summarizer's
/// own stream) is neither a card nor chat text, live or replayed, under any
/// dialect (an extension agent running CodeBuddy reads as the generic one);
/// the same text without the flag is an ordinary reply.
#[test]
fn the_rest_of_a_codebuddy_compaction_is_dropped() {
    let internal = |dispatch: &Dispatch| {
        raw_frame(dispatch)
            .is_some_and(|frame| crate::acp::dialect::codebuddy::frame_is_compact_internal(&frame))
    };
    let generic: &dyn crate::acp::dialect::AcpDialect = &crate::acp::dialect::Generic;
    let codebuddy = crate::acp::dialect::dialect_for(AgentType::CodeBuddy);

    let streamed = codebuddy_compact_chunk("The user asked to refactor", "pre-message-auto");
    assert!(session_compaction_event(&streamed).is_none());
    assert!(internal(&streamed));
    for dialect in [generic, codebuddy] {
        for hydrating in [false, true] {
            assert!(matches!(
                replayed_compaction(dialect, &streamed, hydrating),
                ReplayedCompaction::Drop
            ));
        }
    }

    let reply = async_task_notif(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "<conversation_history_summary><summary>"},
        "_meta": {"codebuddy.ai/isCompactInternal": false},
    }));
    assert!(session_compaction_event(&reply).is_none());
    assert!(!internal(&reply));
    for dialect in [generic, codebuddy] {
        assert!(matches!(
            replayed_compaction(dialect, &reply, false),
            ReplayedCompaction::NotCompaction
        ));
    }
}

/// The `content` and `raw_output` of every `ToolCallUpdate` the frames
/// emit, in order.
async fn tool_update_outputs_emitted(
    agent_type: AgentType,
    frames: &[serde_json::Value],
) -> Vec<(Option<String>, Option<String>)> {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-outputs".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    )));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    for frame in frames {
        let update: SessionUpdate =
            serde_json::from_value(frame.clone()).expect("valid tool-call wire shape");
        emit_conversation_update(
            &state, &emitter, agent_type, update, None, &mut cache, &mut cb,
        )
        .await;
    }
    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    events
        .iter()
        .filter_map(|e| match &e.payload {
            AcpEvent::ToolCallUpdate {
                content,
                raw_output,
                ..
            } => Some((content.clone(), raw_output.clone())),
            _ => None,
        })
        .collect()
}

/// CodeBuddy 2.184.0 ends a Read result with a line-range hint for the
/// model; the card gets the file lines alone, as 2.183.0 sent them.
#[tokio::test]
async fn a_codebuddy_read_card_drops_the_range_hint() {
    let lines = "   1→outside one\n   2→outside two\n   3→";
    let sent = format!(
        "{lines}\n<system-reminder data-role=\"tool-hint\">Read lines 1-2 of 2.</system-reminder>"
    );
    // The settling frame as 2.184.0 sends it (captured, `_meta` trimmed).
    let frames = [
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_read",
            "title": "Read /p/out.txt",
            "kind": "read",
            "status": "pending",
            "rawInput": {"file_path": "/p/out.txt"},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_read",
            "status": "completed",
            "rawOutput": {"type": "text", "text": sent},
            "content": [{"type": "content", "content": {"type": "text", "text": sent}}],
            "_meta": {"codebuddy.ai/toolName": "Read"},
        }),
    ];
    let outputs = tool_update_outputs_emitted(AgentType::CodeBuddy, &frames).await;
    let (content, raw_output) = outputs.last().expect("the settling update");
    assert_eq!(
        raw_output.as_deref(),
        crate::parsers::strip_numbered_lines(lines).as_deref()
    );
    let content = content.as_deref().expect("content");
    assert!(content.contains("outside two"), "{content}");
    assert!(!content.contains("tool-hint"), "{content}");

    // Only CodeBuddy's results are touched.
    let outputs = tool_update_outputs_emitted(AgentType::OpenCode, &frames).await;
    let (content, _) = outputs.last().expect("the settling update");
    assert!(content.as_deref().unwrap_or_default().contains("tool-hint"));
}

fn held_after_stop(answer: oneshot::Receiver<tokio::time::Instant>) -> HeldPrompt {
    HeldPrompt {
        command: prompt_command("two"),
        cancel: PendingPromptCancel {
            after_answer: CODEBUDDY_CANCEL_BARRIER,
            cancelled_at: tokio::time::Instant::now(),
            answered: answer,
        },
        release_at: None,
    }
}

#[tokio::test]
async fn only_the_first_prompt_after_a_codebuddy_stop_is_held() {
    let (_answered, answer) = oneshot::channel();
    let mut pending = Some(PendingPromptCancel {
        after_answer: CODEBUDDY_CANCEL_BARRIER,
        cancelled_at: tokio::time::Instant::now(),
        answered: answer,
    });
    // Other commands go through and leave the Stop pending.
    assert!(matches!(
        hold_for_prompt_cancel(Some(ConnectionCommand::Cancel), &mut pending),
        Admitted::Run(Some(ConnectionCommand::Cancel))
    ));
    assert!(matches!(
        hold_for_prompt_cancel(None, &mut pending),
        Admitted::Run(None)
    ));
    assert!(pending.is_some());
    // The first prompt is held and takes the Stop with it…
    assert!(matches!(
        hold_for_prompt_cancel(Some(prompt_command("two")), &mut pending),
        Admitted::Held(HeldPrompt {
            command: ConnectionCommand::Prompt { .. },
            release_at: None,
            ..
        })
    ));
    assert!(pending.is_none());
    // …so the one after it goes straight through.
    assert!(matches!(
        hold_for_prompt_cancel(Some(prompt_command("three")), &mut pending),
        Admitted::Run(Some(ConnectionCommand::Prompt { .. }))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_held_codebuddy_prompt_goes_once_the_cancel_barrier_has_passed() {
    let (answered, answer) = oneshot::channel();
    let mut held = held_after_stop(answer);
    let start = tokio::time::Instant::now();
    let answer_after = std::time::Duration::from_millis(30);
    tokio::spawn(async move {
        tokio::time::sleep(answer_after).await;
        let _ = answered.send(tokio::time::Instant::now());
    });
    // The idle loop drops this wait whenever it reads an update; the answer
    // can be received only once, so the release time it gave must stick.
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(100),
        wait_out_prompt_cancel(&mut held),
    )
    .await
    .is_err());
    let release = start + answer_after + CODEBUDDY_CANCEL_BARRIER;
    assert_eq!(held.release_at, Some(release));
    wait_out_prompt_cancel(&mut held).await;
    assert_eq!(tokio::time::Instant::now(), release);
}

#[tokio::test(start_paused = true)]
async fn a_held_codebuddy_prompt_goes_at_once_when_no_answer_can_come() {
    let (answered, answer) = oneshot::channel::<tokio::time::Instant>();
    drop(answered);
    let mut held = held_after_stop(answer);
    let start = tokio::time::Instant::now();
    wait_out_prompt_cancel(&mut held).await;
    assert_eq!(tokio::time::Instant::now(), start);
}

#[tokio::test(start_paused = true)]
async fn a_held_codebuddy_prompt_stops_waiting_for_an_answer_that_never_comes() {
    let (_answered, answer) = oneshot::channel::<tokio::time::Instant>();
    let mut held = held_after_stop(answer);
    let cancelled_at = held.cancel.cancelled_at;
    wait_out_prompt_cancel(&mut held).await;
    assert_eq!(
        tokio::time::Instant::now(),
        cancelled_at + CANCEL_ANSWER_WAIT
    );
}

/// CodeBuddy answers a prompt that starts within 500 ms of a Stop with
/// `cancelled` and never runs it. codeg's message queue sends the next
/// message the moment a Stop ends the turn, so that prompt is held until
/// the cancelled prompt's answer plus the barrier, while the idle loop
/// keeps reading the cancelled turn's last frames.
#[tokio::test]
async fn codebuddy_holds_the_prompt_after_a_stop_until_its_cancel_barrier_passes() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut lp = CustomLoop::start_for(
            AgentType::CodeBuddy,
            vec![vec![custom_text("working, ")], vec![custom_text("second")]],
        )
        .await;
        lp.open_turn("one", "working, ").await;
        lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
        let stopped = lp
            .until("cancelled", |e| {
                matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
            })
            .await;
        // The queued message, sent as soon as the Stop ended the turn.
        lp.state.write().await.turn_in_flight = true;
        lp.cmd_tx.send(prompt_command("two")).await.unwrap();
        let prompting = |e: &AcpEvent| {
            matches!(
                e,
                AcpEvent::StatusChanged {
                    status: ConnectionStatus::Prompting
                }
            )
        };
        // While it is held, the idle loop still reads the agent.
        lp.agent_sends(vec![custom_text("late tail"), grok_barrier()]);
        let read = lp.until_barrier().await;
        assert!(!lp.seen[stopped..read].iter().any(prompting));
        // The cancelled prompt has not been answered yet, so it stays held.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        lp.agent_sends(vec![grok_barrier()]);
        let read = lp.until_barrier().await;
        assert!(!lp.seen[stopped..read].iter().any(prompting));

        let answered = std::time::Instant::now();
        lp.respond.notify_one();
        lp.until_text("second").await;
        assert!(
            answered.elapsed() >= CODEBUDDY_CANCEL_BARRIER,
            "sent {:?} after the cancelled prompt's answer",
            answered.elapsed()
        );
        lp.close_turn().await;
        assert!(matches!(
            lp.seen.last(),
            Some(AcpEvent::TurnComplete { stop_reason, .. }) if stop_reason == "end_turn"
        ));
        lp.shutdown().await;
    })
    .await;
}

/// A Stop that arrives while a prompt is held waits for it: the prompt then
/// goes out and is stopped, instead of the Stop going to an idle session
/// and the held prompt running anyway.
#[tokio::test]
async fn codebuddy_stop_during_the_hold_stops_the_held_prompt() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut lp = CustomLoop::start_for(
            AgentType::CodeBuddy,
            vec![vec![custom_text("working, ")], vec![custom_text("second")]],
        )
        .await;
        lp.open_turn("one", "working, ").await;
        lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
        lp.until("the first stop", |e| {
            matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
        })
        .await;
        lp.state.write().await.turn_in_flight = true;
        lp.cmd_tx.send(prompt_command("two")).await.unwrap();
        lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
        lp.respond.notify_one();
        let prompting = lp
            .until("the held prompt", |e| {
                matches!(
                    e,
                    AcpEvent::StatusChanged {
                        status: ConnectionStatus::Prompting
                    }
                )
            })
            .await;
        let stopped = lp
            .until("the second stop", |e| {
                matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
            })
            .await;
        assert!(stopped > prompting);
        lp.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_finished_codebuddy_run_answered_cancelled_ends_its_turn() {
    use agent_client_protocol::schema::v1::PromptResponse;
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let answered = |finish: Option<&str>| {
            let mut response = PromptResponse::new(StopReason::Cancelled);
            let mut meta = serde_json::Map::new();
            meta.insert("codebuddy.ai/outcome".into(), "CANCELLED".into());
            if let Some(finish) = finish {
                meta.insert("codebuddy.ai/finishReason".into(), finish.into());
            }
            response.meta = Some(meta);
            response
        };
        let mut lp = CustomLoop::start_with_responses(
            AgentType::CodeBuddy,
            vec![vec![custom_text("done")], vec![custom_text("cut")]],
            vec![answered(Some("stop")), answered(None)],
        )
        .await;
        for (prompt, text, end) in [("one", "done", "end_turn"), ("two", "cut", "cancelled")] {
            lp.run_turn(prompt, text).await;
            assert!(
                matches!(
                    lp.seen.last(),
                    Some(AcpEvent::TurnComplete { stop_reason, .. }) if stop_reason == end
                ),
                "{prompt}: {:?}",
                lp.seen.last()
            );
        }
        lp.shutdown().await;
    })
    .await;
}

// CodeBuddy 2.191.6, verbatim but for the shortened ids: the answer to
// every prompt on a session after a `/new` in it.
#[test]
fn a_reset_codebuddy_session_ends_the_connection() {
    let reset: agent_client_protocol::Error = serde_json::from_value(serde_json::json!({
        "code": -32602,
        "message": "Session 01a2a348-2dd6 has been reset (e.g. by /new or /clear) and no \
                    longer accepts prompts. Continue with session 01a2a348-4688.",
        "data": {
            "code": "SESSION_RESET",
            "sessionId": "01a2a348-2dd6",
            "newSessionId": "01a2a348-4688"
        }
    }))
    .expect("codebuddy's error parses");
    assert!(prompt_rejection_is_terminal(&reset), "{reset}");
}
