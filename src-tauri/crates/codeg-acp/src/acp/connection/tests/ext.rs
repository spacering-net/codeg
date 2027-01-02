//! Tests of the `ext` area.

use super::*;
use crate::acp::dialect::grok::ext::{map_grok_ext_notification, map_grok_subagent_notification};
use crate::acp::dialect::grok::memory::{track_grok_spawn_call, GrokMemory};
use crate::acp::dialect::{dialect_for, DialectState};

/// An agent request codeg has no handler for still gets an answer. One
/// that names the session is claimed by the session router — ahead of the
/// runtime's own `method_not_found` fallback — so without an explicit reply
/// the agent would block on it forever.
#[tokio::test]
async fn an_unhandled_session_request_is_answered_method_not_found() {
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async |cx: ConnectionTo<Client>| {
            let request =
                UntypedMessage::new("_vendor/ask", serde_json::json!({"sessionId": "s1"}))?;
            Ok(cx.send_request_to(Client, request).block_task().await)
        },
    ));
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    )));
    let client = tokio::spawn(Client.builder().connect_with(
        client_end,
        async move |cx: ConnectionTo<Agent>| {
            let mut session =
                AgentSession::attach(&cx, NewSessionResponse::new(SessionId::new("s1")))?;
            let dispatch = session.read_update().await?;
            maybe_emit_ext_notification(
                &state,
                &EventEmitter::Noop,
                AgentType::ClaudeCode,
                dispatch,
                &mut CodeBuddyLiveState::default(),
            )
            .await;
            std::future::pending::<Result<(), agent_client_protocol::Error>>().await
        },
    ));

    let answer = tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the agent must not be left waiting")
        .expect("agent task")
        .expect("agent connection");
    client.abort();
    let error = answer.expect_err("an error reply");
    assert_eq!(
        error.code,
        agent_client_protocol::schema::v1::ErrorCode::MethodNotFound
    );
}

#[test]
fn init_advertises_goal_requires_integer_version_at_least_1() {
    // The real advertisements: codex-acp 1.2.0+ / claude-agent-acp 0.66.0+.
    let codex = meta_map(serde_json::json!({"goal": {
        "version": 1,
        "controlMethod": "_session/goal",
        "actions": ["set", "pause", "resume", "clear"],
    }}));
    assert!(init_advertises_goal(Some(&codex)));
    // Future versions must keep selecting the neutral channel.
    let v2 = meta_map(serde_json::json!({"goal": {"version": 2}}));
    assert!(init_advertises_goal(Some(&v2)));
    // claude-agent-acp 0.82.0 / codex-acp 2.0.0 advertise it under AIR
    // only (recorded `initialize` responses).
    let air = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1,
        "capabilities": ["sessionFailure"],
        "goal": {"version": 1, "controlMethod": "_session/goal", "actions": ["set", "clear"]},
    }}}));
    assert!(init_advertises_goal(Some(&air)));
    assert_eq!(
        goal_advertised_control(Some(&air)),
        Some(("_session/goal".to_string(), vec!["set".to_string(), "clear".to_string()]))
    );

    // Fail closed onto the legacy channel: sub-1, non-integer, stringly,
    // absent, or wrongly-shaped advertisements.
    for bad in [
        serde_json::json!({"goal": {"version": 0}}),
        serde_json::json!({"goal": {"version": 1.5}}),
        serde_json::json!({"goal": {"version": "1"}}),
        serde_json::json!({"goal": {}}),
        serde_json::json!({"goal": true}),
        serde_json::json!({"steering": {"supported": true}}),
    ] {
        let meta = meta_map(bad);
        assert!(!init_advertises_goal(Some(&meta)));
    }
    assert!(!init_advertises_goal(None));
}

