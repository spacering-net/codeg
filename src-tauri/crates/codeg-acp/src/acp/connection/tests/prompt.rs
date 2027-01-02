//! Tests of the `prompt` area.

use super::*;

#[test]
fn final_agent_boundary_appends_routes_for_every_agent_holding_a_snapshot() {
    let visible = "ask [@Antigravity](codeg://agent/antigravity) to build";
    let blocks = vec![PromptInputBlock::Text {
        text: visible.into(),
    }];
    // Not Codex-specific: any parent whose companion carried the delegation
    // group routes, including custom agents.
    for parent in [
        AgentType::Codex,
        AgentType::ClaudeCode,
        AgentType::Gemini,
        AgentType::custom("delegating-custom").expect("valid custom id"),
    ] {
        let prompt = prepare_agent_bound_prompt(parent, blocks.clone(), true, Vec::new());
        assert_eq!(prompt.len(), 2, "{parent} must receive the routing block");
        assert!(matches!(
            &prompt[0],
            ContentBlock::Text(text) if text.text == visible
        ));
        assert!(matches!(
            &prompt[1],
            ContentBlock::Text(text)
                if text.text.contains("Codeg composer routing metadata (authoritative)")
                    && text.text.contains(r#""agent_type":"antigravity""#)
        ));
    }

    // An agent that never received the companion (OpenClaw's
    // supports_mcp=false, pi's wire exclusion) reaches here with delegation
    // off and keeps a pristine prompt.
    let unrouted = prepare_agent_bound_prompt(AgentType::OpenClaw, blocks, false, Vec::new());
    assert_eq!(unrouted.len(), 1);
    assert!(matches!(
        &unrouted[0],
        ContentBlock::Text(text) if text.text == visible
    ));
}

#[test]
fn the_internal_suffix_goes_last_after_every_routing_frame() {
    let visible = "ask [@Codex](codeg://agent/codex) and [@Reviewer](codeg://assistant/3)";
    let brief = crate::acp::agent_mentions::render_assistant_brief("Reviewer", "Cite lines.")
        .expect("brief");
    let prompt = prepare_agent_bound_prompt(
        AgentType::ClaudeCode,
        vec![PromptInputBlock::Text {
            text: visible.into(),
        }],
        true,
        vec![PromptInputBlock::Text {
            text: brief.clone(),
        }],
    );
    let texts: Vec<&str> = prompt
        .iter()
        .map(|b| match b {
            ContentBlock::Text(t) => t.text.as_str(),
            other => panic!("unexpected block {other:?}"),
        })
        .collect();
    assert_eq!(texts.len(), 4);
    assert_eq!(texts[0], visible);
    assert!(texts[1].contains(r#""agent_type":"codex""#));
    assert!(texts[2].contains(r#"{"agent_type":"assistant:3"}"#));
    assert_eq!(texts[3], brief, "the brief is the very last block");

    // Delegation off: no routing — but a brief still reaches the child.
    let unrouted = prepare_agent_bound_prompt(
        AgentType::OpenClaw,
        vec![PromptInputBlock::Text {
            text: visible.into(),
        }],
        false,
        vec![PromptInputBlock::Text {
            text: brief.clone(),
        }],
    );
    assert_eq!(unrouted.len(), 2);
}

/// What one agent writes to another mentions nobody, whatever links it quotes.
#[test]
fn a_message_between_agents_gets_no_routes() {
    let block = |text: &str| PromptInputBlock::Text { text: text.into() };
    let report = "<codeg-report session_id=\"7\" title=\"UI\" status=\"completed\">\n\
                  ask [@Codex](codeg://agent/codex) and [@Reviewer](codeg://bot/9f2c)\n\
                  </codeg-report>";
    let frame = crate::acp::agent_mentions::render_operation_frame("cd-1").expect("a frame");
    let sent = |blocks, suffix| {
        prepare_agent_bound_prompt(AgentType::ClaudeCode, blocks, true, suffix).len()
    };
    assert_eq!(sent(vec![block(report)], vec![block(&frame)]), 2);
    // Sent again, the frame is part of it.
    assert_eq!(sent(vec![block(report), block(&frame)], Vec::new()), 2);
    assert_eq!(sent(vec![block(report)], Vec::new()), 3);
    // The user's, who quotes the frame of one: it has no separators any more.
    let quoting = format!("{report}\n{}", frame.replace('\u{1e}', ""));
    assert_eq!(sent(vec![block(&quoting)], Vec::new()), 3);
}

#[test]
fn note_update_splits_agent_output_from_metadata() {
    use agent_client_protocol::schema::v1::{ContentChunk, Plan};

    let mut probe = TurnOutputProbe::new(0);
    probe.note_update(
        AgentType::ClaudeCode,
        &SessionUpdate::Plan(Plan::new(Vec::new())),
    );
    assert!(!probe.saw_agent_output, "Plan is not agent output");
    assert!(probe.saw_metadata_update);

    probe.note_update(
        AgentType::ClaudeCode,
        &SessionUpdate::AgentMessageChunk(ContentChunk::new("hi".into())),
    );
    assert!(probe.saw_agent_output);
}

/// The classifier's whole purpose is to separate "we went blind" from
/// "nothing came" — a `Plan`-only turn must not read as agent output.
#[test]
fn diagnose_empty_turn_covers_three_causes_and_priority() {
    let mut none = TurnOutputProbe::new(0);
    assert_eq!(diagnose_empty_turn(&none), EmptyTurnCause::NoOutput);

    none.saw_metadata_update = true;
    assert_eq!(diagnose_empty_turn(&none), EmptyTurnCause::MetadataOnly);

    // Dropped updates outrank metadata: not being able to read the output
    // is the stronger signal and points somewhere else entirely.
    none.note_dropped(&drop_err("boom"));
    assert_eq!(diagnose_empty_turn(&none), EmptyTurnCause::ProtocolMismatch);
}

#[test]
fn note_dropped_counts_every_drop_and_keeps_the_first() {
    let mut probe = TurnOutputProbe::new(0);
    probe.note_dropped(&drop_err("missing field `sessionUpdate`"));
    probe.note_dropped(&drop_err("missing field `update`"));
    probe.note_dropped(&drop_err("missing field `content`"));

    assert_eq!(probe.dropped, 3);
    let summary = probe.first_drop.as_ref().expect("first drop recorded");
    assert_eq!(
        summary, "missing field `sessionUpdate`",
        "first wins, not last"
    );
}

/// Drop reasons reach the UI, so they must be redacted at capture time —
/// a parser error inlines the value it choked on, and that value came off
/// the `session/update` channel.
#[test]
fn note_dropped_redacts_the_captured_error() {
    const SECRET: &str = "sk-live-abcdefghijklmnop";
    let mut probe = TurnOutputProbe::new(0);
    probe.note_dropped(&drop_err(&format!(
        r#"invalid type: string "{SECRET}", expected u64 at line 1 column 40"#
    )));
    let summary = probe.first_drop.as_ref().unwrap();
    assert!(!summary.contains(SECRET), "leaked: {summary}");
    assert_eq!(summary, "invalid type, expected u64 at line 1 column 40");
}

#[test]
fn finish_turn_reason_passes_through_non_empty_reasons() {
    let tail = StderrTail::new();
    let mut probe = TurnOutputProbe::new(0);
    probe.saw_agent_output = true;

    for reason in ["end_turn", "cancelled", "refusal", "max_tokens", "unknown"] {
        let (out, report) = finish_turn_reason(&probe, reason, &tail);
        assert_eq!(out, reason);
        assert!(report.is_none());
    }

    // Without agent output, only `end_turn` is rewritten.
    let silent = TurnOutputProbe::new(0);
    assert_eq!(finish_turn_reason(&silent, "cancelled", &tail).0, "cancelled");
    assert_eq!(finish_turn_reason(&silent, "end_turn", &tail).0, "empty");
}

/// The helper only computes, so calling it twice is identical and
/// side-effect free — the turn exit owns every side effect.
#[test]
fn finish_turn_reason_is_pure() {
    let tail = StderrTail::new();
    tail.push("boom");
    let probe = TurnOutputProbe::new(0);

    let (first_reason, first) = finish_turn_reason(&probe, "end_turn", &tail);
    let (second_reason, second) = finish_turn_reason(&probe, "end_turn", &tail);
    assert_eq!(first_reason, second_reason);
    assert_eq!(
        first.as_ref().map(|r| r.cause),
        second.as_ref().map(|r| r.cause)
    );
    assert_eq!(
        first.as_ref().and_then(|r| r.details.clone()),
        second.as_ref().and_then(|r| r.details.clone())
    );
}

#[test]
fn empty_turn_details_quote_stderr_scoped_to_the_turn() {
    let tail = StderrTail::new();
    tail.push("older line from a previous turn");
    let probe = TurnOutputProbe::new(tail.mark());
    tail.push("Error: 401 Unauthorized");

    let details = build_empty_turn_details(&probe, &tail).expect("details");
    assert!(details.contains("stderr (this turn"), "{details}");
    assert!(details.contains("Error: 401 Unauthorized"));
    assert!(!details.contains("older line"));
}

#[test]
fn empty_turn_details_fall_back_to_recent_stderr() {
    let tail = StderrTail::new();
    tail.push("connect-time failure");
    let probe = TurnOutputProbe::new(tail.mark());

    let details = build_empty_turn_details(&probe, &tail).expect("details");
    assert!(details.contains("stderr (recent"), "{details}");
    assert!(details.contains("connect-time failure"));
}

#[test]
fn empty_turn_details_report_drop_counts() {
    let tail = StderrTail::new();
    let mut probe = TurnOutputProbe::new(0);
    probe.note_dropped(&drop_err("missing field `update`"));
    probe.note_dropped(&drop_err("EOF while parsing a value"));

    let details = build_empty_turn_details(&probe, &tail).expect("details");
    assert!(
        details.contains("dropped 2 unreadable update(s)"),
        "{details}"
    );
    assert!(
        details.contains("first: missing field `update`"),
        "{details}"
    );
}

#[test]
fn empty_turn_details_are_none_without_evidence() {
    let tail = StderrTail::new();
    let probe = TurnOutputProbe::new(0);
    assert!(build_empty_turn_details(&probe, &tail).is_none());
}

#[test]
fn empty_turn_details_are_bounded() {
    let tail = StderrTail::new();
    for i in 0..40 {
        tail.push(&format!("{i:03} {}", "x".repeat(200)));
    }
    let probe = TurnOutputProbe::new(0);
    let details = build_empty_turn_details(&probe, &tail).expect("details");
    assert!(details.len() <= MAX_DETAILS_BYTES + '…'.len_utf8());
}

/// The existing non-empty reasons must keep their exact codes and stay
/// `details`-free; only the empty family gained anything.
#[test]
fn turn_failure_error_event_preserves_existing_reasons() {
    assert!(turn_failure_error_event("end_turn", AgentType::ClaudeCode, None).is_none());
    assert!(turn_failure_error_event("cancelled", AgentType::ClaudeCode, None).is_none());

    for (reason, expected) in [
        ("refusal", "turn_failed_refusal"),
        ("max_tokens", "turn_failed_max_tokens"),
        ("max_turn_requests", "turn_failed_max_turn_requests"),
        ("unknown", "turn_failed_unknown"),
    ] {
        let Some(AcpEvent::Error { code, details, .. }) =
            turn_failure_error_event(reason, AgentType::ClaudeCode, None)
        else {
            panic!("{reason} should produce an error event");
        };
        assert_eq!(code.as_deref(), Some(expected));
        assert!(details.is_none(), "{reason} must not carry details");
    }
    // Gemini's `max_tokens` is a full context window.
    let Some(AcpEvent::Error { code, .. }) =
        turn_failure_error_event("max_tokens", AgentType::Gemini, None)
    else {
        panic!("max_tokens should produce an error event");
    };
    assert_eq!(code.as_deref(), Some("turn_failed_context_full"));
}

/// A `max_tokens` stop says what it ran with and how full the context was:
/// a small output cap and a full context window need different fixes, and
/// the stop reason alone names neither (issue #1567).
#[tokio::test]
async fn a_max_tokens_failure_carries_the_model_and_the_context_use() {
    let select = |category: &str, current: &str| SessionConfigOptionInfo {
        id: category.to_string(),
        name: category.to_string(),
        description: None,
        category: Some(category.to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: current.to_string(),
            options: Vec::new(),
            groups: Vec::new(),
        }),
        recommended_value: None,
    };
    let details_of = |state: Arc<RwLock<SessionState>>, reason: &'static str| async move {
        emit_turn_failure(&state, &EventEmitter::Noop, reason, AgentType::OpenCode, None).await;
        let guard = state.read().await;
        let events = guard.recent_events_after(0).expect("events recorded");
        assert_eq!(events.len(), 1);
        match &events[0].payload {
            AcpEvent::Error { details, .. } => details.clone(),
            other => panic!("expected an error, got {other:?}"),
        }
    };
    let new_state = || {
        SessionState::new(
            "conn-opencode".to_string(),
            AgentType::OpenCode,
            None,
            "win".to_string(),
            None,
        )
    };

    let mut state = new_state();
    state.config_options = Some(vec![
        select("model", "openrouter/deepseek-flash"),
        select("thought_level", "max"),
    ]);
    state.usage = Some(crate::acp::session_state::UsageInfo {
        used: 601_774,
        size: 1_048_576,
    });
    assert_eq!(
        details_of(Arc::new(RwLock::new(state)), "max_tokens")
            .await
            .as_deref(),
        Some(
            "stop reason: max_tokens\n\
             model: openrouter/deepseek-flash\n\
             thinking level: max\n\
             context: 601774 of 1048576 tokens (57%)"
        )
    );
    // What the agent does not report is left out, and no other reason
    // gains details.
    assert_eq!(
        details_of(Arc::new(RwLock::new(new_state())), "max_tokens")
            .await
            .as_deref(),
        Some("stop reason: max_tokens")
    );
    assert_eq!(
        details_of(Arc::new(RwLock::new(new_state())), "refusal").await,
        None
    );
}

/// The synthesized reason for an `authRequired` prompt REJECTION
/// (claude-agent-acp 0.74.0's mid-session sign-out). It must produce its
/// own code — reusing `refusal` would tell the user the agent declined the
/// work, when it actually declined the credentials — and it must stay
/// non-terminal, because the whole point of that arm in
/// `run_conversation_loop` is that the connection outlives the turn.
#[test]
fn turn_failure_error_event_maps_auth_required_without_killing_the_connection() {
    let Some(AcpEvent::Error {
        code,
        details,
        terminal,
        message,
        ..
    }) = turn_failure_error_event("auth_required", AgentType::ClaudeCode, None)
    else {
        panic!("auth_required should produce an error event");
    };
    assert_eq!(code.as_deref(), Some("turn_failed_auth_required"));
    assert!(details.is_none());
    assert!(!terminal, "a sign-out never kills the connection");
    assert!(message.contains("sign in"), "message was {message:?}");
}

#[test]
fn turn_failure_error_event_maps_each_empty_cause() {
    for (cause, expected) in [
        (EmptyTurnCause::NoOutput, "turn_failed_empty"),
        (
            EmptyTurnCause::ProtocolMismatch,
            "turn_failed_empty_protocol",
        ),
        (EmptyTurnCause::MetadataOnly, "turn_failed_empty_metadata"),
    ] {
        let report = EmptyTurnReport {
            cause,
            details: Some("evidence".into()),
        };
        let Some(AcpEvent::Error {
            code,
            details,
            terminal,
            ..
        }) = turn_failure_error_event("empty", AgentType::ClaudeCode, Some(&report))
        else {
            panic!("empty should produce an error event");
        };
        assert_eq!(code.as_deref(), Some(expected));
        assert_eq!(details.as_deref(), Some("evidence"));
        assert!(!terminal, "an empty turn never kills the connection");
    }

    // No report (a path that skipped diagnosis) keeps the original code.
    let Some(AcpEvent::Error { code, details, .. }) =
        turn_failure_error_event("empty", AgentType::ClaudeCode, None)
    else {
        panic!("empty should produce an error event");
    };
    assert_eq!(code.as_deref(), Some("turn_failed_empty"));
    assert!(details.is_none());
}

/// A turn that ends sweeps a question still parked on its connection:
/// `TurnComplete` took the card off every client, so nothing could answer it,
/// and while it stayed parked every later ask on the connection would be
/// refused. Reachable since Claude Code 2.1.286, whose MCP calls can move to
/// the background and outlive their turn.
#[tokio::test]
async fn a_turn_end_sweeps_the_questions_parked_on_its_connection() {
    let mut claude = AskSweepLoop::start().await;
    claude.open_turn("hello").await;
    assert_eq!(
        claude.question_sweeps(),
        0,
        "nothing is swept while the turn runs"
    );

    claude.respond.notify_one();
    claude
        .until("the turn end", |e| {
            matches!(e, AcpEvent::TurnComplete { .. })
        })
        .await;
    claude.until_question_sweeps(1).await;
    assert!(
        claude.sweeps_at_steer.lock().unwrap().is_empty(),
        "no steer was sent"
    );
    claude.shutdown().await;
}

/// Prompt A's response can win the turn loop's select while A's last
/// frames are still queued; if prompt B then answers at once (a slash
/// command) its response can win the same way. B ending must not make A's
/// stragglers look new — they would open a turn A's own `turn_completed`
/// then ends a second time.
#[test]
fn a_turn_ending_right_after_another_does_not_forget_it() {
    let straggler = |prompt_id: &str| {
        let frame = grok_chunk("agent_message_chunk", "x", Some(prompt_id));
        Dispatch::Notification(UntypedMessage::new(frame.0, frame.1).unwrap())
    };
    let mut cb = CodeBuddyLiveState::default();
    // What the active-turn loop does with a frame of the turn it runs: the
    // prompt id the dialect reads off it is remembered as ended.
    let Some(crate::acp::dialect::TurnFrame::PromptId { prompt_id, .. }) =
        raw_frame(&straggler("a")).and_then(|frame| {
            crate::acp::dialect::dialect_for(AgentType::Grok).turn_frame(&frame)
        })
    else {
        panic!("a stamped chunk names its prompt");
    };
    grok_turns(&mut cb).note_ended(&prompt_id);
    grok_turns(&mut cb).note_ended("b");
    assert!(grok_agent_turn_opener(&straggler("a"), AgentType::Grok, &mut cb).is_none());
    assert!(grok_agent_turn_opener(&straggler("b"), AgentType::Grok, &mut cb).is_none());

    // However many instant turns end before A's frames drain.
    for i in 0..64 {
        grok_turns(&mut cb).note_ended(&format!("later-{i}"));
    }
    assert!(grok_agent_turn_opener(&straggler("a"), AgentType::Grok, &mut cb).is_none());
    // A turn nobody has seen end still opens.
    assert!(grok_agent_turn_opener(&straggler("c"), AgentType::Grok, &mut cb).is_some());
}

/// claude-agent-acp's model selector values are aliases (`opus`). A turn
/// whose response attributes all of its counters to one model id is named
/// by that id; when the response lists several, the selector value stands.
#[tokio::test]
async fn a_recorded_turn_is_named_by_the_one_model_its_response_reports() {
    use crate::parsers::AgentParser as _;
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let agent_type = AgentType::custom("model-fixture").unwrap();
        let response = |models: &[&str]| {
            let mut response =
                agent_client_protocol::schema::v1::PromptResponse::new(StopReason::EndTurn);
            response.usage = Some(
                serde_json::from_value(serde_json::json!({
                    "inputTokens": 40, "outputTokens": 10, "totalTokens": 50
                }))
                .unwrap(),
            );
            let rows: Vec<_> = models
                .iter()
                .map(|model| {
                    serde_json::json!({"model": model, "token_count": {"totalTokens": 50}})
                })
                .collect();
            response.meta = Some(
                serde_json::from_value(serde_json::json!({"quota": {"model_usage": rows}}))
                    .unwrap(),
            );
            response
        };
        let mut lp = CustomLoop::start_with_responses(
            agent_type,
            vec![vec![custom_text("first")], vec![custom_text("second")]],
            vec![
                response(&["claude-opus-5-5"]),
                response(&["claude-opus-5-5", "claude-haiku-5-5"]),
            ],
        )
        .await;
        {
            let mut st = lp.state.write().await;
            st.config_options = Some(vec![SessionConfigOptionInfo {
                id: "model".to_string(),
                name: "Model".to_string(),
                description: None,
                category: Some("model".to_string()),
                kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                    current_value: "opus".to_string(),
                    options: vec![SessionConfigSelectOptionInfo {
                        value: "opus".to_string(),
                        name: "Opus".to_string(),
                        description: None,
                        reasoning_efforts: None,
                    }],
                    groups: Vec::new(),
                }),
                recommended_value: None,
            }]);
        }
        lp.run_turn("one", "first").await;
        lp.run_turn("two", "second").await;
        let detail = crate::parsers::acp_native::AcpNativeParser::new_in(
            agent_type,
            crate::paths::codeg_acp_transcripts_root(),
        )
        .get_conversation("s1")
        .unwrap();
        assert_eq!(detail.turns[1].model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(detail.turns[1].usage.as_ref().map(|u| u.input_tokens), Some(40));
        assert_eq!(detail.turns[3].model.as_deref(), Some("opus"));
        lp.shutdown().await;
    })
    .await;
}

