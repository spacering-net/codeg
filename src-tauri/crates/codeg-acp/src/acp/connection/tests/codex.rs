//! Codex tests.

use super::*;

/// codex-acp 2.10 as codeg sees it on the wire when the session's previous
/// codex process still holds it (`threadActiveWriterRequestError`).
fn codex_active_writer_error() -> agent_client_protocol::Error {
    let mut e = agent_client_protocol::Error::invalid_request().data(serde_json::json!({
        "reason": "thread_active_writer",
        "threadId": "01a1d022-bcf4-78f0-ab1e-69397f00ab97",
        "details": "thread 01a1d022-bcf4-78f0-ab1e-69397f00ab97 already has an active writer",
    }));
    e.message = "This Codex session is in use by another Codex client (the Codex app, \
                 the CLI or an IDE extension). Close the session there or quit that \
                 client, then try again."
        .to_string();
    e
}

#[test]
fn recognizes_a_codex_session_still_held_by_another_process() {
    assert!(session_establishment_is_retryable(
        &codex_active_writer_error()
    ));
    // Still held once the budget is spent, it is not an agent still
    // starting (which fails the handshake) but a busy session, whose
    // banner offers Reload.
    assert!(!agent_still_starting(&codex_active_writer_error()));
    assert_eq!(
        classify_session_load_error(&codex_active_writer_error()),
        Some("session_busy")
    );
    // Only the structured reason counts: the sentence alone, or another
    // reason in the same shape, is not a session being let go of.
    let mut sentence_only = agent_client_protocol::Error::invalid_request();
    sentence_only.message = codex_active_writer_error().message;
    assert!(!session_establishment_is_retryable(&sentence_only));
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::Error::invalid_request()
            .data(serde_json::json!({ "reason": "archived" }))
    ));
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::Error::invalid_request()
            .data(serde_json::json!("thread_active_writer"))
    ));
}