#[test]
fn session_info_goal_value_reads_exactly_one_channel() {
    // A transitional adapter double-publishing the same transition through
    // both namespaces (even across separate updates) must yield the goal
    // from exactly ONE channel — the one pinned at initialize.
    let both = meta_map(serde_json::json!({
        "goal": {"objective": "neutral", "status": "active"},
        "codex": {"goal": {"objective": "legacy", "status": "active"}},
    }));
    let neutral = session_info_goal_value(true, Some(&both)).expect("neutral value");
    assert_eq!(neutral.get("objective").and_then(|v| v.as_str()), Some("neutral"));
    let legacy = session_info_goal_value(false, Some(&both)).expect("legacy value");
    assert_eq!(legacy.get("objective").and_then(|v| v.as_str()), Some("legacy"));

    // Neutral-pinned connections ignore a legacy-only update (and vice
    // versa) — the two updates of a double-publish collapse to one marker.
    let legacy_only = meta_map(
        serde_json::json!({"codex": {"goal": {"objective": "legacy", "status": "active"}}}),
    );
    assert!(session_info_goal_value(true, Some(&legacy_only)).is_none());
    let neutral_only = meta_map(
        serde_json::json!({"goal": {"objective": "neutral", "status": "active"}}),
    );
    assert!(session_info_goal_value(false, Some(&neutral_only)).is_none());

    // `goal: null` IS a value (the clear signal), not an absent key.
    let cleared = meta_map(serde_json::json!({"goal": null}));
    assert!(matches!(
        session_info_goal_value(true, Some(&cleared)),
        Some(v) if v.is_null()
    ));
    assert!(session_info_goal_value(false, Some(&cleared)).is_none());
    assert!(session_info_goal_value(true, None).is_none());

    // claude-agent-acp 0.82.0 / codex-acp 2.0.0 publish the snapshot —
    // and its clear — under `_meta.jetbrains.air.goal` (recorded).
    let air = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1,
        "goal": {"objective": "Ship it", "status": "active"},
    }}}));
    assert_eq!(
        session_info_goal_value(true, Some(&air))
            .and_then(|g| g.get("objective"))
            .and_then(|v| v.as_str()),
        Some("Ship it")
    );
    assert!(session_info_goal_value(false, Some(&air)).is_none());
    let air_cleared = meta_map(serde_json::json!({"jetbrains": {"air": {"version": 1, "goal": null}}}));
    assert!(matches!(
        session_info_goal_value(true, Some(&air_cleared)),
        Some(v) if v.is_null()
    ));
    // An AIR envelope that carries something else is no goal update.
    let failure = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1, "sessionFailure": {"id": "x", "revision": 1}
    }}}));
    assert!(session_info_goal_value(true, Some(&failure)).is_none());
}

#[test]
fn goal_advertised_control_reads_method_and_actions_or_falls_back() {
    // claude 0.66+ / codex 1.2+ advertisements.
    let claude = meta_map(serde_json::json!({"goal": {
        "version": 1,
        "controlMethod": "_session/goal",
        "actions": ["set", "clear"],
    }}));
    assert_eq!(
        goal_advertised_control(Some(&claude)),
        Some(("_session/goal".to_string(), vec!["set".to_string(), "clear".to_string()]))
    );
    // Advertised-but-empty actions are honored as "no controls" — the
    // card must not offer affordances the adapter never implemented.
    let none_offered = meta_map(serde_json::json!({"goal": {
        "version": 1,
        "controlMethod": "_session/goal",
        "actions": [],
    }}));
    assert_eq!(
        goal_advertised_control(Some(&none_offered)),
        Some(("_session/goal".to_string(), Vec::new()))
    );
    // No neutral advertisement / no usable method ⇒ None (legacy
    // defaults stay in force).
    let no_goal = meta_map(serde_json::json!({"steering": {"supported": true}}));
    assert_eq!(goal_advertised_control(Some(&no_goal)), None);
    let blank_method = meta_map(serde_json::json!({"goal": {
        "version": 1,
        "controlMethod": "   ",
        "actions": ["clear"],
    }}));
    assert_eq!(goal_advertised_control(Some(&blank_method)), None);
    assert_eq!(goal_advertised_control(None), None);
}

