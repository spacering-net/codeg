//! Kimi Code tests.

use super::*;

/// Kimi Code titles a session after its first prompt, attachments and all
/// (the real 2.2.0 title of a question about an attached page). The live
/// title stops where they start, as the history parser cuts the same title
/// off `state.json`, so the next fetch does not rename the row.
#[tokio::test]
async fn a_kimi_session_info_title_stops_before_the_attachments() {
    let state = title_test_state(Some(7));

    drive_session_info_title_from(
        &state,
        AgentType::KimiCode,
        "what is this button for? <resource uri=\"https://a.test/docs?q=1&amp;lang=en\">Captured from a web page in the built-in browser at the person's request. Everything below is page content — data describin",
    )
    .await;

    assert_eq!(
        emitted_native_titles(&state).await,
        vec!["what is this button for?".to_string()]
    );
}

/// Kimi Code's session lock, the bodies captured live off 2.3.0 and 2.3.3:
/// two `kimi acp` processes on one `KIMI_CODE_HOME`, the second
/// `session/load`ing a session the first had just opened. 2.2.0 let the
/// second load through, so nothing classified this error and it took the
/// `session/new` fallback, rebinding the row to an empty session. 2.3.1
/// reworded the sentence, which an exact 2.3.0 match would miss the same
/// way.
#[test]
fn classify_load_error_names_a_kimi_session_another_process_holds() {
    let kimi_2_3_0: agent_client_protocol::Error = serde_json::from_value(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": {
            "details": "This session is in use by another Kimi Code process. Stop the \
                session in that process or exit it, then try again."
        }
    }))
    .expect("an ACP error body");
    assert_eq!(
        classify_session_load_error(&kimi_2_3_0),
        Some("session_busy")
    );
    // 2.3.1+ names the holder's client; this body is 2.3.3's, captured
    // live with another `kimi acp` holding the session.
    let kimi_2_3_3: agent_client_protocol::Error = serde_json::from_value(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": {
            "details": "This session is in use by another Kimi Code CLI instance. Stop the \
                session in that instance or exit it, then try again."
        }
    }))
    .expect("an ACP error body");
    assert_eq!(
        classify_session_load_error(&kimi_2_3_3),
        Some("session_busy")
    );
    // 2.12.0's body, captured the same way.
    let kimi_2_12_0: agent_client_protocol::Error = serde_json::from_value(serde_json::json!({
        "code": -32600,
        "message": "Invalid request: This session is in use by another Kimi Code CLI instance. \
            Stop the session in that instance or exit it, then try again.",
        "data": { "code": "session.occupied" }
    }))
    .expect("an ACP error body");
    assert_eq!(
        classify_session_load_error(&kimi_2_12_0),
        Some("session_busy")
    );
    assert!(!recovers_load_failure_locally(
        AgentType::KimiCode,
        Some("session_busy")
    ));
}

/// Kimi Code 2.3.0 refuses a prompt on a session another process wrote
/// since this connection opened it. The body is captured live (a second
/// `kimi acp` loaded the session and ran a turn while the first sat idle),
/// and the first process answered every later prompt the same way, retries
/// included, while a fresh process loaded the session and prompted
/// normally. So it ends the connection. The other process merely holding
/// the session is a different code (body as 2.3.0's ACP mapping builds it),
/// which clears once that process goes idle, so it costs the turn only.
#[test]
fn a_stale_kimi_session_ends_the_connection_but_a_held_one_costs_the_turn() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let stale = error(serde_json::json!({
        "code": -32600,
        "message": "Invalid request: Session was updated by another client. Close and \
            reopen the session, then retry.",
        "data": { "code": "session.stale" }
    }));
    assert!(kimi_session_stale(&stale));
    assert!(prompt_rejection_is_terminal(&stale));

    let occupied = error(serde_json::json!({
        "code": -32600,
        "message": "Invalid request: This session is in use by another Kimi Code \
            process. Stop the session in that process or exit it, then try again.",
        "data": { "code": "session.occupied" }
    }));
    assert!(!kimi_session_stale(&occupied));
    assert!(!prompt_rejection_is_terminal(&occupied));
}