/// The work-task case: the run's connection was disconnected at its turn's
/// end and "open the conversation" resumes the same session while the old
/// codex process is still exiting. The resume is retried until the session
/// is free instead of ending the connection.
#[tokio::test(start_paused = true)]
async fn retries_a_codex_resume_until_the_previous_process_lets_go() {
    let handshake = CancellationToken::new();
    let deadline = tokio::time::Instant::now() + AGENT_STARTUP_RETRY_BUDGET;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let result = retry_session_establishment(&handshake, deadline, || {
        let calls = Arc::clone(&calls);
        async move {
            let attempt = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt < 4 {
                Err(codex_active_writer_error())
            } else {
                Ok(attempt)
            }
        }
    })
    .await
    .expect("no cancellation");

    assert_eq!(result.expect("fourth attempt succeeds"), 4);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[test]
fn goal_control_action_roundtrips_codex_wire_values() {
    // codex-acp #293: `_codex/session/goal_control` expects lowercase
    // "pause" / "clear" on the wire, and the same strings arrive from the
    // tauri command / HTTP endpoint — both directions must match exactly.
    assert_eq!(
        serde_json::to_value(GoalControlAction::Pause).unwrap(),
        serde_json::json!("pause")
    );
    assert_eq!(
        serde_json::to_value(GoalControlAction::Clear).unwrap(),
        serde_json::json!("clear")
    );
    assert_eq!(
        serde_json::from_value::<GoalControlAction>(serde_json::json!("pause")).unwrap(),
        GoalControlAction::Pause
    );
    assert_eq!(
        serde_json::from_value::<GoalControlAction>(serde_json::json!("clear")).unwrap(),
        GoalControlAction::Clear
    );
}

/// codex-acp 2.3.0's `initialize` answer to codeg's exact
/// `clientCapabilities`, recorded live: it adds the unstable
/// `sessionCapabilities.systemPrompt` (#653) and `mcpCapabilities.acp`,
/// neither of which this schema crate knows, and still answers a v1
/// request with `protocolVersion: 1` although it speaks ACP v2 to a v2
/// client (#620). A failed parse here would end every Codex connection at
/// its handshake.
#[test]
fn codex_230_initialize_response_parses_past_its_new_capabilities() {
    let wire = serde_json::json!({
        "protocolVersion": 1,
        "agentInfo": {"name": "@agentclientprotocol/codex-acp", "title": "Codex", "version": "2.3.0"},
        "agentCapabilities": {
            "auth": {"logout": {}},
            "providers": {},
            "loadSession": true,
            "promptCapabilities": {"embeddedContext": true, "image": true},
            "sessionCapabilities": {
                "resume": {}, "list": {}, "close": {}, "delete": {}, "fork": {},
                "additionalDirectories": {}, "subagents": {}, "systemPrompt": {}
            },
            "mcpCapabilities": {"acp": false, "http": true, "sse": false},
            "_meta": {"authStatus": {}}
        },
        "authMethods": [
            {"id": "api-key", "name": "API Key", "description": "Use an API key to authenticate",
                "_meta": {"api-key": {"provider": "openai"}}},
            {"id": "chat-gpt", "name": "ChatGPT", "description": "Use ChatGPT to authenticate"}
        ],
        "_meta": {
            "steering": {"supported": true},
            "jetbrains": {"air": {
                "version": 1,
                "goal": {"version": 1, "controlMethod": "_session/goal",
                    "actions": ["set", "pause", "resume", "clear"]},
                "capabilities": ["sessionFailure", "diffPatch", "agentFileChangeReport",
                    "customInstructions", "nativeSubagentSessions", "asyncTasks",
                    "recommendedValue", "rawInputRendering", "planContentDelta", "codexHooks"]
            }}
        }
    });
    let response: agent_client_protocol::schema::v1::InitializeResponse =
        serde_json::from_value(wire).expect("2.3.0 initialize parses");
    assert_eq!(response.protocol_version, ProtocolVersion::V1);
    let caps = &response.agent_capabilities;
    assert!(caps.load_session);
    assert!(caps.session_capabilities.resume.is_some());
    assert!(caps.session_capabilities.close.is_some());
    assert!(caps.session_capabilities.fork.is_some());
    assert!(caps.prompt_capabilities.image);
    assert!(caps.mcp_capabilities.http);
    assert!(init_advertises_steering(response.meta.as_ref()));
    assert!(init_advertises_goal(response.meta.as_ref()));
    assert_eq!(
        response
            .agent_info
            .as_ref()
            .map(|info| info.version.as_str()),
        Some("2.3.0")
    );
}

/// codex-acp 2.12.1's record for a project spend limit (codex 0.172),
/// verbatim off the prompt response: it reads as a limit without Retry, as
/// codex 0.171 reported the same refusal. Anything else stays as sent.
#[test]
fn parse_session_failure_record_files_codex_spend_limits_as_limits() {
    for title in CODEX_SPEND_LIMIT_TITLES {
        let raw = serde_json::json!({
            "id": "019abc:error",
            "revision": 1,
            "category": "service",
            "severity": "error",
            "title": title,
            "actions": ["retry"],
        });
        let record = parse_session_failure_record(&raw).expect("record");
        assert_eq!(record.category, "limit", "{title}");
        assert!(record.actions.is_empty(), "{title}");
        assert_eq!(record.title, title);
    }

    // codex-acp's own quota record, and a service failure with any other
    // title, pass through untouched.
    let quota = serde_json::json!({
        "id": "q:error",
        "revision": 1,
        "category": "limit",
        "severity": "error",
        "title": "Quota exceeded. Check your plan and billing details.",
        "actions": [],
    });
    let record = parse_session_failure_record(&quota).expect("record");
    assert_eq!(record.category, "limit");
    assert!(record.actions.is_empty());
    let other = serde_json::json!({
        "id": "o:error",
        "revision": 1,
        "category": "service",
        "severity": "error",
        "title": "Your API key has reached its spend limit. Contact your admin.",
        "actions": ["retry"],
    });
    let record = parse_session_failure_record(&other).expect("record");
    assert_eq!(record.category, "service");
    assert_eq!(record.actions, vec!["retry".to_string()]);
}

#[test]
fn hoist_request_permission_meta_carries_the_codex_reason_onto_the_card() {
    // codex-acp 1.7.0: the title is a fixed string and the REASON only
    // exists at request level, so the card is built from a tool call that
    // does not explain itself until this hoist runs.
    let mut tool_call = serde_json::json!({
        "toolCallId": "command-7",
        "kind": "execute",
        "status": "pending",
        "title": "Run command",
        "rawInput": { "command": "npm test", "cwd": "/workspace" }
    });
    let request_meta = meta_map(serde_json::json!({
        "permission": {
            "version": 1,
            "title": "Run command?",
            "description": "The test suite needs to run outside the current sandbox."
        }
    }));
    hoist_request_permission_meta(&mut tool_call, Some(&request_meta));
    assert_eq!(
        tool_call["_meta"]["permission"]["description"],
        serde_json::json!("The test suite needs to run outside the current sandbox.")
    );
    // Untouched otherwise — the standard fields stay the authority.
    assert_eq!(tool_call["title"], serde_json::json!("Run command"));
}

#[test]
fn codex_retry_indicator_extracts_message_and_object_http_status() {
    // codex-acp #289: object-variant `codexErrorInfo` carries an inner
    // `httpStatusCode`; the message + status are surfaced.
    let m = meta_map(serde_json::json!({
        "codex": { "error": {
            "message": "Reconnecting after provider returned 401",
            "codexErrorInfo": { "responseStreamDisconnected": { "httpStatusCode": 401 } },
            "additionalDetails": "HTTP status 401",
            "turnId": "turn-id",
            "willRetry": true
        } }
    }));
    assert_eq!(
        codex_retry_indicator(Some(&m)),
        Some((
            "Reconnecting after provider returned 401".to_string(),
            Some(401)
        ))
    );
}

#[test]
fn codex_retry_indicator_string_enum_yields_no_status() {
    // A bare string `codexErrorInfo` yields the message but no http status.
    let m = meta_map(serde_json::json!({
        "codex": { "error": {
            "message": "Server overloaded",
            "codexErrorInfo": "serverOverloaded",
            "willRetry": true
        } }
    }));
    assert_eq!(
        codex_retry_indicator(Some(&m)),
        Some(("Server overloaded".to_string(), None))
    );
}

#[test]
fn codex_retry_indicator_refuses_terminal_empty_and_absent() {
    // `willRetry: false` (e.g. 401 auth) must never render a retry banner.
    let terminal = meta_map(serde_json::json!({
        "codex": { "error": { "message": "unauthorized", "willRetry": false } }
    }));
    assert_eq!(codex_retry_indicator(Some(&terminal)), None);
    // Blank/whitespace message → nothing to show.
    let blank = meta_map(serde_json::json!({
        "codex": { "error": { "message": "   ", "willRetry": true } }
    }));
    assert_eq!(codex_retry_indicator(Some(&blank)), None);
    // No `codex.error` at all (a goal-only or empty session_info_update).
    let goal_only = meta_map(serde_json::json!({ "codex": { "goal": null } }));
    assert_eq!(codex_retry_indicator(Some(&goal_only)), None);
    assert_eq!(codex_retry_indicator(None), None);
}

/// codex-acp 2.16.0 (#890): a thread whose stored permissions no offered
/// mode represents is refused with the SDK's `invalidRequest` body — the
/// sentence from the 2.16.0 bundle, no `data`, and 2.16.1's (#903) without
/// "saved". The thread is intact, so it is a banner of its own and never
/// the `session/new` fallback.
#[test]
fn classify_load_error_reads_codex_restored_permissions_refusal() {
    for sentence in [
        "Invalid request: The saved session permissions do not match an available mode.",
        "Invalid request: The session permissions do not match an available mode.",
    ] {
        let refused: agent_client_protocol::Error =
            serde_json::from_value(serde_json::json!({ "code": -32600, "message": sentence }))
                .expect("an ACP error body");
        assert_eq!(
            classify_session_load_error(&refused),
            Some("permissions_mismatch"),
            "{sentence}"
        );
    }
    assert!(!recovers_load_failure_locally(
        AgentType::Codex,
        Some("permissions_mismatch")
    ));
    let custom = AgentType::custom("glm-acp-agent").expect("valid id");
    assert!(!recovers_load_failure_locally(
        custom,
        Some("permissions_mismatch")
    ));
    // Any other invalid request keeps the old verdict.
    let other: agent_client_protocol::Error = serde_json::from_value(serde_json::json!({
        "code": -32600,
        "message": "Invalid request",
    }))
    .expect("an ACP error body");
    assert_eq!(classify_session_load_error(&other), None);
}

/// The same lock as above, as each codex-acp version reports it. Both bodies
/// were captured live: two adapter processes on one `CODEX_HOME`, the
/// second `session/load`ing (and `session/resume`ing — the identical error)
/// a thread the first still held. 2.1.0 (#564) types it; the verdict must
/// come from that type, because the raw text it still carries in `details`
/// is codex's wording and carries no stability promise.
/// codex 0.166 refuses to resume a thread whose provider is not the
/// configured one, and codex-acp 2.6.0 forwards the refusal as a bare
/// -32603 with codex's sentence in `details` (measured live: a thread made
/// on provider `fake`, reopened after config.toml moved to `fake2`, answers
/// both `session/load` and `session/resume` this way).
#[test]
fn classify_load_error_reads_codex_provider_refusals() {
    let error = |details: &str| -> agent_client_protocol::Error {
        serde_json::from_value(serde_json::json!({
            "code": -32603,
            "message": "Internal error",
            "data": { "details": details }
        }))
        .expect("an ACP error body")
    };
    for details in [
        "This chat uses fake, but your current provider is fake2. Switch to fake to continue.",
        "This chat uses model provider \u{201c}codeg\u{201d}, which is no longer configured. \
         Restore this provider\u{2019}s configuration to continue.",
        "This chat uses model provider \u{201c}openai\u{201d}, but your organization requires \
         \u{201c}azure\u{201d}. Contact your administrator or start a new chat using the \
         required provider.",
        "This chat\u{2019}s model provider settings no longer match your organization\u{2019}s \
         requirements. Contact your administrator or start a new chat using the current \
         provider settings.",
    ] {
        assert_eq!(
            classify_session_load_error(&error(details)),
            Some("provider_mismatch"),
            "{details}"
        );
    }
    // codex 0.170 (codex-acp 2.8.0), measured live the same way: its own
    // refusal, wrapped in the config-load error. The banner keeps only the
    // sentence naming both providers.
    let codex_0_170 = "failed to load configuration: Cannot change this thread's model \
         provider from `fake` to `fake2` on resume.\n\nCheck /h/.codex and project .codex \
         directories, especially their config.toml files, or any CODEX_CONFIG override.";
    assert_eq!(
        classify_session_load_error(&error(codex_0_170)),
        Some("provider_mismatch")
    );
    assert_eq!(
        codex_provider_refusal_text(codex_0_170),
        "Cannot change this thread's model provider from `fake` to `fake2` on resume."
    );
    // Without the closing words, the sentence's own line; the 0.166
    // sentences pass through whole.
    assert_eq!(
        codex_provider_refusal_text(
            "x: Cannot change this thread's model provider from `a` to `b`\nmore"
        ),
        "Cannot change this thread's model provider from `a` to `b`"
    );
    let codex_0_166 =
        "This chat uses a, but your current provider is b. Switch to a to continue.";
    assert_eq!(codex_provider_refusal_text(codex_0_166), codex_0_166);
    // Nothing else reads as one: a chat that merely mentions a provider.
    assert_eq!(
        classify_session_load_error(&error("This chat uses a lot of tokens")),
        None
    );
    // The banner quotes codex's sentence, not the error dump.
    assert_eq!(
        error_details_text(&error(" This chat uses a, but your current provider is b. ")).as_deref(),
        Some("This chat uses a, but your current provider is b.")
    );
    // Kept, never recovered locally, like a busy session.
    let custom = AgentType::custom("glm-acp-agent").expect("valid id");
    assert!(!recovers_load_failure_locally(
        custom,
        Some("provider_mismatch")
    ));
}

/// codex-acp 2.14.0 (#859) types the refusal: -32600 and `data.reason`,
/// whatever the message says. The body is the one measured live; the
/// banner still quotes codex's sentence from `details`.
#[test]
fn classify_load_error_reads_codex_typed_provider_refusals() {
    let error = |reason: &str, details: &str| -> agent_client_protocol::Error {
        serde_json::from_value(serde_json::json!({
            "code": -32600,
            "message": "Invalid request: This chat uses model provider \"fake\" and cannot \
                continue on \"fake2\". Continue it on \"fake\", or start a new session.",
            "data": {
                "reason": reason,
                "sessionId": "01a2749e-0000-7000-8000-000000000000",
                "modelProvider": "fake",
                "currentModelProvider": "fake2",
                "details": details
            }
        }))
        .expect("an ACP error body")
    };
    let mismatch = error(
        "model_provider_mismatch",
        "failed to load configuration: Cannot change this thread's model provider from \
         `fake` to `fake2` on resume.",
    );
    assert_eq!(
        classify_session_load_error(&mismatch),
        Some("provider_mismatch")
    );
    assert_eq!(
        codex_provider_refusal_text(&error_details_text(&mismatch).unwrap()),
        "Cannot change this thread's model provider from `fake` to `fake2` on resume."
    );
    // The reason decides, not the wording.
    for reason in [
        "model_provider_not_configured",
        "model_provider_policy_conflict",
    ] {
        assert_eq!(
            classify_session_load_error(&error(reason, "something else")),
            Some("provider_mismatch"),
            "{reason}"
        );
    }
    assert_eq!(classify_session_load_error(&error("other", "boom")), None);
}

#[test]
fn classify_load_error_reads_codex_thread_active_writer_reason() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };

    let codex_2_1_0 = error(serde_json::json!({
        "code": -32600,
        "message": "Invalid request: This Codex session is in use by another Codex \
            client (the Codex app, the CLI or an IDE extension). Close the session \
            there or quit that client, then try again.",
        "data": {
            "reason": "thread_active_writer",
            "threadId": "01a0f64d-42fe-7242-a005-bddc86d65de5",
            "details": "thread 01a0f64d-42fe-7242-a005-bddc86d65de5 already has an active writer"
        }
    }));
    assert_eq!(
        classify_session_load_error(&codex_2_1_0),
        Some("session_busy")
    );

    // The reason alone decides. Without it this body matches nothing: the
    // code is a plain InvalidRequest and the reworded text names no marker.
    let reworded = error(serde_json::json!({
        "code": -32600,
        "message": "Invalid request: session in use",
        "data": {
            "reason": "thread_active_writer",
            "threadId": "t-1",
            "details": "thread t-1 is locked by another process"
        }
    }));
    assert_eq!(classify_session_load_error(&reworded), Some("session_busy"));

    // ≤2.0.x: no reason, codex's raw text under -32603. The message
    // fallback keeps naming it, so an older adapter resolved off PATH (or
    // a custom pin) still gets the banner.
    let codex_2_0_1 = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": {
            "details": "thread 01a0f64b-57af-7252-9bcd-6dd5b5bb04c0 already has an active writer"
        }
    }));
    assert_eq!(
        classify_session_load_error(&codex_2_0_1),
        Some("session_busy")
    );

    // Any other reason is not this one, and the rest of the ladder is
    // untouched: the code still outranks the message, and an unclassified
    // failure stays a `session/new` fallback.
    let other_reason = error(serde_json::json!({
        "code": -32600,
        "message": "Invalid request",
        "data": { "reason": "something_else" }
    }));
    assert_eq!(classify_session_load_error(&other_reason), None);
    let not_found = error(serde_json::json!({
        "code": -32002,
        "message": "Resource not found",
        "data": { "details": "process exited with code 1" }
    }));
    assert_eq!(
        classify_session_load_error(&not_found),
        Some("resource_not_found")
    );
    let archived = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "session abc is archived. Run `codex unarchive abc` to restore it." }
    }));
    assert_eq!(
        classify_session_load_error(&archived),
        Some("session_archived")
    );
    let unclassified = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "boom" }
    }));
    assert_eq!(classify_session_load_error(&unclassified), None);
}