#[test]
fn the_legacy_vocabulary_is_resolved_at_initialize_not_at_construction() {
    // A fresh session knows NOTHING: a snapshot read during the handshake
    // (which happens — `spawn_agent` returns before `initialize` lands)
    // must not hand the card a legacy pair it latches forever.
    let fresh = SessionState::new(
        "c-goal".to_string(),
        AgentType::ClaudeCode,
        None,
        "w".to_string(),
        None,
    );
    assert_eq!(fresh.goal_actions, None);
    assert_eq!(fresh.to_snapshot().goal_actions, None);
    // ... and `None` reaches the client as an explicit null, not as an
    // absent field — absent is reserved for a server too old to have it,
    // which the client still maps to the legacy pair.
    let wire = serde_json::to_value(fresh.to_snapshot()).unwrap();
    assert_eq!(wire.get("goal_actions"), Some(&serde_json::Value::Null));

    // Initialize is where both cases are decided. Advertised wins…
    assert_eq!(
        resolve_goal_control(Some((
            "_session/goal".to_string(),
            vec!["set".to_string(), "clear".to_string()],
        ))),
        (
            Some("_session/goal".to_string()),
            vec!["set".to_string(), "clear".to_string()]
        )
    );
    // …and a non-advertising adapter resolves to the legacy pair, keeping
    // the method the state was built with.
    assert_eq!(
        resolve_goal_control(None),
        (None, vec!["pause".to_string(), "clear".to_string()])
    );
}

/// Grok's own methods never reach the log of unhandled frames: its dialect
/// takes every frame on them, even one it maps to nothing.
#[test]
fn groks_dialect_takes_every_frame_on_its_methods() {
    for method in crate::acp::dialect::grok::GROK_EXT_UPDATE_METHODS {
        let unmapped = UntypedMessage::new(
            method,
            serde_json::json!({ "sessionId": "s", "update": { "sessionUpdate": "brand_new" } }),
        )
        .unwrap();
        let taken = dialect_for(AgentType::Grok).ext_notification(
            &raw_of(&unmapped),
            false,
            &mut DialectState::default(),
        );
        assert!(
            taken.is_some_and(|events| events.is_empty()),
            "{method} is taken by grok's dialect"
        );
    }
}

/// The two shapes that must keep flowing: the LATER `_x.ai/session/setup`
/// phases, which carry a real session id and belong to the session channel,
/// and connection-level pushes that have no `sessionId` field at all
/// (`_auth/status_update`, grok's `_x.ai/settings/update`).
#[test]
fn null_session_id_leaves_real_and_absent_session_ids_alone() {
    let with_id = UntypedMessage::new(
        "_x.ai/session/setup",
        serde_json::json!({
            "method": "session/new",
            "phase": "persistence_init",
            "sessionId": "01a0c4fa-c78f-7bf1-9cc3-5c9f4e3e919a"
        }),
    )
    .unwrap();
    assert!(!has_null_session_id(&with_id));

    let no_id = UntypedMessage::new(
        "_auth/status_update",
        serde_json::json!({"authStatus": {"kind": "authenticated"}}),
    )
    .unwrap();
    assert!(!has_null_session_id(&no_id));

    let settings = UntypedMessage::new(
        "_x.ai/settings/update",
        serde_json::json!({"sharing_enabled": false, "session_picker_grouped": null}),
    )
    .unwrap();
    assert!(!has_null_session_id(&settings));
}

/// A REQUEST with a null `sessionId` is parked by the runtime like any
/// session-bound message, and nothing would ever answer it: the agent would
/// block for the life of the connection. Over the real runtime, the guard
/// answers it `invalid_params` instead.
#[tokio::test]
async fn a_request_with_a_null_session_id_is_answered_not_parked() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let client = tokio::spawn(
        Client
            .builder()
            .with_handler(ClaimNullSessionIds)
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            }),
    );

    let answer = Agent
        .builder()
        .connect_with(agent_end, async |cx: ConnectionTo<Client>| {
            let request = UntypedMessage::new(
                "_test/before_the_session",
                serde_json::json!({"sessionId": null}),
            )?;
            Ok(tokio::time::timeout(
                std::time::Duration::from_secs(5),
                cx.send_request_to(Client, request).block_task(),
            )
            .await)
        })
        .await
        .expect("agent connection");

    let error = answer
        .expect("the request is answered, not parked")
        .expect_err("a null sessionId is rejected");
    assert!(
        matches!(
            error.code,
            agent_client_protocol::schema::v1::ErrorCode::InvalidParams
        ),
        "{error}"
    );
    client.abort();
}

