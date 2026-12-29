//! Claude Code tests.

use super::*;

#[test]
fn claude_skill_commands_carry_the_air_skill_mark() {
    let read = available_command_infos(AgentType::ClaudeCode, &claude_0991_commands(false));
    assert_eq!(
        skill_marks(&read),
        vec![
            (
                "user-skill",
                true,
                Some("/home/u/.claude/skills/user-skill/SKILL.md")
            ),
            ("prompt-cmd", false, None),
            (
                "plug:pskill",
                true,
                Some("/home/u/plugins/plug/skills/pskill/SKILL.md")
            ),
            // Bundled with the CLI: a skill without a file.
            ("simplify", true, None),
            ("compact", false, None),
            ("mcp", false, None),
        ]
    );
    // The mark leaves the rest of the command as it was.
    assert_eq!(read[3].description, "Review the changed code");
    assert_eq!(read[3].input_hint.as_deref(), Some("[<target>]"));

    // Before the read only the skill found on disk is marked.
    let first = available_command_infos(AgentType::ClaudeCode, &claude_0991_commands(true));
    assert_eq!(
        skill_marks(&first),
        vec![
            (
                "user-skill",
                true,
                Some("/home/u/.claude/skills/user-skill/SKILL.md")
            ),
            ("prompt-cmd", false, None),
            ("plug:pskill", false, None),
            ("simplify", false, None),
            ("compact", false, None),
            ("mcp", false, None),
        ]
    );
}

/// claude-agent-acp 0.92.0's `initialize` answer, as its own scenario harness
/// records it for codeg's exact `clientCapabilities`: ACP SDK 1.9.0 adds the
/// unstable `sessionCapabilities.systemPrompt`, which this schema crate does
/// not know. The typed response must still parse, with every capability
/// codeg reads beside it intact — a failed parse here would end every
/// Claude connection at its handshake.
#[test]
fn claude_0920_initialize_response_parses_past_its_system_prompt_capability() {
    let wire = serde_json::json!({
        "_meta": {
            "jetbrains": {"air": {
                "capabilities": ["sessionFailure", "agentFileChangeReport", "nativeSubagentSessions",
                    "asyncTasks", "customInstructions", "recommendedValue", "diffPatch", "planFile"],
                "goal": {"actions": ["set", "clear"], "controlMethod": "_session/goal", "version": 1},
                "version": 1
            }},
            "steering": {"supported": true}
        },
        "agentCapabilities": {
            "_meta": {"authStatus": {}, "claudeCode": {"promptQueueing": true}},
            "auth": {"logout": {}},
            "loadSession": true,
            "mcpCapabilities": {"http": true, "sse": true},
            "promptCapabilities": {"embeddedContext": true, "image": true},
            "providers": {},
            "sessionCapabilities": {
                "additionalDirectories": {}, "close": {}, "delete": {}, "fork": {}, "list": {},
                "resume": {}, "subagents": {},
                "systemPrompt": {"mode": {"override": {}}}
            }
        },
        "agentInfo": {"name": "@agentclientprotocol/claude-agent-acp", "title": "Claude Agent", "version": "0.92.0"},
        "authMethods": [],
        "protocolVersion": 1
    });
    let response: agent_client_protocol::schema::v1::InitializeResponse =
        serde_json::from_value(wire).expect("0.92.0 initialize parses");
    let caps = &response.agent_capabilities;
    assert!(caps.load_session);
    assert!(caps.session_capabilities.resume.is_some());
    assert!(caps.session_capabilities.close.is_some());
    assert!(caps.session_capabilities.fork.is_some());
    assert!(caps.prompt_capabilities.image);
    assert!(init_advertises_steering(response.meta.as_ref()));
    assert!(init_advertises_goal(response.meta.as_ref()));
    assert_eq!(
        response.agent_info.as_ref().map(|info| info.name.as_str()),
        Some("@agentclientprotocol/claude-agent-acp")
    );
}