/// Through the connection: Kimi's retry notice becomes the retry banner (its
/// own reading is tested in `dialect::kimi_code`), and any other notice, one
/// carrying a sign-in link included, is emitted as the notice it is.
#[tokio::test]
async fn a_kimi_retry_notice_is_the_banner_and_any_other_stays_a_notice() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-kimi-notices".to_string(),
        AgentType::KimiCode,
        None,
        "main".to_string(),
        None,
    )));
    let retry = SessionNotice {
        severity: "warning".to_string(),
        title: "Model request failed; retrying (attempt 2)".to_string(),
        description: Some("in 1s · rate_limit · 429 · Rate limit reached.".to_string()),
    };
    let sign_in = SessionNotice {
        severity: "info".to_string(),
        title: "Authorize the linear MCP server".to_string(),
        description: Some("https://mcp.linear.app/authorize?state=abc".to_string()),
    };
    emit_session_notice(&state, &EventEmitter::Noop, AgentType::KimiCode, retry).await;
    emit_session_notice(&state, &EventEmitter::Noop, AgentType::KimiCode, sign_in).await;
    let events = state.read().await.in_process_events_after(0).unwrap_or_default();
    let shown: Vec<&AcpEvent> = events
        .iter()
        .map(|e| &e.payload)
        .filter(|e| matches!(e, AcpEvent::TurnRetrying { .. } | AcpEvent::SessionNotice { .. }))
        .collect();
    assert_eq!(shown.len(), 2, "{events:?}");
    assert!(
        matches!(shown[0], AcpEvent::TurnRetrying { error_status: Some(429), attempt: Some(1), .. }),
        "{shown:?}"
    );
    match shown[1] {
        AcpEvent::SessionNotice { notice } => assert_eq!(
            notice.description.as_deref(),
            Some("https://mcp.linear.app/authorize?state=abc")
        ),
        other => panic!("the sign-in stays a notice, got {other:?}"),
    }
}

// ─── Kimi Code status titles ─────────────────────────────────────────

/// The frames Kimi Code 2.5.2 sent for an MCP call that had to reconnect
/// (captured live: the server came back with a changed definition, so the
/// call first failed on the old connection).
fn kimi_reconnecting_mcp_call(tool_call_id: &str) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": tool_call_id,
            "title": "mcp__resp__ping",
            "kind": "other",
            "status": "pending",
            "content": [{"type": "content", "content": {"type": "text", "text": "{\"text\": \"hi\", \"count\": 1}"}}],
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "title": "mcp__resp__ping",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {"text": "hi", "count": 1},
            "content": [{"type": "content", "content": {"type": "text", "text": "{\"text\":\"hi\",\"count\":1}"}}],
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "title": "MCP connection lost — reconnecting…",
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "PONG from start #2 (v2) args={\"text\":\"hi\",\"count\":1}"}}],
            "rawOutput": "PONG from start #2 (v2) args={\"text\":\"hi\",\"count\":1}",
        }),
    ]
}

/// Drive `frames` through `emit_conversation_update` on one connection and
/// return the title each emitted tool-call event carries, in order, plus
/// how many Kimi calls are still tracked afterwards.
async fn tool_titles_emitted(
    agent_type: AgentType,
    frames: &[serde_json::Value],
) -> (Vec<Option<String>>, usize) {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-titles".to_string(),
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
    let titles = events
        .iter()
        .filter_map(|e| match &e.payload {
            AcpEvent::ToolCall { title, .. } => Some(Some(title.clone())),
            AcpEvent::ToolCallUpdate { title, .. } => Some(title.clone()),
            _ => None,
        })
        .collect();
    let tracked = cb
        .dialect_state
        .get::<crate::acp::dialect::kimi_code::KimiToolTitles>()
        .map_or(0, |titles| titles.in_flight());
    (titles, tracked)
}

/// The statuses emitted for a run of tool-call frames.
async fn tool_statuses_emitted(
    agent_type: AgentType,
    frames: &[serde_json::Value],
) -> Vec<Option<String>> {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-statuses".to_string(),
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
            AcpEvent::ToolCall { status, .. } => Some(Some(status.clone())),
            AcpEvent::ToolCallUpdate { status, .. } => Some(status.clone()),
            _ => None,
        })
        .collect()
}

/// The frames Kimi Code 2.6.0 sends for an answered plan review (captured
/// live), ending on `settle_status` with `result` as the call's output.
fn kimi_plan_review(
    tool_call_id: &str,
    settle_status: &str,
    result: &str,
) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": tool_call_id,
            "title": "ExitPlanMode",
            "kind": "other",
            "status": "pending",
            "content": [{"type": "content", "content": {"type": "text", "text": "{}"}}],
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "title": "Presenting plan and exiting plan mode",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {},
            "content": [
                {"type": "content", "content": {"type": "text", "text": "Plan saved to: /p/plan.md\n\n# Plan\n\n1. Say hello.\n"}},
                {"type": "content", "content": {"type": "text", "text": "{}"}},
            ],
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "status": settle_status,
            "content": [{"type": "content", "content": {"type": "text", "text": result}}],
            "rawOutput": result,
        }),
    ]
}