/// A DELAYED prior-turn `subagent_spawned` (its launch turn ended, its
/// pending entry was cleared) must NOT steal the pairing slot a NEW turn's
/// spawn queued: the `(description, subagent_type)` captured from the
/// launch input has to match the notification's own fields.
#[test]
fn delayed_subagent_spawned_does_not_steal_a_new_turns_slot() {
    let mut cb = GrokMemory::default();
    let input_b = Some(
        serde_json::json!({
            "description": "B task", "prompt": "PB", "subagent_type": "plan"
        })
        .to_string(),
    );
    track_grok_spawn_call(&mut cb, true, Some("pending"), "call-b", &input_b);

    // The prior turn's child announces late, with ITS OWN description.
    let stale = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-a",
        "description": "A task",
        "subagent_type": "explore"
    }));
    assert!(
        map_grok_subagent_notification(&raw_of(&stale), true, &mut cb).is_empty(),
        "a mismatched spawned must pair nothing"
    );
    assert_eq!(cb.pending_spawn_ids.len(), 1, "B keeps its slot");

    // A delayed notification that OMITS the description (same type or
    // none at all) must not wildcard past B's captured description either.
    let stale_bare = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-a2",
        "subagent_type": "plan"
    }));
    assert!(
        map_grok_subagent_notification(&raw_of(&stale_bare), true, &mut cb)
            .is_empty(),
        "an event missing a captured field must not match"
    );
    assert_eq!(cb.pending_spawn_ids.len(), 1, "B still keeps its slot");

    // B's own notification pairs it.
    let real = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-b",
        "description": "B task",
        "subagent_type": "plan"
    }));
    map_grok_subagent_notification(&raw_of(&real), true, &mut cb);
    assert_eq!(
        cb.subagent_to_call.get("sub-b").map(String::as_str),
        Some("call-b")
    );
    assert!(cb.pending_spawn_ids.is_empty());
}

/// Every severity the RFD defines has to survive the raw read, and an
/// unknown one has to survive it TOO — grading happens in the consumer,
/// which degrades an unrecognized level to `info` rather than dropping it.
#[test]
fn a_notice_is_read_at_every_severity() {
    for severity in ["info", "warning", "error", "_vendor_specific"] {
        let notice = session_notice(&async_task_notif(serde_json::json!({
            "sessionUpdate": "notice",
            "severity": severity,
            "title": "Model fallback",
            "description": "Switched to Sonnet.",
        })))
        .expect("notice");
        assert_eq!(notice.severity, severity);
        assert_eq!(notice.title, "Model fallback");
        assert_eq!(notice.description.as_deref(), Some("Switched to Sonnet."));
    }
}