/// claude-agent-acp 0.74.0's mid-session sign-out record, verbatim off the
/// `session_info_update` channel (`sessionFailureMeta`: id, revision,
/// category, severity, title, details, actions — `kind`/`recoveryPolicy`
/// stay agent-internal). Two things in it changed with that release and
/// are worth pinning:
///
/// * the CLI's own "… Please run /login" prose moved OUT of `title` into
///   `details`, leaving the policy's client-neutral fallback as the title —
///   so the strip reads as a heading with the TUI advice behind its
///   expander, not the other way round;
/// * the record may carry a `reason` refinement. codeg never produces one
///   (it is `--hide-claude-auth`-only; see the registry entry), and the
///   parser reads fields individually, so an unknown key must simply ride
///   through instead of failing the record.
#[test]
fn parse_session_failure_record_reads_claude_074_sign_out() {
    let signed_out = serde_json::json!({
        "id": "sess-7:session-error:epoch-1:1",
        "revision": 1,
        "category": "access",
        "severity": "error",
        "title": "Sign in to continue using Claude.",
        "details": "Invalid API key · Please run /login",
        "actions": ["login"],
    });
    let record = parse_session_failure_record(&signed_out).expect("record");
    assert_eq!(record.category, "access");
    assert_eq!(record.severity, "error");
    assert_eq!(record.title, "Sign in to continue using Claude.");
    assert_eq!(
        record.details.as_deref(),
        Some("Invalid API key · Please run /login")
    );
    // The banner renders a Login button off exactly this.
    assert_eq!(record.actions, vec!["login".to_string()]);

    // Same record plus the release's new refinement: parsed identically.
    let mut with_reason = signed_out.clone();
    with_reason["reason"] = serde_json::json!("claude_subscription_not_supported");
    assert_eq!(
        parse_session_failure_record(&with_reason).expect("record"),
        record
    );
}

/// A custom entry running claude-agent-acp gets no Claude Code policy by the
/// name its adapter reports: it steers through the pull channel, as any custom
/// agent does.
#[test]
fn a_custom_agent_running_claude_agent_acp_keeps_the_pull_channel() {
    use agent_client_protocol::schema::v1::Implementation;
    let advertised = meta_map(serde_json::json!({"steering": {"supported": true}}));
    let claude = Implementation::new("@agentclientprotocol/claude-agent-acp", "0.119.2");
    assert!(!synthesize_native_steering(
        AgentType::Custom("claude-code-2"),
        Some(&advertised),
        Some(&claude)
    ));
}

/// claude-agent-acp 0.100.0 (#1508) names why Claude Code refused to start.
/// The bodies are the ones measured on `session/resume` and `session/load`
/// with 0.100.0, and with 0.99.1 for the same refusal.
#[test]
fn classify_load_error_reads_claude_startup_failure_reason() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let refused = |reason: &str, message: &str| {
        error(serde_json::json!({
            "code": -32603,
            "message": message,
            "data": { "startupFailureReason": reason }
        }))
    };

    // A background job holds the session: busy, the history kept.
    let held = refused(
        "session_held_by_background",
        "Internal error: Error: That session is running in the background. Run \
         `claude agents` to find it and open it, or stop it there first to resume it \
         here. Add --fork-session to branch off a copy instead.",
    );
    assert_eq!(classify_session_load_error(&held), Some("session_busy"));
    assert!(!claude_refused_to_start(&held));
    // The worktree the session is bound to: unavailable, never a new session.
    for reason in ["worktree_resume_refused", "worktree_unverified"] {
        let worktree = refused(reason, "Internal error: Error: cannot resume into worktree");
        assert_eq!(
            classify_session_load_error(&worktree),
            Some("session_unavailable"),
            "{reason}"
        );
        assert!(!claude_refused_to_start(&worktree), "{reason}");
    }
    // A reason of the machine is left to the caller, which ends the open.
    let proxy = refused(
        "proxy_invalid",
        "Internal error: Invalid proxy URL in HTTPS_PROXY: \"proxy.local:3128\" cannot \
         be parsed as a URL.",
    );
    assert_eq!(classify_session_load_error(&proxy), None);
    assert!(claude_refused_to_start(&proxy));
    let cwd = error(serde_json::json!({
        "code": -32602,
        "message": "Invalid params: The working directory was deleted.",
        "data": { "startupFailureReason": "cwd_unavailable" }
    }));
    assert!(claude_refused_to_start(&cwd));
    // One a sign-in fixes keeps the ladder's `authRequired` handling.
    let signed_out = error(serde_json::json!({
        "code": -32000,
        "message": "Authentication required: Your Claude apps gateway sign-in ended.",
        "data": { "startupFailureReason": "gateway_signin_required" }
    }));
    assert_eq!(classify_session_load_error(&signed_out), None);
    assert!(!claude_refused_to_start(&signed_out));

    // 0.99.1 carries the same refusal only as the CLI's exit, which still
    // reads as unavailable from its text.
    let held_0_99_1 = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": {
            "details": "Claude Code process exited with code 1. stderr: Error: That \
                session is running in the background. Run `claude agents` to find it \
                and open it, or stop it there first to resume it here."
        }
    }));
    assert_eq!(
        classify_session_load_error(&held_0_99_1),
        Some("session_unavailable")
    );
    assert!(!claude_refused_to_start(&held_0_99_1));
}