/// codex-acp 2.2 answers an open the app-server died under with code 1001
/// (bodies captured live off 2.2.1, the app-server SIGKILLed). Neither form
/// may fall through to `session/new`, which 2.2 now lets succeed on the
/// restarted app-server: that would rebind the row to an empty session.
#[test]
fn classify_load_error_keeps_a_codex_app_server_loss_off_session_new() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };

    let restarting = error(serde_json::json!({
        "code": 1001,
        "message": "The Codex app-server was killed by SIGKILL, which usually means it \
            ran out of memory. The agent starts it again on the next request.",
        "data": { "exitCode": null, "signal": "SIGKILL", "restartable": true }
    }));
    assert_eq!(codex_app_server_lost(&restarting), Some(true));
    assert_eq!(
        classify_session_load_error(&restarting),
        Some("session_unavailable")
    );

    let given_up = error(serde_json::json!({
        "code": 1001,
        "message": "The Codex app-server crashed 5 times in the last 5 min (last: it was \
            killed by SIGKILL, which usually means it ran out of memory), so the agent \
            stopped restarting it. Restart the agent, or try again in 5 min.",
        "data": {
            "exitCode": null,
            "signal": "SIGKILL",
            "restartable": false,
            "retryAfterMs": 282346
        }
    }));
    assert_eq!(codex_app_server_lost(&given_up), Some(false));
    assert_eq!(
        classify_session_load_error(&given_up),
        Some("session_unavailable")
    );
    // codex's own history is codex's store, so no local recovery: the
    // banner is the only path that keeps it.
    assert!(!recovers_load_failure_locally(
        AgentType::Codex,
        Some("session_unavailable")
    ));

    // The shape is the code AND a boolean `restartable`; either alone is
    // someone else's error and keeps the old ladder.
    let other_1001 = error(serde_json::json!({
        "code": 1001,
        "message": "something else",
        "data": { "details": "boom" }
    }));
    assert_eq!(codex_app_server_lost(&other_1001), None);
    assert_eq!(classify_session_load_error(&other_1001), None);
    let not_1001 = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "restartable": true }
    }));
    assert_eq!(codex_app_server_lost(&not_1001), None);
    assert_eq!(classify_session_load_error(&not_1001), None);
}

