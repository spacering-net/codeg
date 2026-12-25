//! ZCode tests.

use super::*;

/// zcode-acp-server 0.82.0's `initialize` answer to codeg's exact
/// `clientCapabilities`, recorded against a stand-in backend: from 0.81.0
/// the bridge advertises the steering extension, with a `timings` list of
/// its own. The answer must still parse, and the advertisement alone must
/// not move ZCode off the pull channel: codeg has no steering floor for
/// it, and the bridge's `_session/steering` still starts a turn of its own
/// when the running one ends just before the backend takes the text.
#[test]
fn zcode_0820_initialize_advertises_steering_but_keeps_the_pull_channel() {
    let wire = serde_json::json!({
        "_meta": {"steering": {"supported": true, "timings": ["now", "next"]}},
        "agentCapabilities": {
            "_meta": {"zcode": {"fs": true, "turnState": ["$/zcode/turnState", "_zcode/turnState"]}},
            "loadSession": true,
            "mcpCapabilities": {"http": true, "sse": false},
            "promptCapabilities": {"audio": false, "embeddedContext": true, "image": true},
            "sessionCapabilities": {"fork": {}, "list": {}, "resume": {}}
        },
        "agentInfo": {"name": "zcode-acp-server", "title": "ZCode", "version": "0.82.0"},
        "authMethods": [{
            "description": "Reads the GLM API key from the ZCode desktop app's credential files (~/.zcode/v2) or a saved zcode-acp account. No editor-side credentials required.",
            "id": "zcode-credentials",
            "name": "ZCode built-in credentials"
        }],
        "protocolVersion": 1
    });
    let response: agent_client_protocol::schema::v1::InitializeResponse =
        serde_json::from_value(wire).expect("0.82.0 initialize parses");
    assert_eq!(response.protocol_version, ProtocolVersion::V1);
    assert!(response.agent_capabilities.load_session);
    assert!(init_advertises_steering(response.meta.as_ref()));
    assert!(!synthesize_native_steering(
        AgentType::ZCode,
        response.meta.as_ref(),
        response.agent_info.as_ref(),
    ));
}

#[test]
fn zcode_compaction_is_advertised_without_notices() {
    let capabilities = build_client_capabilities(AgentType::ZCode, HostToolsPolicy::Default);
    let wire = serde_json::to_value(capabilities).unwrap();
    assert!(wire["session"]["compaction"].is_object());
    assert!(wire["session"].get("notices").is_none());
}