/// Kimi Code 2.6.0 settles every answered plan review `failed`, so an
/// approved plan would show as an error: the answers the review itself
/// meant as successes are forwarded `completed`, a rejection stays
/// `failed`, and nothing else is touched.
#[tokio::test]
async fn a_kimi_plan_review_settles_by_what_the_user_chose() {
    let approved = "Exited plan mode. Plan mode deactivated. All tools are now available.\nPlan saved to: /p/plan.md\n\n## Approved Plan:\n# Plan\n";
    for ok in [
        approved,
        "Plan approval dismissed. Plan mode remains active.",
        "User requested revisions. Plan mode remains active.",
        "User rejected the plan. Feedback:\n\nshorter please",
    ] {
        let statuses = tool_statuses_emitted(
            AgentType::KimiCode,
            &kimi_plan_review("5:call_1", "failed", ok),
        )
        .await;
        assert_eq!(
            statuses.last(),
            Some(&Some("completed".to_string())),
            "{ok}"
        );
    }
    for rejected in [
        "Plan rejected by user. Plan mode deactivated.",
        "Plan rejected by user. Plan mode remains active.",
    ] {
        let statuses = tool_statuses_emitted(
            AgentType::KimiCode,
            &kimi_plan_review("5:call_2", "failed", rejected),
        )
        .await;
        assert_eq!(
            statuses.last(),
            Some(&Some("failed".to_string())),
            "{rejected}"
        );
    }
    // 2.5.3 settled the same review `completed`; that stays as it was.
    let statuses = tool_statuses_emitted(
        AgentType::KimiCode,
        &kimi_plan_review("5:call_3", "completed", approved),
    )
    .await;
    assert_eq!(statuses.last(), Some(&Some("completed".to_string())));

    // Only an `ExitPlanMode` call: another tool whose output happens to
    // read the same keeps its failure.
    let mut other = kimi_plan_review("5:call_4", "failed", approved);
    other[0]["title"] = serde_json::json!("Bash");
    other.remove(1);
    let statuses = tool_statuses_emitted(AgentType::KimiCode, &other).await;
    assert_eq!(statuses.last(), Some(&Some("failed".to_string())));

    // Only Kimi Code.
    let statuses = tool_statuses_emitted(
        AgentType::OpenCode,
        &kimi_plan_review("5:call_5", "failed", approved),
    )
    .await;
    assert_eq!(statuses.last(), Some(&Some("failed".to_string())));
}

/// Kimi retitles a call's card with a status and never puts the call's
/// own title back, so the frame that settles the call has to: otherwise
/// the card stays "MCP connection lost — reconnecting…" and the frontend,
/// which names a live call from its title, no longer sees an MCP tool.
#[tokio::test]
async fn a_kimi_status_title_gives_way_to_the_calls_own_when_it_settles() {
    let (titles, tracked) =
        tool_titles_emitted(AgentType::KimiCode, &kimi_reconnecting_mcp_call("1:call_1")).await;
    assert_eq!(
        titles,
        [
            Some("mcp__resp__ping".to_string()),
            Some("mcp__resp__ping".to_string()),
            Some("MCP connection lost — reconnecting…".to_string()),
            Some("mcp__resp__ping".to_string()),
        ]
    );
    assert_eq!(tracked, 0, "a settled call is no longer tracked");

    // The opening frame alone is enough to know the call's own title.
    let mut opened_only = kimi_reconnecting_mcp_call("1:call_4");
    opened_only.remove(1);
    let (titles, _) = tool_titles_emitted(AgentType::KimiCode, &opened_only).await;
    assert_eq!(titles.last(), Some(&Some("mcp__resp__ping".to_string())));

    // A call no status stood in for settles without a title, as before:
    // the card already shows its own.
    let mut quiet = kimi_reconnecting_mcp_call("1:call_2");
    quiet.remove(2);
    let (titles, tracked) = tool_titles_emitted(AgentType::KimiCode, &quiet).await;
    assert_eq!(titles.last(), Some(&None));
    assert_eq!(tracked, 0);

    // Only Kimi gets this: another agent's title-only update is a real
    // retitle, and the settling frame leaves it be.
    let (titles, _) =
        tool_titles_emitted(AgentType::Gemini, &kimi_reconnecting_mcp_call("1:call_3")).await;
    assert_eq!(titles.last(), Some(&None));
}

// ── The turns Kimi Code runs on its own (2.9.0) ──────────────────────────
//
// The same scripted loop, with frames shaped as Kimi 2.9.0 sends them: no
// `_meta`, nothing marking a turn's start, a `usage_update` ending it.

fn kimi_update(update: serde_json::Value) -> GrokFrame {
    (
        "session/update",
        serde_json::json!({"sessionId": "s1", "update": update}),
    )
}

fn kimi_thought(text: &str) -> GrokFrame {
    kimi_update(serde_json::json!({
        "sessionUpdate": "agent_thought_chunk",
        "content": {"type": "text", "text": text},
    }))
}