/// Issue #903: a turn the agent runs on its own between two prompts — here
/// a background job's follow-up — together with the completion of the call
/// that started the job. Both reach codeg on the idle loop, and both have to
/// be in the history the conversation is rebuilt from once the next turn
/// ends (or the conversation is reopened).
#[tokio::test]
async fn a_turn_a_custom_agent_runs_on_its_own_stays_in_its_history() {
    let home = tempfile::tempdir().expect("tempdir");
    let home_str = home.path().to_string_lossy().into_owned();
    // The recorder resolves its root from the process-global `CODEG_HOME`;
    // temp_env serializes this against every other test that pins it.
    let turns = temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut lp = CustomLoop::start(vec![
            vec![
                custom_update(serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "job-1",
                    "title": "Bash",
                    "kind": "execute",
                    "status": "in_progress",
                    "rawInput": {"command": "sleep 30 && echo done"},
                })),
                custom_text("Started the job."),
            ],
            vec![custom_text("You're welcome.")],
        ])
        .await;

        // Opening a session does not start a conversation: a greeting sent
        // before the first prompt stays out of the history, as it stays
        // out of the live view.
        lp.agent_sends(vec![custom_text("Welcome!"), grok_barrier()]);
        lp.until_barrier().await;

        lp.run_turn("start the job", "Started the job.").await;

        // The job outlives its turn: the agent reports the call done and
        // carries on by itself, with no `session/prompt` around any of it.
        lp.agent_sends(vec![
            custom_update(serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "job-1",
                "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "done"}}],
            })),
            custom_text("The job finished."),
            grok_barrier(),
        ]);
        lp.until_barrier().await;

        // The end of the next turn is when the conversation is rebuilt from
        // history.
        lp.run_turn("thanks", "You're welcome.").await;
        lp.shutdown().await;
        recorded_custom_turns().await
    })
    .await;

    assert_eq!(
        turn_shape(&turns),
        vec![
            r#"User: text "start the job""#,
            r#"Assistant: call job-1 Bash | text "Started the job." | result job-1 "done""#,
            r#"Assistant: text "The job finished.""#,
            r#"User: text "thanks""#,
            r#"Assistant: text "You're welcome.""#,
        ]
    );
}