/// Frames captured byte-for-byte off the live adapters over stdio, with the
/// same `clientCapabilities.session` block `build_client_capabilities` sends.
///
/// * claude-agent-acp 0.81.0: a project `UserPromptSubmit` hook exiting 2
///   blocks the prompt before any model call (the turn reported 0 tokens),
///   and the SDK's `informational` frame arrives as this notice.
/// * codex-acp 1.13.0 (codex 0.155.1): a throwaway `CODEX_HOME` whose
///   `model` is not in the catalog, logged in with a dummy API key — the
///   fallback-metadata warning fires at turn start, then the 401 produces
///   the transport-fallback warning (a multi-line title, kept verbatim).
#[test]
fn notices_captured_live_from_both_adapters_are_read_verbatim() {
    let from_wire = |line: &str| {
        let frame: serde_json::Value = serde_json::from_str(line).expect("captured frame");
        Dispatch::Notification(
            UntypedMessage::new(
                frame["method"].as_str().expect("method"),
                frame["params"].clone(),
            )
            .unwrap(),
        )
    };

    let claude = session_notice(&from_wire(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"f11ac967-067f-480a-8acc-a3c689b40bb3","update":{"sessionUpdate":"notice","severity":"warning","title":"UserPromptSubmit operation blocked by hook:","description":"[echo 'Blocked by the codeg probe hook: prompts are not allowed in this folder.' >&2; exit 2]: Blocked by the codeg probe hook: prompts are not allowed in this folder.\n\n\nOriginal prompt: say hi"}}}"#,
    ))
    .expect("claude notice");
    assert_eq!(claude.severity, "warning");
    assert_eq!(claude.title, "UserPromptSubmit operation blocked by hook:");
    assert!(claude
        .description
        .as_deref()
        .is_some_and(|d| d.ends_with("\n\n\nOriginal prompt: say hi")));

    let codex = session_notice(&from_wire(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"01a0cc1b-7aa2-78e3-8e55-c9ab3b7f506e","update":{"sessionUpdate":"notice","severity":"warning","title":"Model metadata for `codeg-probe-unknown-model` not found. Defaulting to fallback metadata; this can degrade performance and cause issues."}}}"#,
    ))
    .expect("codex notice");
    assert_eq!(codex.severity, "warning");
    assert!(codex.title.starts_with("Model metadata for `codeg-probe-unknown-model`"));
    assert_eq!(codex.description, None);

    let codex_multiline = session_notice(&from_wire(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"01a0cc1b-7aa2-78e3-8e55-c9ab3b7f506e","update":{"sessionUpdate":"notice","severity":"warning","title":"Falling back from WebSockets to HTTPS transport. unexpected status 401 Unauthorized: {\n  \"error\": {\n    \"me, url: wss://api.openai.com/v1/responses, cf-ray: a3f623f1398b2eaf-LAX, request id: req_350561679b9e4cf6895346dd25919bd9, auth error: 401, auth error code: invalid_api_key"}}}"#,
    ))
    .expect("codex transport notice");
    assert!(codex_multiline.title.starts_with("Falling back from WebSockets"));
    assert!(codex_multiline.title.contains('\n'));

    // claude-agent-acp 0.99.0 (#1464): an MCP server from `session/new`
    // that failed to start, reported during the first prompt's turn.
    let mcp = session_notice(&from_wire(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"d04fcebb-9f01-43b2-9b01-28b4a59d756b","update":{"sessionUpdate":"notice","severity":"warning","title":"MCP server \"broken-probe\" failed to start","description":"Its tools are unavailable in this session. Run /mcp for the error."}}}"#,
    ))
    .expect("claude MCP start-up notice");
    assert_eq!(mcp.severity, "warning");
    assert_eq!(mcp.title, "MCP server \"broken-probe\" failed to start");
    assert_eq!(
        mcp.description.as_deref(),
        Some("Its tools are unavailable in this session. Run /mcp for the error.")
    );
}

/// `title` is required and non-empty per the RFD. Without it there is
/// nothing to show, and a toast with an empty body is worse than silence.
#[test]
fn a_notice_without_a_usable_title_is_dropped() {
    for title in [serde_json::json!(""), serde_json::json!("   "), serde_json::Value::Null] {
        assert!(
            session_notice(&async_task_notif(serde_json::json!({
                "sessionUpdate": "notice",
                "severity": "warning",
                "title": title,
            })))
            .is_none(),
            "blank title must not produce a notice"
        );
    }
    // A blank description is absence, not an empty second line.
    let notice = session_notice(&async_task_notif(serde_json::json!({
        "sessionUpdate": "notice",
        "severity": "warning",
        "title": "Fast mode turned off",
        "description": "  ",
    })))
    .expect("notice");
    assert_eq!(notice.description, None);
    // Severity is the one field with a sane default: a notice that reached
    // us without one is still worth showing.
    let notice = session_notice(&async_task_notif(serde_json::json!({
        "sessionUpdate": "notice",
        "title": "Context compacted",
    })))
    .expect("notice");
    assert_eq!(notice.severity, "info");
}

/// Claiming a dispatch before the typed pipeline is destructive, so both
/// readers have to be exact about what they claim.
#[test]
fn the_session_readers_claim_only_their_own_frames() {
    assert!(session_notice(&async_task_notif(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "title": "not a notice",
    })))
    .is_none());
    assert!(session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "compactionId": "cmp_1",
    })))
    .is_none());
    // Neither rides anything but `session/update` — an extension method
    // that happens to nest the same shape must not be swallowed.
    let other_method = Dispatch::Notification(
        UntypedMessage::new(
            "_x.ai/session/update",
            serde_json::json!({
                "sessionId": "s",
                "update": {"sessionUpdate": "notice", "severity": "error", "title": "nope"},
            }),
        )
        .unwrap(),
    );
    assert!(session_notice(&other_method).is_none());
    assert!(session_compaction_event(&other_method).is_none());
}