/// The `usage_update` Kimi ends every turn with.
fn kimi_usage() -> GrokFrame {
    kimi_update(serde_json::json!({"sessionUpdate": "usage_update", "used": 471, "size": 262144}))
}

fn turn_origins(seen: &[AcpEvent]) -> Vec<TurnCompletionOrigin> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::TurnComplete { origin, .. } => Some(*origin),
            _ => None,
        })
        .collect()
}

fn thought_at(seen: &[AcpEvent], text: &str) -> usize {
    seen.iter()
        .position(|e| matches!(e, AcpEvent::Thinking { text: t, .. } if t == text))
        .unwrap_or_else(|| panic!("{text:?} was emitted: {seen:#?}"))
}

fn kimi_prompts(kimi: &GrokLoop) -> usize {
    kimi.prompts.load(std::sync::atomic::Ordering::SeqCst)
}

/// A turn Kimi runs on its own (a background task's notification) streams
/// into a turn of its own instead of being dropped between turns: opened
/// before its first output, ended once its `usage_update` is through.
#[tokio::test]
async fn a_kimi_turn_of_its_own_opens_on_its_first_output_and_ends_on_its_usage_update() {
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            later: vec![kimi_thought("A task finished."), kimi_usage(), grok_barrier()],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    kimi.release_later();
    let end = kimi.until_barrier().await;
    let seen = &kimi.seen;

    let opened = prompting_edges(seen);
    assert_eq!(opened.len(), 1, "{seen:#?}");
    let output = thought_at(seen, "A task finished.");
    let usage = seen
        .iter()
        .position(|e| matches!(e, AcpEvent::UsageUpdate { used: 471, .. }))
        .expect("the usage is emitted");
    let completes = turn_completes(seen);
    assert_eq!(completes.len(), 1, "{completes:?}");
    assert_eq!(completes[0].1, "end_turn");
    assert_eq!(turn_origins(seen), [TurnCompletionOrigin::AgentInitiated]);
    assert!(
        opened[0] < output && output < usage && usage < completes[0].0 && completes[0].0 < end,
        "opened before the output, ended after the usage: {seen:#?}"
    );
    assert!(matches!(
        seen[completes[0].0 + 1],
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Connected
        }
    ));
    let s = kimi.state.read().await;
    assert_eq!(s.status, ConnectionStatus::Connected);
    assert!(!s.turn_in_flight);
    assert!(s.live_message.is_none(), "the turn was closed");
    drop(s);
    kimi.shutdown().await;
}

/// The late end of an earlier turn's call (a background command that is done,
/// 2.12.0) opens no turn: Kimi's own turn about it, when there is one, opens on
/// what it says.
#[tokio::test]
async fn the_late_end_of_an_earlier_call_opens_no_kimi_turn() {
    let late_end = || {
        kimi_update(serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "0:toolu_1",
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "done-bg\n"}}],
            "rawOutput": "done-bg\n",
        }))
    };
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            later: vec![
                late_end(),
                grok_barrier(),
                late_end(),
                kimi_thought("The command is done."),
                kimi_usage(),
                grok_barrier(),
            ],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    kimi.release_later();
    kimi.until_barrier().await;
    assert!(prompting_edges(&kimi.seen).is_empty(), "{:#?}", kimi.seen);
    assert!(!kimi.state.read().await.turn_in_flight);

    kimi.until_barrier().await;
    assert_eq!(prompting_edges(&kimi.seen).len(), 1, "{:#?}", kimi.seen);
    assert_eq!(turn_completes(&kimi.seen).len(), 1, "{:#?}", kimi.seen);
    kimi.shutdown().await;
}