#[tokio::test]
async fn zcode_compaction_outcomes_are_delivered_and_survive_reopen() {
    use crate::models::message::ContentBlock as Block;
    use crate::parsers::AgentParser as _;

    for terminal in ["completed", "failed", "cancelled"] {
        let home = tempfile::tempdir().unwrap();
        let home_str = home.path().to_string_lossy();
        temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_ref()))], async {
            let update = |status: &str| {
                let mut update = serde_json::json!({
                    "sessionUpdate": "compaction_update",
                    "compactionId": "compact-1",
                    "status": status,
                });
                if status == "failed" {
                    update["error"] = serde_json::json!("context was not compressed");
                }
                custom_update(update)
            };
            let mut session = CustomLoop::start_for(
                AgentType::ZCode,
                vec![vec![update("in_progress"), custom_text("Compacting context…")]],
            )
            .await;
            session.open_turn("/compact", "Compacting context…").await;
            assert!(session.seen.iter().any(|event| matches!(
                event,
                AcpEvent::ToolCallUpdate { tool_call_id, status: Some(status), .. }
                    if tool_call_id == "compact-1" && status == "in_progress"
            )));

            if terminal == "cancelled" {
                session.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
                session.until("cancelled turn", |event| matches!(
                    event, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled"
                )).await;
            }
            // The bridge can report the terminal card after Codeg's Stop
            // has already ended the visible turn.
            session.agent_sends(vec![update(terminal)]);
            let index = session.until("terminal compaction card", |event| matches!(
                event,
                AcpEvent::ToolCallUpdate { tool_call_id, status: Some(status), .. }
                    if tool_call_id == "compact-1" && status == terminal
            )).await;
            let AcpEvent::ToolCallUpdate { meta: Some(live_meta), .. } = &session.seen[index] else {
                panic!("expected compaction metadata");
            };
            let live_meta = live_meta.clone();
            if terminal != "cancelled" {
                session.close_turn().await;
            }
            session.shutdown().await;

            let parser = crate::parsers::acp_native::AcpNativeParser::new_in(
                AgentType::ZCode,
                crate::paths::codeg_acp_transcripts_root(),
            );
            let history = parser.get_conversation("s1").unwrap();
            let cards: Vec<_> = history.turns.iter().flat_map(|turn| &turn.blocks).filter_map(
                |block| match block {
                    Block::ToolUse { tool_use_id: Some(id), tool_name, meta, .. }
                        if id == "compact-1" => Some((tool_name.as_str(), meta.as_ref())),
                    _ => None,
                },
            ).collect();
            assert_eq!(cards, vec![(CONTEXT_COMPACTION_TITLE, Some(&live_meta))]);
            // The stored card answers the `/compact` prompt — also when it
            // lands after Stop — and adds no turn of its own.
            let roles: Vec<_> = history.turns.iter().map(|turn| turn.role.clone()).collect();
            assert!(
                matches!(
                    roles.as_slice(),
                    [crate::models::message::TurnRole::User, crate::models::message::TurnRole::Assistant]
                ),
                "{terminal}: {roles:?}"
            );
            assert!(history.turns[1].blocks.iter().any(|block| matches!(
                block,
                Block::ToolUse { tool_use_id: Some(id), .. } if id == "compact-1"
            )));
            assert_eq!(
                live_meta["contextCompaction"]["cancelled"].as_bool(),
                (terminal == "cancelled").then_some(true),
            );
            assert_eq!(
                live_meta["contextCompaction"]["error"].as_str(),
                (terminal == "failed").then_some("context was not compressed"),
            );
            assert_eq!(
                history.turns.iter().flat_map(|turn| &turn.blocks).any(|block| matches!(
                    block,
                    Block::ToolResult { tool_use_id: Some(id), is_error: true, .. }
                        if id == "compact-1"
                )),
                terminal == "failed",
            );
        }).await;
    }
}

#[tokio::test]
async fn zcode_terminal_metrics_reach_history_once_before_turn_complete() {
    use crate::parsers::AgentParser as _;
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let start = || ("_zcode/turnState", serde_json::json!({"sessionId":"s1","running":true}));
        let end = |input: u64, ms: u64| serde_json::json!({
            "sessionId":"s1","running":false,"turnMs":ms,
            "usage":{"inputTokens":input,"outputTokens":350,"cachedReadTokens":900,"cachedWriteTokens":120,"totalTokens":input+1370}
        });
        let mut lp = CustomLoop::start_with_usages(AgentType::ZCode, vec![
            vec![start(),
                custom_update(serde_json::json!({"sessionUpdate":"usage_update","used":9999,"size":131072})),
                ("_zcode/turnState",end(180,4200)),
                ("$/zcode/turnState",end(9999,9999)),
                ("_zcode/turnState",end(9999,9999)), custom_text("first")],
            vec![start(), ("_zcode/turnState",end(12,1700)), custom_text("second")],
            // A late prior-turn end and idle/replay data have no opening
            // marker in this prompt, so they cannot seed its metadata.
            vec![("_zcode/turnState",end(9999,9999)),custom_text("third")],
        ], vec![Some(serde_json::from_value(serde_json::json!({
            "inputTokens":9999,"outputTokens":1,"totalTokens":10000
        })).unwrap()), None, None]).await;
        lp.agent_sends(vec![start(),("_zcode/turnState",end(9999,9999)),grok_barrier()]);
        lp.until_barrier().await;
        let parser = || crate::parsers::acp_native::AcpNativeParser::new_in(
            AgentType::ZCode, crate::paths::codeg_acp_transcripts_root(),
        );
        lp.run_turn("one", "first").await;
        // TurnComplete is the refetch trigger: its footer must already be
        // durable and readable, without a test-only flush after the event.
        let first = parser().get_conversation("s1").unwrap();
        let usage = first.turns[1].usage.as_ref().unwrap();
        assert_eq!((usage.input_tokens,usage.output_tokens,usage.cache_read_input_tokens,usage.cache_creation_input_tokens),(180,350,900,120));
        assert_eq!(first.turns[1].duration_ms,Some(4200));
        let stats = first.session_stats.unwrap();
        assert_eq!(stats.total_tokens,Some(1550));
        assert_eq!(stats.context_window_used_tokens,Some(9999));
        assert_eq!(stats.total_duration_ms,4200);
        lp.run_turn("two", "second").await;
        lp.run_turn("three", "third").await;
        let cold = parser().get_conversation("s1").unwrap();
        assert_eq!(cold.turns.len(),6);
        assert_eq!(cold.turns[3].usage.as_ref().unwrap().input_tokens,12);
        assert_eq!(cold.turns[3].duration_ms,Some(1700));
        assert!(cold.turns[5].usage.is_none());
        let raw = crate::acp_transcript::read_transcript("codeg-zcode-acp","s1");
        assert_eq!(raw.entries.iter().filter(|e| e.k==crate::acp_transcript::EntryKind::TurnEnd).count(),3);
        assert!(raw.entries.iter().rev().find(|e| e.k==crate::acp_transcript::EntryKind::TurnEnd).unwrap().p.get("usage").is_none());
        lp.shutdown().await;
    }).await;
}