/// claude-agent-acp 0.114.0 (#1719) refuses a start whose settings file
/// Claude Code skipped. The body is the one measured on `session/load` (and,
/// identically, `session/resume`) with a cut-off `~/.claude/settings.json`.
#[test]
fn a_skipped_claude_settings_file_ends_the_open_with_the_cli_sentence() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let message = "Internal error: Claude Code skipped the invalid settings file \
        /Users/me/.claude/settings.json (Invalid or malformed JSON), so its permission \
        rules, sandbox settings and hooks would not apply. Fix the file and start the \
        session again.";
    let skipped = error(serde_json::json!({
        "code": -32603,
        "message": message,
        "data": { "settingsErrors": [{
            "file": "/Users/me/.claude/settings.json",
            "path": "",
            "message": "Invalid or malformed JSON"
        }] }
    }));
    assert_eq!(classify_session_load_error(&skipped), None);
    assert!(claude_refused_to_start(&skipped));
    assert_eq!(agent_error_text(&skipped), message);

    // An empty list, a list beside other data, and a list that is no list
    // are not this refusal, and keep their data in the text.
    for body in [
        serde_json::json!({
            "code": -32603,
            "message": "Internal error: refused",
            "data": { "settingsErrors": [] }
        }),
        serde_json::json!({
            "code": -32603,
            "message": "Internal error: refused",
            "data": { "settingsErrors": "x" }
        }),
    ] {
        let e = error(body);
        assert!(!claude_refused_to_start(&e));
        assert_eq!(agent_error_text(&e), e.to_string());
    }
    let beside = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error: refused",
        "data": { "settingsErrors": [{"file": "/x", "path": "", "message": "m"}], "extra": 1 }
    }));
    assert!(claude_refused_to_start(&beside));
    assert_eq!(agent_error_text(&beside), beside.to_string());
}

/// claude-agent-acp 0.114.0 (#1741) refuses a start on a
/// `CLAUDE_CODE_EXECUTABLE` CLI that cannot read settings over stdin. The
/// body is the adapter's, as its own test records it with Claude Code
/// 2.1.323. Its `details` carry a session-gone marker, which must not make
/// it the Reload banner.
#[test]
fn an_outdated_claude_executable_ends_the_open_with_the_advice() {
    let error = |details: &str| -> agent_client_protocol::Error {
        serde_json::from_value(serde_json::json!({
            "code": -32603,
            "message": "Internal error: The Claude Code that CLAUDE_CODE_EXECUTABLE names \
                (/opt/claude) is too old: it cannot take a session's MCP servers and \
                settings over stdin. Update it to 2.1.328 or newer, or unset \
                CLAUDE_CODE_EXECUTABLE to use the Claude Code that comes with the adapter.",
            "data": { "details": details }
        }))
        .expect("an ACP error body")
    };
    let settings = error(
        "Claude Code process exited with code 1. stderr: error: unknown option \
         '--initialize-fields=settings'",
    );
    assert_eq!(
        classify_session_load_error(&settings),
        Some("session_unavailable")
    );
    assert!(claude_refused_to_start(&settings));
    let mcp = error(
        "This Claude Code (version 2.1.323) is too old to read MCP servers over stdin, \
         which is how this SDK sends them by default, so the session was ended and no \
         further prompt was sent.",
    );
    assert!(claude_refused_to_start(&mcp));
    // The CLI's raw exit without the adapter's sentence stays a dead session.
    let raw: agent_client_protocol::Error = serde_json::from_value(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "Claude Code process exited with code 1." }
    }))
    .expect("an ACP error body");
    assert!(!claude_refused_to_start(&raw));
}