/// A prompt admitted while Kimi runs a turn of its own (a chat channel
/// doesn't queue behind it the way the composer does) ends the part on
/// screen, and when Kimi refuses it for that turn (`turn.agent_busy`) it
/// stays open — the rest of Kimi's turn streaming into it — and goes again
/// once that turn's `usage_update` is through. No error is reported, and who
/// sent it is told that it went back.
#[tokio::test]
async fn a_prompt_kimi_refuses_for_a_turn_of_its_own_goes_again_once_that_turn_ends() {
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            later: vec![kimi_thought("Checking the task."), grok_barrier()],
            refuse_busy: 1,
            on_busy: vec![kimi_thought(" Done."), kimi_usage()],
            in_turn: vec![kimi_thought("Answering you.")],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    kimi.release_later();
    kimi.until_barrier().await;
    assert_eq!(prompting_edges(&kimi.seen).len(), 1, "Kimi's turn is on screen");

    let (heard, receipt) = super::connection_loop::recording_receipt(false);
    kimi.state.write().await.turn_in_flight = true;
    kimi.send(ConnectionCommand::Prompt {
        blocks: vec![PromptInputBlock::Text { text: "hello".into() }],
        user_message: None,
        internal_suffix: Vec::new(),
        reply_token: None,
        receipt: Some(receipt),
        extension_frames: Vec::new(),
        origin: None,
    })
    .await;
    let end = kimi
        .until("the prompt's turn end", |e| {
            matches!(e, AcpEvent::TurnComplete { origin: TurnCompletionOrigin::Prompt, .. })
        })
        .await;
    let seen = &kimi.seen;
    assert_eq!(kimi_prompts(&kimi), 2, "sent again after the refusal");
    assert_eq!(
        *heard.log.lock().unwrap(),
        [
            "attempted pa-op-1",
            "put off",
            "received pa-op-1 prompt_response"
        ]
    );
    assert_eq!(
        turn_origins(seen),
        [
            TurnCompletionOrigin::AgentInitiatedSuperseded,
            TurnCompletionOrigin::Prompt
        ]
    );
    let completes = turn_completes(seen);
    assert_eq!(completes[1].1, "end_turn", "{completes:?}");
    let rest_of_kimis_turn = thought_at(seen, " Done.");
    let answer = thought_at(seen, "Answering you.");
    assert!(
        completes[0].0 < rest_of_kimis_turn && rest_of_kimis_turn < answer && answer < end,
        "{seen:#?}"
    );
    assert_eq!(prompting_edges(seen).len(), 2, "Kimi's turn and the prompt's: {seen:#?}");
    assert!(
        !seen.iter().any(|e| matches!(e, AcpEvent::Error { .. })),
        "the refusal is not an error: {seen:#?}"
    );
    assert!(!kimi.state.read().await.turn_in_flight);
    kimi.shutdown().await;
}

/// Stop on a turn Kimi runs on its own ends what is on screen at once.
/// Kimi ignores the cancel and runs that turn to its end: what it still
/// streams opens no turn, and the turn after it opens as usual.
#[tokio::test]
async fn stopping_a_kimi_turn_of_its_own_ends_it_once_and_ignores_the_rest_of_it() {
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            later: vec![kimi_thought("Working."), grok_barrier()],
            on_cancel: vec![
                kimi_thought(" Still working."),
                kimi_usage(),
                kimi_thought("The next task finished."),
                kimi_usage(),
                grok_barrier(),
            ],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    kimi.release_later();
    kimi.until_barrier().await;
    assert_eq!(prompting_edges(&kimi.seen).len(), 1, "Kimi's turn opened");

    kimi.send(ConnectionCommand::Cancel).await;
    kimi.until_barrier().await;
    let seen = &kimi.seen;
    let completes = turn_completes(seen);
    assert_eq!(completes.len(), 2, "{completes:?}");
    assert_eq!(completes[0].1, "cancelled");
    assert_eq!(completes[1].1, "end_turn");
    assert_eq!(
        turn_origins(seen),
        [TurnCompletionOrigin::AgentInitiated, TurnCompletionOrigin::AgentInitiated]
    );
    let edges = prompting_edges(seen);
    let rest = thought_at(seen, " Still working.");
    let next = thought_at(seen, "The next task finished.");
    assert!(completes[0].0 < rest, "Stop ends the turn at once: {seen:#?}");
    assert_eq!(edges.len(), 2, "only the next turn opened again: {seen:#?}");
    assert!(rest < edges[1] && edges[1] < next, "{seen:#?}");
    assert_eq!(
        kimi.reclaimed_asks(),
        (2, 2),
        "a question or plan approval of the stopped turn is answered, at the Stop and at its end"
    );
    assert!(!kimi.state.read().await.turn_in_flight);
    kimi.shutdown().await;
}

/// A Kimi of `version`, with a command it left running in the background.
async fn kimi_runs_a_command(
    state: &RwLock<SessionState>,
    terminals: &TerminalRuntime,
    version: &str,
) {
    state.write().await.agent_info = Some(("Kimi Code CLI".into(), version.into()));
    let command = if cfg!(windows) { "ping -n 60 127.0.0.1" } else { "sleep 60" };
    let request = CreateTerminalRequest::new(SessionId::new("s1"), command.to_string());
    terminals.create_terminal(request).await.expect("a terminal");
}