/// A local cancel lets go of the prompt without waiting for the agent, so
/// the cancelled reply's last frames land on the idle loop. No turn end is
/// recorded ahead of them (as for every agent whose history is codeg's
/// transcript): the late chunk stays part of the reply it ends, and the
/// bridge's late report for the cancelled work bills no other prompt.
#[tokio::test]
async fn zcode_cancel_keeps_the_late_tail_in_its_reply_and_bills_no_other_prompt() {
    use crate::parsers::AgentParser as _;
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let turn_state = |body: serde_json::Value| ("_zcode/turnState", body);
        let start = || turn_state(serde_json::json!({"sessionId": "s1", "running": true}));
        let end = |input: u64| {
            turn_state(serde_json::json!({
                "sessionId": "s1", "running": false, "turnMs": 42,
                "usage": {"inputTokens": input, "outputTokens": 12}
            }))
        };
        let mut lp = CustomLoop::start_for(
            AgentType::ZCode,
            vec![
                vec![start(), end(30), custom_text("first")],
                vec![start(), custom_text("working, ")],
                vec![start(), end(5), custom_text("third")],
            ],
        )
        .await;
        lp.run_turn("one", "first").await;
        lp.open_turn("two", "working, ").await;
        lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
        lp.until("cancelled", |e| {
            matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
        })
        .await;
        lp.agent_sends(vec![custom_text("late tail"), end(777), grok_barrier()]);
        lp.until_barrier().await;
        // The cancelled prompt's own response, which nothing waits on.
        lp.respond.notify_one();
        lp.run_turn("three", "third").await;

        let raw = crate::acp_transcript::read_transcript("codeg-zcode-acp", "s1");
        let ends: Vec<_> = raw
            .entries
            .iter()
            .filter(|e| e.k == crate::acp_transcript::EntryKind::TurnEnd)
            .collect();
        assert_eq!(ends.len(), 2, "a local cancel records no turn end");
        assert_eq!(ends[0].p["usage"]["inputTokens"], 30);
        assert_eq!(ends[1].p["usage"]["inputTokens"], 5);
        let history = crate::parsers::acp_native::AcpNativeParser::new_in(
            AgentType::ZCode,
            crate::paths::codeg_acp_transcripts_root(),
        )
        .get_conversation("s1")
        .unwrap();
        assert_eq!(
            turn_shape(&history.turns),
            [
                "User: text \"one\"",
                "Assistant: text \"first\"",
                "User: text \"two\"",
                "Assistant: text \"working, late tail\"",
                "User: text \"three\"",
                "Assistant: text \"third\"",
            ]
        );
        assert!(history.turns[3].usage.is_none());
        lp.shutdown().await;
    })
    .await;
}