/// Issue #1446: `@anthropic-ai/claude-agent-sdk`'s per-platform native
/// binary is an `optionalDependency`, so an npm install can answer 0 and
/// still leave it out. The adapter then refuses every session with one of
/// two sentences, on `session/new`, `session/load` and `session/resume`
/// alike, and codeg must end the open there instead of walking the
/// resume → load → new ladder and reporting the third failure.
#[test]
fn missing_claude_native_binary_refuses_start_without_fallback() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    // The installed-CLI path (`installedClaudeCliPath`).
    let native = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": {
            "details": "Claude native binary not found for win32-x64. Reinstall \
                @anthropic-ai/claude-agent-sdk without --omit=optional, or set \
                CLAUDE_CODE_EXECUTABLE."
        }
    }));
    assert!(claude_native_binary_missing(&native));
    assert!(claude_refused_to_start(&native));
    // The machine, not the session: no banner that offers a new session.
    assert_eq!(classify_session_load_error(&native), None);
    // The same sentence in the message, as the adapter makes the SDK's own
    // error the message of a -32603.
    let in_message = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error: Claude native binary not found for linux-x64.",
    }));
    assert!(claude_native_binary_missing(&in_message));
    assert!(claude_refused_to_start(&in_message));

    // The bundled-CLI path (`bundledClaudeCliPath`), in either slot.
    let bundled = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "The Claude CLI is missing: expected /opt/claude/claude." }
    }));
    assert!(claude_native_binary_missing(&bundled));
    assert!(claude_refused_to_start(&bundled));
    let bundled_message = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error: The Claude CLI is missing: expected \
            /opt/claude/claude.",
    }));
    assert!(claude_native_binary_missing(&bundled_message));
    assert!(claude_refused_to_start(&bundled_message));

    // A sign-in is not the fix, so `authRequired` keeps the ladder's own
    // handling even when it carries the sentence.
    let signed_out = agent_client_protocol::Error::auth_required().data(serde_json::json!({
        "details": "The Claude CLI is missing: expected /opt/claude/claude."
    }));
    assert!(claude_native_binary_missing(&signed_out));
    assert!(!claude_refused_to_start(&signed_out));

    // Any other -32603 is untouched: the CLI's raw exit stays a dead
    // session, and a merely similar sentence is not this refusal.
    let unrelated = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "Claude Code process exited with code 1." }
    }));
    assert!(!claude_native_binary_missing(&unrelated));
    assert!(!claude_refused_to_start(&unrelated));
    for body in [
        serde_json::json!({
            "code": -32603,
            "message": "Internal error: Claude Code process exited with code 1.",
        }),
        serde_json::json!({
            "code": -32603,
            "message": "Internal error",
            "data": { "details": "internal error: Claude Code process exited with code 1." }
        }),
    ] {
        assert!(!claude_native_binary_missing(&error(body)));
    }
}

/// The whole point of the translation: claude's reserved `_meta` block is
/// what the card's full label (counts, duration, trigger) is built from, so
/// it has to arrive on the synthetic call untouched.
#[test]
fn a_claude_compaction_update_keeps_its_reserved_meta() {
    let event = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "cmp_1",
        "status": "completed",
        "_meta": {"contextCompaction": {
            "version": 1, "trigger": "automatic",
            "preTokens": 180000, "postTokens": 42000, "durationMs": 3200,
        }},
    })))
    .expect("compaction event");
    match event {
        AcpEvent::ToolCallUpdate {
            tool_call_id,
            status,
            title,
            meta,
            ..
        } => {
            assert_eq!(tool_call_id, "cmp_1");
            assert_eq!(status.as_deref(), Some("completed"));
            assert_eq!(title.as_deref(), Some(CONTEXT_COMPACTION_TITLE));
            let payload = meta
                .as_ref()
                .and_then(|m| m.get("contextCompaction"))
                .expect("card payload");
            assert_eq!(payload.get("trigger").and_then(|v| v.as_str()), Some("automatic"));
            assert_eq!(payload.get("preTokens").and_then(|v| v.as_u64()), Some(180000));
            assert_eq!(payload.get("postTokens").and_then(|v| v.as_u64()), Some(42000));
            assert_eq!(payload.get("durationMs").and_then(|v| v.as_u64()), Some(3200));
        }
        other => panic!("expected a ToolCallUpdate, got {other:?}"),
    }
}