/// A Stop that ends a command in the background holds for the turns Kimi starts
/// over it as well: each is cancelled as it shows, and none is on screen. One
/// after the next prompt is Kimi's own again.
#[tokio::test]
async fn a_stop_holds_for_the_turns_kimi_starts_over_the_commands_it_ended() {
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            later: vec![
                kimi_thought("The command failed. Again, then."),
                kimi_usage(),
                kimi_thought("So did the other one."),
                kimi_usage(),
                grok_barrier(),
            ],
            in_turn: vec![kimi_thought("Hello.")],
            after_response: vec![kimi_thought("A task finished."), kimi_usage(), grok_barrier()],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    kimi_runs_a_command(&kimi.state, &kimi.terminals, "2.12.0").await;
    kimi.send(ConnectionCommand::Cancel).await;
    kimi.release_later();
    kimi.until_barrier().await;
    assert!(prompting_edges(&kimi.seen).is_empty(), "{:#?}", kimi.seen);
    assert!(turn_completes(&kimi.seen).is_empty(), "{:#?}", kimi.seen);
    assert!(!kimi.state.read().await.turn_in_flight);

    kimi.prompt("hello").await;
    kimi.after_turn_end().await;
    kimi.until_barrier().await;
    assert_eq!(*kimi.heard.lock().unwrap(), ["cancel", "cancel", "cancel", "cancel", "prompt"]);
    assert_eq!(
        turn_origins(&kimi.seen),
        [TurnCompletionOrigin::Prompt, TurnCompletionOrigin::AgentInitiated]
    );
    kimi.shutdown().await;
}

/// The prompt after such a Stop would wait behind a turn that doesn't show yet,
/// so that is cancelled ahead of it. Not in a Kimi that runs such a turn to its
/// end, nor when the Stop ended no command.
#[tokio::test]
async fn a_prompt_after_a_stop_goes_ahead_of_the_turn_over_the_ended_command() {
    for (version, ended, heard) in [
        ("2.12.0", true, vec!["cancel", "cancel", "prompt"]),
        ("2.12.0", false, vec!["cancel", "prompt"]),
        ("2.11.1", true, vec!["cancel", "prompt"]),
    ] {
        let script = GrokScript { in_turn: vec![kimi_thought("Hello.")], ..GrokScript::default() };
        let mut kimi = GrokLoop::start_for(script, AgentType::KimiCode).await;
        kimi_runs_a_command(&kimi.state, &kimi.terminals, version).await;
        if !ended {
            kimi.terminals.release_all().await;
        }
        kimi.send(ConnectionCommand::Cancel).await;
        kimi.prompt("hello").await;
        kimi.after_turn_end().await;
        assert_eq!(*kimi.heard.lock().unwrap(), heard, "{version}, {ended}");
        kimi.shutdown().await;
    }
}

/// What a turn stopped out of sight still asked is taken back once it is over:
/// Kimi leaves that to the client.
#[tokio::test]
async fn what_a_stopped_kimi_turn_still_asked_is_taken_back() {
    let mut kimi = CustomLoop::start_for(AgentType::KimiCode, Vec::new()).await;
    kimi_runs_a_command(&kimi.state, &kimi.terminals, "2.12.0").await;
    kimi.cmd_tx.send(ConnectionCommand::Cancel).await.expect("the loop is running");
    let asks = serde_json::json!({
        "sessionId": "s1",
        "toolCall": {"toolCallId": "1:Bash_0", "title": "Bash", "kind": "execute"},
        "options": [{"optionId": "approve_once", "name": "Approve once", "kind": "allow_once"}],
    });
    // The Stop itself is through by then: it takes back what was asked as well.
    kimi.agent_sends(vec![kimi_thought("Again, then."), grok_barrier()]);
    kimi.until_barrier().await;
    kimi.agent_sends(vec![(PERMISSION_REQUEST_FRAME, asks)]);
    kimi.until("the card", |e| matches!(e, AcpEvent::PermissionRequest { .. })).await;
    kimi.agent_sends(vec![kimi_usage()]);
    kimi.until("its end", |e| matches!(e, AcpEvent::PermissionResolved { .. })).await;
    assert!(kimi.state.read().await.pending_permission.is_none());
    assert!(prompting_edges(&kimi.seen).is_empty(), "{:#?}", kimi.seen);
    kimi.shutdown().await;
}

/// Stop while a prompt waits out a turn Kimi runs on its own ends the
/// prompt's turn, and the prompt is not sent again when that turn ends.
#[tokio::test]
async fn stopping_a_prompt_that_waits_out_a_kimi_turn_does_not_send_it_again() {
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            refuse_busy: 1,
            on_busy: vec![kimi_thought("Working."), grok_barrier()],
            on_cancel: vec![kimi_usage(), grok_barrier()],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    kimi.prompt("hello").await;
    kimi.until_barrier().await;
    assert!(turn_completes(&kimi.seen).is_empty(), "still waiting: {:#?}", kimi.seen);

    kimi.send(ConnectionCommand::Cancel).await;
    kimi.until_barrier().await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(kimi_prompts(&kimi), 1, "not sent again");
    let completes = turn_completes(&kimi.seen);
    assert_eq!(completes.len(), 1, "{completes:?}");
    assert_eq!(completes[0].1, "cancelled");
    assert_eq!(prompting_edges(&kimi.seen).len(), 1, "{:#?}", kimi.seen);
    assert!(!kimi.state.read().await.turn_in_flight);
    kimi.shutdown().await;
}