#[test]
fn synthesize_edit_takes_a_codex_git_patch_with_absolute_headers() {
    let content = vec![patch_block(
        "/workspace/src/app.ts",
        serde_json::json!({
            "version": 1,
            "format": "git_patch",
            "text": "diff --git a/workspace/src/app.ts b/workspace/src/app.ts\n--- a/workspace/src/app.ts\n+++ b/workspace/src/app.ts\n@@ -1,2 +1,2 @@\n-const a = 1;\n+const a = 2;\n export {a};\n"
        }),
    )];
    let v: serde_json::Value =
        serde_json::from_str(&synthesize_edit_input_from_diffs(&content).unwrap()).unwrap();
    // The only file: its path titles the card, the patch renders verbatim.
    assert_eq!(v["file_path"], "/workspace/src/app.ts");
    assert_eq!(
        v["changes"]["/workspace/src/app.ts"]["diff"],
        "--- a//workspace/src/app.ts\n+++ b//workspace/src/app.ts\n@@ -1,2 +1,2 @@\n-const a = 1;\n+const a = 2;\n export {a};\n"
    );
    // The placeholders never reach the content text.
    assert!(serialize_tool_call_content(&content, true).is_none());
}

/// codex sends no `_meta` at all (its legacy call carried none either), so
/// the card must still be recognizable — recognition is by the
/// `contextCompaction` key, not by anything inside it.
#[test]
fn a_codex_compaction_update_is_still_recognizable_without_meta() {
    for status in ["in_progress", "completed", "failed", "cancelled"] {
        let event = session_compaction_event(&async_task_notif(serde_json::json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "item_7",
            "status": status,
        })))
        .expect("compaction event");
        match event {
            AcpEvent::ToolCallUpdate { status: got, meta, .. } => {
                assert_eq!(got.as_deref(), Some(status));
                assert!(
                    meta.as_ref()
                        .and_then(|m| m.get("contextCompaction"))
                        .is_some(),
                    "the card keys off this marker"
                );
            }
            other => panic!("expected a ToolCallUpdate, got {other:?}"),
        }
    }
}