/// claude-agent-acp 0.82.0 (recorded): the same block, moved under AIR —
/// and on a failure the error stays a sibling of `status`, no longer
/// repeated in the block.
#[test]
fn a_claude_compaction_update_takes_its_meta_from_the_air_namespace() {
    let event = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "cmp_1",
        "status": "completed",
        "_meta": {"jetbrains": {"air": {"version": 1, "contextCompaction": {
            "version": 1, "trigger": "automatic",
            "preTokens": 1000, "postTokens": 100, "durationMs": 7,
        }}}},
    })))
    .expect("compaction event");
    let AcpEvent::ToolCallUpdate { meta, raw_output, .. } = event else {
        panic!("expected a ToolCallUpdate");
    };
    let payload = meta
        .as_ref()
        .and_then(|m| m.get("contextCompaction"))
        .expect("card payload");
    assert_eq!(payload.get("preTokens").and_then(|v| v.as_u64()), Some(1000));
    assert_eq!(payload.get("postTokens").and_then(|v| v.as_u64()), Some(100));
    assert_eq!(payload.get("trigger").and_then(|v| v.as_str()), Some("automatic"));
    // 0.82.0 no longer repeats the streamed summary on the completion, and
    // an absent summary must not blank what the chunks already delivered.
    assert!(raw_output.is_none());

    let failed = session_compaction_event(&async_task_notif(serde_json::json!({
        "sessionUpdate": "compaction_update",
        "compactionId": "cmp_2",
        "status": "failed",
        "error": "Context too small",
        "_meta": {"jetbrains": {"air": {"version": 1, "contextCompaction": {"version": 1}}}},
    })))
    .expect("compaction event");
    let AcpEvent::ToolCallUpdate { meta, .. } = failed else {
        panic!("expected a ToolCallUpdate");
    };
    assert_eq!(
        meta.as_ref()
            .and_then(|m| m.get("contextCompaction"))
            .and_then(|p| p.get("error"))
            .and_then(|v| v.as_str()),
        Some("Context too small")
    );
}

/// claude-agent-acp 0.98.0's frames for a `Monitor` call, verbatim off a
/// live stdio session (a script printing three lines). The task is
/// announced as a monitor that offers no stop (`can_stop`, which the strip
/// reads), and while it runs it counts as background work
/// (`has_active_background_work`, what the idle sweep asks) like any other
/// live task: nothing else would hold the connection, since a Monitor's
/// result names no `backgroundTaskId` for the transcript watcher.
#[test]
fn a_claude_monitor_task_is_read_as_one_that_offers_no_stop() {
    let spawn = air_async_task_delta(&async_task_notif(serde_json::json!({
        "sessionUpdate": "async_task_spawned",
        "asyncTaskId": "bttyx34fg",
        "name": "probe monitor",
        "taskType": "monitor",
        "description": "probe monitor",
        "showInTranscript": false,
        "canStop": false,
        "toolCallId": "toolu_0ee43b74e5ca40629f61",
    })))
    .expect("monitor spawn frame");
    assert!(spawn.spawned);
    assert_eq!(spawn.task_type.as_deref(), Some("monitor"));
    assert_eq!(spawn.can_stop, Some(false));
    assert_eq!(
        spawn.tool_call_id.as_deref(),
        Some("toolu_0ee43b74e5ca40629f61")
    );
    let record = spawn.to_record();
    assert!(!record.can_stop);
    assert_eq!(record.state, "running");

    let mut state = SessionState::new(
        "conn-monitor".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    );
    let now = chrono::Utc::now();
    state.apply_event(&AcpEvent::AsyncTask { delta: spawn });
    assert!(state.has_active_background_work(now));

    // The script exits: `completed`, then the same state again with the
    // output file.
    for update in [
        serde_json::json!({
            "sessionUpdate": "async_task_state_update",
            "asyncTaskId": "bttyx34fg",
            "state": "completed",
        }),
        serde_json::json!({
            "sessionUpdate": "async_task_state_update",
            "asyncTaskId": "bttyx34fg",
            "state": "completed",
            "outputFilePath": "/private/tmp/claude-501/p/s/tasks/bttyx34fg.output",
        }),
    ] {
        let delta = air_async_task_delta(&async_task_notif(update)).expect("state");
        state.apply_event(&AcpEvent::AsyncTask { delta });
    }
    assert!(!state.has_active_background_work(now));
    let row = &state.async_tasks["bttyx34fg"];
    assert_eq!(row.state, "completed");
    assert!(!row.can_stop);
    assert_eq!(
        row.output_file_path.as_deref(),
        Some("/private/tmp/claude-501/p/s/tasks/bttyx34fg.output")
    );
}