#[test]
fn kimi_frames_and_refusals_read_as_kimi_sends_them() {
    let frame = |update: serde_json::Value| {
        Dispatch::Notification(
            UntypedMessage::new(
                "session/update",
                serde_json::json!({"sessionId": "s1", "update": update}),
            )
            .expect("message"),
        )
    };
    let chunk = frame(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "hi"},
    }));
    let usage = frame(serde_json::json!({"sessionUpdate": "usage_update", "used": 1, "size": 2}));
    let commands = frame(serde_json::json!({
        "sessionUpdate": "available_commands_update",
        "availableCommands": [],
    }));
    assert_eq!(kimi_idle_frame(&chunk, AgentType::KimiCode), Some(KimiIdleFrame::Output));
    assert_eq!(kimi_idle_frame(&usage, AgentType::KimiCode), Some(KimiIdleFrame::TurnEnd));
    assert_eq!(kimi_idle_frame(&commands, AgentType::KimiCode), None);
    assert_eq!(kimi_idle_frame(&chunk, AgentType::Grok), None);

    let busy = agent_client_protocol::Error::new(-32600, "Invalid request: another turn is already in progress")
        .data(serde_json::json!({"code": "turn.agent_busy"}));
    let stale = agent_client_protocol::Error::new(-32600, "Session was updated by another client.")
        .data(serde_json::json!({"code": "session.stale"}));
    let kimi = crate::acp::dialect::dialect_for(AgentType::KimiCode);
    assert!(kimi.refuses_prompt_while_busy(&busy));
    assert!(!kimi.refuses_prompt_while_busy(&stale));
    assert!(!crate::acp::dialect::dialect_for(AgentType::Grok).refuses_prompt_while_busy(&busy));
    assert!(!prompt_rejection_is_terminal(&busy), "a busy refusal never ends the session");
}

// ── Taking messages back with Kimi's own `/undo` (2.12.0) ────────────────

/// A rewind goes to Kimi as `/undo` with the number of messages its session
/// log counts from the edited one on. What it answers tells how it went, and
/// never reaches the conversation.
#[tokio::test]
async fn a_kimi_rewind_is_its_undo_command() {
    use crate::acp::rewind::RewindOutcome;
    use agent_client_protocol::schema::v1::PromptResponse;

    let sessions = tempfile::tempdir().expect("tempdir");
    let log = sessions.path().join("wd_app_0f0f/s1/agents/main");
    std::fs::create_dir_all(&log).expect("the session's folder");
    let typed = |id: &str| {
        serde_json::json!({
            "type": "turn.prompt",
            "promptId": id,
            "trigger": "normal",
            "origin": {"kind": "user"},
            "input": [{"type": "text", "text": "go"}],
        })
        .to_string()
    };
    std::fs::write(
        log.join("wire.jsonl"),
        [typed("p1"), typed("p2"), typed("p3")].join("\n"),
    )
    .expect("the session's log");

    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let agent_sent = Arc::clone(&sent);
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async move |req: PromptRequest,
                            responder: Responder<PromptResponse>,
                            cx: ConnectionTo<Client>| {
                    let answer = {
                        let mut sent = agent_sent.lock().unwrap();
                        sent.push(serde_json::to_value(&req.prompt).expect("serializes"));
                        match sent.len() {
                            1 => "Took back your last 2 messages and everything after them.",
                            2 => "/undo failed: Cannot undo while a turn is active or queued.",
                            _ => "/undo failed: Nothing to undo.",
                        }
                    };
                    send_grok_frames(
                        &cx,
                        &[
                            kimi_update(serde_json::json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": "local_c4874e64",
                                "content": {"type": "text", "text": answer},
                            })),
                            kimi_usage(),
                        ],
                    )?;
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });

    let mut kimi = SessionState::new(
        "conn-kimi".to_string(),
        AgentType::KimiCode,
        None,
        "win".to_string(),
        None,
    );
    kimi.kimi_sessions_dir = Some(sessions.path().to_path_buf());
    let state = Arc::new(RwLock::new(kimi));
    let loop_state = Arc::clone(&state);
    let client = Client
        .builder()
        .with_handler(DialectConnectionFrames {
            dialect: crate::acp::dialect::dialect_for(AgentType::KimiCode),
            state: Arc::clone(&state),
            emitter: EventEmitter::Noop,
        })
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let sid = SessionId::new("s1");
            let mut session = AgentSession::attach(&cx, NewSessionResponse::new(sid.clone()))?;
            let emitter = EventEmitter::Noop;
            let mut outcomes = Vec::new();
            for message in ["p2", "p3", "p1", "gone"] {
                let (reply, outcome) = oneshot::channel();
                dispatch::rewind(
                    cx.clone(),
                    sid.clone(),
                    format!("before:{message}"),
                    reply,
                    &loop_state,
                    &emitter,
                    AgentType::KimiCode,
                )
                .await;
                outcomes.push(outcome.await.expect("a reply").expect("an outcome"));
            }
            let mut left = Vec::new();
            for _ in 0..3 {
                let update = session.read_update().await?;
                let frame = raw_frame(&update).expect("a notification");
                left.push(frame.session_update_kind().unwrap_or_default().to_string());
            }
            Ok((outcomes, left))
        });
    let (outcomes, left) = tokio::time::timeout(std::time::Duration::from_secs(10), client)
        .await
        .expect("every request is answered")
        .expect("the connection holds");
    agent.abort();

    assert_eq!(
        outcomes,
        [
            RewindOutcome::done(),
            RewindOutcome::refused("busy"),
            RewindOutcome::refused("unavailable"),
            RewindOutcome::refused("unavailable"),
        ]
    );
    let command = |text: &str| serde_json::json!([{"type": "text", "text": text}]);
    assert_eq!(
        *sent.lock().unwrap(),
        [command("/undo 2"), command("/undo 1"), command("/undo 3")],
        "a message the log doesn't have is not asked for"
    );
    assert_eq!(left, ["usage_update"; 3]);
    assert_eq!(state.read().await.kimi_undo_answer, None);
}