/// codex-acp 1.10.0's frames, verbatim off a live stdio session (`sleep 400`
/// left running in a persistent shell, then stopped). codex fills in far
/// less than claude — no `description`, `usage` or `outputFilePath`, and the
/// task id EQUALS the tool call id — so the reader has to survive on the
/// spawn frame's four fields alone, and `to_record`'s defaults must not
/// invent anything the strip would then render.
#[test]
fn async_task_reader_handles_the_codex_spawn_and_stop_frames() {
    let spawn = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_spawned",
        "asyncTaskId": "exec-74096479-1a0d-4c6d-bbfa-ae10fce94da2",
        "name": "sleep 400",
        "taskType": "shell",
        "showInTranscript": false,
        "canStop": true,
        "toolCallId": "exec-74096479-1a0d-4c6d-bbfa-ae10fce94da2",
    })))
    .expect("codex spawn frame");
    assert!(spawn.spawned);
    assert_eq!(spawn.name.as_deref(), Some("sleep 400"));
    assert_eq!(spawn.task_type.as_deref(), Some("shell"));
    assert_eq!(spawn.can_stop, Some(true));
    // Absent upstream, and they must stay absent rather than become empty
    // strings the strip would render as a blank meta line.
    assert!(spawn.description.is_none());
    assert!(spawn.usage.is_none());
    assert!(spawn.output_file_path.is_none());
    assert_eq!(spawn.tool_call_id.as_deref(), Some(spawn.task_id.as_str()));

    let record = spawn.to_record();
    assert_eq!(record.name, "sleep 400");
    assert_eq!(record.task_type, "shell");
    // No `state` on the wire: the row must start LIVE, or the strip would
    // never show a task that codex only ever revises at its terminal edge.
    assert_eq!(record.state, "running");
    assert!(record.can_stop);
    assert!(!crate::acp::types::async_task_state_is_terminal(
        &record.state
    ));

    let stopped = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_state_update",
        "asyncTaskId": "exec-74096479-1a0d-4c6d-bbfa-ae10fce94da2",
        "state": "stopped",
        "toolCallId": "exec-74096479-1a0d-4c6d-bbfa-ae10fce94da2",
    })))
    .expect("codex stop frame");
    assert!(!stopped.spawned);
    assert_eq!(stopped.state.as_deref(), Some("stopped"));
    assert!(crate::acp::types::async_task_state_is_terminal("stopped"));
}