/// Bridge 0.96.3 ends a turn it could not complete `end_turn`, after a
/// notice saying so; the texts are 0.96.4's, captured against a stand-in
/// backend (a context window exceeded) and read from its `i18n.ts`.
#[test]
fn a_zcode_turn_the_bridge_failed_ends_as_a_refusal() {
    use agent_client_protocol::schema::v1::ContentChunk;
    let chunk = |text: &str| SessionUpdate::AgentMessageChunk(ContentChunk::new(text.into()));
    let usage = serde_json::json!({
        "zcode": { "usage": { "inputTokens": 10, "outputTokens": 2 } }
    })
    .as_object()
    .cloned();
    // (notice, also a failure after a reply: false for the content-safety
    // notice, which also ends a completed prompt whose held background
    // follow-up was refused)
    let notices = [
        ("[Turn failed: context_window_exceeded 400 invalid_request_error (context_window_exceeded). This reply was not completed — resolve the cause above, then resend.]", true),
        ("[回合失败：context_window_exceeded 400。本次回复未完成——请先处理上述问题，再重新发送。]", true),
        ("[Request blocked by the provider's content-safety check: 1301 [1301] 系统检测到输入或生成内容可能包含不安全或敏感内容. Resending the same content will be blocked again — if this keeps happening in this conversation, the conversation context itself trips the check: switch to a model from another provider, or continue in a new conversation.]", false),
        ("[请求被模型服务商的内容安全检查拦截：1301。同类内容原样重发仍会被拦截；若本会话连续出现，说明会话上下文本身触发了拦截——请改用其他服务商的模型，或新开会话继续。]", false),
        ("[Request failed: fetch failed. The session is still usable — please resend.]", true),
        ("[请求失败：fetch failed。会话仍可用，请重新发送消息重试。]", true),
    ];
    // What the turn loop does at a turn's end: the probe keeps the reply
    // chunks, and the dialect reads the stop reason off them.
    let zcode = crate::acp::dialect::dialect_for(AgentType::ZCode);
    let stop = |reason: &'static str,
                meta: Option<&serde_json::Map<String, serde_json::Value>>,
                last: Option<&str>,
                earlier: bool| {
        zcode.stop_reason(
            reason,
            &crate::acp::dialect::StopContext {
                meta,
                last_reply_chunk: last,
                earlier_reply: earlier,
                finished: true,
            },
        )
    };
    let reason_after =
        |updates: &[&str], meta: Option<&serde_json::Map<String, serde_json::Value>>| {
            let mut probe = TurnOutputProbe::new(0);
            for text in updates {
                probe.note_update(AgentType::ZCode, &chunk(text));
            }
            let reason = stop_reason_to_str(StopReason::EndTurn);
            stop(reason, meta, probe.last_reply_chunk.as_deref(), probe.earlier_reply)
                .unwrap_or(reason)
        };
    for (notice, after_a_reply) in notices {
        let wrapped = format!("\n\n{notice}\n");
        // The turn's only reply; an empty chunk, or the bridge's own
        // notices before the attempt that was refused (a retry, a queued
        // prompt, a filesystem-permission hint), do not count as one.
        assert_eq!(reason_after(&["  ", &wrapped], None), "refusal", "{notice}");
        assert_eq!(
            reason_after(
                &[
                    "[Network error, retrying (1/6)…]",
                    "[网络异常，正在重试 (2/6)…]",
                    "[The previous reply is still generating; sending once it finishes…]",
                    "[命令被文件系统权限拒绝(Permission denied):/etc/x。这不是沙箱拦截,弹窗无法放行——请检查该目录的权限(chmod/chown)或 macOS 隐私设置,或让 Agent 改用有权限的路径。(同一路径仅提示一次。)]",
                    "[The sandbox denied a write outside the whitelist. To grant a directory: choose Allow in the popup, or edit ~/.config/zcode-acp/sandbox.json and restart the session.]",
                    "[subagents] 1 running · 1 waiting",
                    "[子代理完成] 2 个结束 · 1 失败",
                    &wrapped
                ],
                None
            ),
            "refusal",
            "{notice}"
        );
        // A reply, even one in brackets, came first: the prompt is done
        // when a held follow-up is refused.
        let after_reply = if after_a_reply { "refusal" } else { "end_turn" };
        assert_eq!(reason_after(&["[]", &wrapped], None), after_reply, "{notice}");
        assert_eq!(
            reason_after(&["Partial reply. ", &wrapped], None),
            after_reply,
            "{notice}"
        );
        // A turn that ran to its end reports usage; another agent, or
        // another stop reason, is left alone.
        assert_eq!(reason_after(&[&wrapped], usage.as_ref()), "end_turn");
        assert_eq!(
            crate::acp::dialect::dialect_for(AgentType::Codex).stop_reason(
                "end_turn",
                &crate::acp::dialect::StopContext {
                    meta: None,
                    last_reply_chunk: Some(notice),
                    earlier_reply: false,
                    finished: true,
                },
            ),
            None
        );
        assert_eq!(stop("cancelled", None, Some(notice), false), None);
    }
    // A reply that only starts like a notice, a notice quoted in a reply,
    // or a notice the model went on after, is a reply.
    assert_eq!(
        reason_after(&["[Turn failed: is how the bridge words it."], None),
        "end_turn"
    );
    assert_eq!(
        reason_after(
            &["Here it is: [Turn failed: x. This reply was not completed — resolve the cause above, then resend.]"],
            None
        ),
        "end_turn"
    );
    assert_eq!(
        reason_after(&[notices[0].0, "Then the model went on."], None),
        "end_turn"
    );
    assert_eq!(reason_after(&[], None), "end_turn");
}