/// The spawn frame is the only one carrying the task's identity, so every
/// field of it has to survive the raw read — the merge downstream can only
/// revise what this captured.
#[test]
fn async_task_spawn_frame_is_read_whole() {
    let delta = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_spawned",
        "asyncTaskId": "t1",
        "name": "pnpm test",
        "taskType": "shell",
        "description": "pnpm test --watch",
        "showInTranscript": false,
        "canStop": true,
        "outputFilePath": "/tmp/tasks/t1.output",
        "toolCallId": "tool-9",
    })))
    .expect("spawn frame");
    assert!(delta.spawned);
    assert_eq!(delta.task_id, "t1");
    assert_eq!(delta.name.as_deref(), Some("pnpm test"));
    assert_eq!(delta.task_type.as_deref(), Some("shell"));
    assert_eq!(delta.description.as_deref(), Some("pnpm test --watch"));
    assert_eq!(delta.show_in_transcript, Some(false));
    assert_eq!(delta.can_stop, Some(true));
    assert_eq!(
        delta.output_file_path.as_deref(),
        Some("/tmp/tasks/t1.output")
    );
    assert_eq!(delta.tool_call_id.as_deref(), Some("tool-9"));
}

/// Progress and state frames revise an announced task. They must NOT read as
/// creates — `spawned` is what lets `apply_event` refuse to invent a row for
/// an announcement codeg failed to read.
#[test]
fn async_task_progress_and_state_frames_are_not_creates() {
    let progress = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_progress",
        "asyncTaskId": "t1",
        "lastToolName": "Bash",
        "usage": { "totalTokens": 1200, "toolUses": 3, "durationMs": 4500 },
    })))
    .expect("progress frame");
    assert!(!progress.spawned);
    assert_eq!(progress.last_tool_name.as_deref(), Some("Bash"));
    assert_eq!(
        progress.usage,
        Some(AsyncTaskUsage {
            total_tokens: 1200,
            tool_uses: 3,
            duration_ms: 4500,
        })
    );
    // Absent fields stay absent — the merge must not blank a stored value.
    assert!(progress.name.is_none());
    assert!(progress.state.is_none());

    let state = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_state_update",
        "asyncTaskId": "t1",
        "state": "completed",
        "summary": "3 files changed",
    })))
    .expect("state frame");
    assert!(!state.spawned);
    assert_eq!(state.state.as_deref(), Some("completed"));
    assert_eq!(state.summary.as_deref(), Some("3 files changed"));
}

/// The `_auth/status_update` payload codex-acp 1.9+ pushes, unchanged. The
/// only contract that matters is that it DESERIALIZES — a strict struct here
/// would make the typed handler fail on the first field OpenAI adds, and the
/// runtime answers a failing handler by logging `Handler errored` and dropping
/// the frame.
#[test]
fn auth_status_update_deserializes_every_observed_kind() {
    for payload in [
        // Observed live: a `~/.codex/config.toml` selecting a custom provider.
        serde_json::json!({"authStatus": {
            "kind": "gateway", "label": "Custom model gateway", "detail": "codeg"
        }}),
        serde_json::json!({"authStatus": {
            "kind": "account", "label": "ChatGPT Pro",
            "account": {"email": "a@b.c", "plan": "pro"}
        }}),
        serde_json::json!({"authStatus": {"kind": "none", "label": "Not logged in"}}),
        // A future kind, and a future sibling field, must both still parse.
        serde_json::json!({"authStatus": {"kind": "something_new"}, "extra": 1}),
    ] {
        let notif: AuthStatusUpdateNotification =
            serde_json::from_value(payload.clone()).unwrap_or_else(|e| {
                panic!("must not reject {payload}: {e}");
            });
        assert!(notif.auth_status.is_object());
    }
}