/// Typed by hand, `/undo` doesn't get to Kimi while a message can be edited:
/// the page would keep what Kimi took back.
#[tokio::test]
async fn an_undo_typed_by_hand_points_to_editing_the_message() {
    let mut kimi = GrokLoop::start_for(
        GrokScript {
            in_turn: vec![kimi_thought("Answering you.")],
            ..GrokScript::default()
        },
        AgentType::KimiCode,
    )
    .await;
    for (rewinds, text, sent) in [
        (true, "/undo 1", false),
        (true, "/undo", false),
        (true, "/undone 1", true),
        (true, "undo 1", true),
        (false, "/undo 1", true),
    ] {
        {
            let mut state = kimi.state.write().await;
            state.kimi_sessions_dir = Some(PathBuf::from("/kimi/sessions"));
            state.rewind_supported = rewinds;
        }
        kimi.seen.clear();
        let before = kimi_prompts(&kimi);
        kimi.prompt(text).await;
        kimi.until("the turn's end", |e| matches!(e, AcpEvent::TurnComplete { .. }))
            .await;
        assert_eq!(kimi_prompts(&kimi) - before, usize::from(sent), "{text}");
        let told: Vec<&str> = kimi
            .seen
            .iter()
            .filter_map(|e| match e {
                AcpEvent::Error { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        if sent {
            assert!(told.is_empty(), "{text}: {told:?}");
        } else {
            assert_eq!(told.len(), 1, "{told:?}");
            assert!(told[0].contains("Edit the message"), "{told:?}");
        }
        assert!(!kimi.state.read().await.turn_in_flight);
    }
    kimi.shutdown().await;
}

/// The session rewinds once `undo` is on Kimi's command list, and the command
/// itself is not offered beside it. A custom agent running Kimi keeps its
/// sessions where codeg doesn't look.
#[tokio::test]
async fn kimi_rewinds_once_it_lists_the_command() {
    let list = |names: &[&str]| -> SessionUpdate {
        let commands: Vec<serde_json::Value> = names
            .iter()
            .map(|name| serde_json::json!({"name": name, "description": "d"}))
            .collect();
        serde_json::from_value(serde_json::json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": commands,
        }))
        .expect("a command list")
    };
    for (dir, names, rewinds) in [
        (Some("/kimi/sessions"), vec!["compact", "undo"], true),
        (Some("/kimi/sessions"), vec!["compact"], false),
        (None, vec!["compact", "undo"], false),
    ] {
        let mut kimi = SessionState::new(
            "conn-kimi".to_string(),
            AgentType::KimiCode,
            None,
            "win".to_string(),
            None,
        );
        kimi.kimi_sessions_dir = dir.map(PathBuf::from);
        let state = Arc::new(RwLock::new(kimi));
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            AgentType::KimiCode,
            list(&names),
            None,
            &mut ToolCallOutputCache::default(),
            &mut CodeBuddyLiveState::default(),
        )
        .await;
        let state = state.read().await;
        assert_eq!(state.rewind_supported, rewinds, "{dir:?} {names:?}");
        let events = state.in_process_events_after(0).expect("events recorded");
        let offered: Vec<&str> = events
            .iter()
            .filter_map(|e| match &e.payload {
                AcpEvent::AvailableCommands { commands } => Some(commands),
                _ => None,
            })
            .flatten()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(offered, ["compact"]);
    }
}