/// One prompt can hold several busy windows: a compaction it waited
/// behind (reported bare), then the rounds of an `/auto` loop. Each round
/// reports its own usage, so the reply carries their total; its duration
/// is codeg's own measurement of the prompt, not any round's clock.
#[tokio::test]
async fn zcode_a_prompt_held_over_several_windows_totals_them_on_codegs_clock() {
    use crate::parsers::AgentParser as _;
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let turn_state = |body: serde_json::Value| ("_zcode/turnState", body);
        let start = || turn_state(serde_json::json!({"sessionId": "s1", "running": true}));
        let end = |input: u64, ms: u64| {
            turn_state(serde_json::json!({
                "sessionId": "s1", "running": false, "turnMs": ms,
                "usage": {"inputTokens": input, "outputTokens": 10, "cachedReadTokens": 100}
            }))
        };
        let mut lp = CustomLoop::start_for(
            AgentType::ZCode,
            vec![vec![
                start(),
                turn_state(serde_json::json!({"sessionId": "s1", "running": false})),
                start(),
                custom_text("round one, "),
                end(40, 3_600_000),
                start(),
                end(2, 1_800_000),
                custom_text("round two"),
            ]],
        )
        .await;
        lp.run_turn("/auto ship it", "round two").await;

        let history = crate::parsers::acp_native::AcpNativeParser::new_in(
            AgentType::ZCode,
            crate::paths::codeg_acp_transcripts_root(),
        )
        .get_conversation("s1")
        .unwrap();
        assert_eq!(
            turn_shape(&history.turns),
            [
                "User: text \"/auto ship it\"",
                "Assistant: text \"round one, round two\"",
            ]
        );
        let reply = &history.turns[1];
        let usage = reply.usage.as_ref().unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_creation_input_tokens
            ),
            (42, 20, 200, 0)
        );
        let duration = reply.duration_ms.unwrap();
        assert!(duration < 1_800_000, "codeg's clock, got {duration}");
        lp.shutdown().await;
    })
    .await;
}