/// codex-acp 2.2 rejects a prompt with 1001 when the app-server died. A
/// restartable loss costs that turn only (the next prompt restarts the
/// app-server and goes through, measured live); an unrestartable one means
/// every later prompt on this connection fails the same way, so it ends the
/// connection, as the adapter's own remedy needs. The #604 body is verbatim
/// off 2.2.1: a session that never reached disk, lost in a restart.
#[test]
fn an_unrestartable_codex_app_server_loss_ends_the_connection() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let lost_empty_session = error(serde_json::json!({
        "code": 1001,
        "message": "Session 01a123c6-aee8-7a81-9007-44230bc64566 had no messages yet and \
            was lost when the Codex app-server restarted. Start a new session.",
        "data": { "exitCode": null, "signal": null, "restartable": false }
    }));
    assert!(prompt_rejection_is_terminal(&lost_empty_session));

    let restarting = error(serde_json::json!({
        "code": 1001,
        "message": "The connection to the Codex app-server was lost. The agent starts \
            it again on the next request.",
        "data": { "exitCode": null, "signal": null, "restartable": true }
    }));
    assert!(!prompt_rejection_is_terminal(&restarting));
}

#[tokio::test]
async fn codex_per_hunk_blocks_and_patches_render_as_one_edit() {
    // codex 2.0.0 without a patch: one block per hunk of ONE file.
    let mut cb = CodeBuddyLiveState::default();
    let (_, events) = drive_tool_frames(
        AgentType::Custom("codex-2"),
        &mut cb,
        vec![serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "fc-1",
            "content": [
                {"type": "diff", "path": "/w/a.ts", "oldText": "a\nb\n", "newText": "a\nB\n", "_meta": {"kind": "update"}},
                {"type": "diff", "path": "/w/a.ts", "oldText": "y\nz\n", "newText": "Y\nz\n", "_meta": {"kind": "update"}}
            ],
            "kind": "edit", "status": "in_progress", "title": "Editing files"})],
    )
    .await;
    let AcpEvent::ToolCall { raw_input, .. } = &events[0] else {
        panic!("expected the opening frame");
    };
    let input: serde_json::Value = serde_json::from_str(raw_input.as_deref().unwrap()).unwrap();
    assert_eq!(input["old_string"], format!("a\nb\n{HUNK_SEPARATOR}\ny\nz\n"));
    assert_eq!(input["new_string"], format!("a\nB\n{HUNK_SEPARATOR}\nY\nz\n"));
}

/// An agent that never streams its ask (a custom agent running codex-acp)
/// gets the answered card.
#[tokio::test]
async fn an_ask_the_agent_does_not_stream_gets_its_answered_card() {
    let (reply, events, state) = answer_form_elicitation(
        AgentType::Custom("codex-2"),
        serde_json::json!({
            "mode": "form",
            "sessionId": "s1",
            "toolCallId": "item-1",
            "message": "Codex needs your input to continue.",
            "requestedSchema": {
                "type": "object",
                "properties": {"q1": {
                    "type": "string",
                    "title": "Which approach?",
                    "description": "Approach",
                    "oneOf": [
                        {"const": "Incremental", "title": "Incremental"},
                        {"const": "Rewrite", "title": "Rewrite"},
                    ],
                }},
                "required": ["q1"],
            },
        }),
    )
    .await;
    assert_eq!(reply["action"], "accept", "{reply}");
    assert!(state.read().await.qoder_ask_replies.is_empty());
    assert!(
        events.iter().any(|e| matches!(
            e,
            AcpEvent::ToolCall { tool_call_id, title, .. }
                if tool_call_id == "item-1" && title == "request_user_input"
        )),
        "{events:?}"
    );
}