/// The interceptor sits in front of EVERY dispatch, so a false positive
/// would silently swallow ordinary session updates.
#[test]
fn async_task_reader_claims_only_its_own_three_variants() {
    for other in ["agent_message_chunk", "tool_call", "usage_update", "plan"] {
        assert!(
            air_async_task_delta(&async_task_notif(serde_json::json!({
                "sessionUpdate": other,
                "asyncTaskId": "t1",
            })))
            .is_none(),
            "{other} must reach the typed pipeline"
        );
    }
    // A frame with no usable id identifies no row, so there is nothing to
    // merge it into — leave it to the normal drop accounting.
    assert!(air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_spawned",
        "asyncTaskId": "   ",
        "name": "orphan",
    })))
    .is_none());
}

/// The adapter drops a `usage` object missing any of its three counters
/// rather than publishing a partial one; a half-read usage would render as
/// a task that used 0 tokens.
#[test]
fn async_task_usage_is_all_or_nothing() {
    let delta = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_progress",
        "asyncTaskId": "t1",
        "usage": { "totalTokens": 10, "toolUses": 1 },
    })))
    .expect("progress frame");
    assert!(delta.usage.is_none());
}

/// A failed compaction card travels with a coded `Error`, so the readers of
/// the error stream (chat-channel bridges, `last_error`, the pet) still hear
/// about it; a completed card, or any other event, gets none.
#[test]
fn compaction_failure_error_accompanies_only_a_failed_compaction_card() {
    let raw = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "auto_compact_failed", "reason": "API error (status 503)" }
        }),
    )
    .unwrap();
    let card = map_grok_ext_notification(&raw_of(&raw)).expect("failed card");
    match compaction_failure_error(&card, AgentType::Grok) {
        Some(AcpEvent::Error {
            message,
            code,
            terminal,
            ..
        }) => {
            assert_eq!(message, "Context compaction failed: API error (status 503)");
            assert_eq!(code.as_deref(), Some(COMPACTION_FAILED_ERROR_CODE));
            assert!(!terminal, "a failed compaction must not kill the connection");
        }
        other => panic!("expected the companion Error, got {other:?}"),
    }

    let bare = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "auto_compact_failed" }
        }),
    )
    .unwrap();
    let bare_card = map_grok_ext_notification(&raw_of(&bare)).expect("failed card");
    assert!(matches!(
        compaction_failure_error(&bare_card, AgentType::Grok),
        Some(AcpEvent::Error { message, .. }) if message == "Context compaction failed"
    ));

    let completed = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "auto_compact_completed", "tokens_before": 9, "tokens_after": 8 }
        }),
    )
    .unwrap();
    let completed_card =
        map_grok_ext_notification(&raw_of(&completed)).expect("completed card");
    assert!(compaction_failure_error(&completed_card, AgentType::Grok).is_none());
}

/// deepseek-acp 0.15.0's live retry hint once `session.notices` is advertised
/// (`mapping/updates.ts` `llm/retry`): the `notice` session update is read as
/// a notice and shown as one, and none of its text reaches the reply.
#[tokio::test]
async fn a_deepseek_retry_notice_is_a_notice_not_reply_text() {
    let notice = session_notice(&async_task_notif(serde_json::json!({
        "sessionUpdate": "notice",
        "severity": "warning",
        "title": "模型请求失败：429",
        "description": "3 秒后第 1 次重试",
    })))
    .expect("a deepseek retry hint is a notice");
    assert_eq!(notice.severity, "warning");
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-deepseek-retry".to_string(),
        AgentType::DeepSeek,
        None,
        "main".to_string(),
        None,
    )));
    emit_session_notice(&state, &EventEmitter::Noop, AgentType::DeepSeek, notice).await;
    let events = state.read().await.in_process_events_after(0).unwrap_or_default();
    let notices: Vec<&SessionNotice> = events
        .iter()
        .filter_map(|e| match &e.payload {
            AcpEvent::SessionNotice { notice } => Some(notice),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1, "{events:?}");
    assert_eq!(notices[0].title, "模型请求失败：429");
    assert_eq!(notices[0].description.as_deref(), Some("3 秒后第 1 次重试"));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.payload, AcpEvent::ContentDelta { .. })),
        "{events:?}"
    );
}