/// claude-agent-acp's answers for a session it has no record of, captured
/// live from 0.98.0 and 0.99.0. 0.99.0 (#1458) answers `sessionNotFound`
/// (-32002 with `data.sessionId`) where 0.98.0 threw a plain error that
/// reached the client as -32603 with the text in `data.details`, and its
/// `session/load` miss carries `data.sessionId` instead of `data.uri`. A
/// prompt on such a session still ends the connection, and a load of it
/// still takes the `resource_not_found` banner.
#[test]
fn claude_session_not_found_reads_the_same_before_and_after_0_99_0() {
    let error = |value: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(value).expect("an ACP error")
    };
    let prompt_0_98 = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": {"details": "Session not found"}
    }));
    let prompt_0_99 = error(serde_json::json!({
        "code": -32002,
        "message": "Resource not found",
        "data": {"sessionId": "10d48aa1-0f66-45e1-a91f-46a2f43d418c"}
    }));
    assert!(prompt_rejection_is_terminal(&prompt_0_98), "{prompt_0_98}");
    assert!(prompt_rejection_is_terminal(&prompt_0_99), "{prompt_0_99}");

    let load_0_98 = error(serde_json::json!({
        "code": -32002,
        "message": "Resource not found: 30c4f341-e332-493c-b2b3-b0d41ff2e18f",
        "data": {"uri": "30c4f341-e332-493c-b2b3-b0d41ff2e18f"}
    }));
    let load_0_99 = error(serde_json::json!({
        "code": -32002,
        "message": "Resource not found",
        "data": {"sessionId": "28124b47-919f-4112-b567-0f3c7a87d966"}
    }));
    assert_eq!(
        classify_session_load_error(&load_0_98),
        Some("resource_not_found")
    );
    assert_eq!(
        classify_session_load_error(&load_0_99),
        Some("resource_not_found")
    );
}

/// claude-agent-acp 0.100.0 (#1508) on a Claude Code that refused to start
/// for a reason of the machine: the CLI's own sentence as the message, and
/// the reason in `data` (the body as measured, `HTTPS_PROXY` set to
/// `proxy.local:3128`). A `session/new` would be refused the same way, so
/// the handshake ends with the CLI's words, without the reason's JSON, and
/// asks for no new session. (Any agent can send this body; the harness's
/// is not Claude, which would read the machine's MCP config.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_code_refusing_to_start_ends_the_reopen_with_its_own_words() {
    let message = "Internal error: Invalid proxy URL in HTTPS_PROXY: \"proxy.local:3128\" \
        cannot be parsed as a URL.\nProxy settings must be a complete URL including the \
        scheme, e.g. \"http://proxy.example.com:8080\".\nFix or unset HTTPS_PROXY and \
        restart Claude Code.";
    let (ended, emitted, requests) = reopen_resume_and_load_failing_with(serde_json::json!({
        "code": -32603,
        "message": message,
        "data": { "startupFailureReason": "proxy_invalid" }
    }))
    .await;
    assert_eq!(requests, ["initialize", "session/resume", "session/load"]);
    assert!(
        matches!(&ended, Err(AcpError::Protocol(text)) if text == message),
        "{ended:?}"
    );
    assert!(
        !emitted.iter().any(|e| matches!(
            e,
            AcpEvent::SessionStarted { .. }
                | AcpEvent::SessionLoadFailed { .. }
                | AcpEvent::Error { .. }
        )),
        "no fresh start is announced: {emitted:#?}"
    );
}

/// A session bound to a worktree Claude Code will not enter cannot be
/// opened now, but it is not gone either: the banner, no `session/new`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_claude_code_will_not_reenter_keeps_its_conversation() {
    for reason in ["worktree_resume_refused", "worktree_unverified"] {
        let (ended, emitted, requests) = reopen_failing_with(serde_json::json!({
            "code": -32603,
            "message": "Internal error: Error: cannot resume into worktree /w: unsafe.",
            "data": { "startupFailureReason": reason }
        }))
        .await;
        assert_eq!(requests, ["initialize", "session/load"], "{reason}");
        assert!(ended.is_ok(), "{reason}: {ended:?}");
        assert!(
            emitted.iter().any(|e| matches!(
                e,
                AcpEvent::SessionLoadFailed { session_id, code, .. }
                    if session_id == "s-old" && code == "session_unavailable"
            )),
            "{reason}: {emitted:#?}"
        );
    }
}
