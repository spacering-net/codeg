//! Qoder tests, through the connection (the dialect's own are in
//! `dialect::qoder`).

use super::*;
use crate::acp::dialect::qoder::{asks_in_flight, QODER_LAUNCH_SETTINGS, STOPPED_CALL_RESULT};

/// Qoder (1.1.76 through 1.1.81) never closes a tool call whose permission
/// request a Stop cancelled, so codeg closes it, as 1.1.75 did, ahead of
/// the turn's end, where the card still takes it.
#[tokio::test]
async fn a_stop_closes_the_qoder_calls_its_cancelled_permissions_gated() {
    let (events, settled) = events_of_a_stop(AgentType::Qoder).await;
    assert_eq!(
        events,
        [
            "resolved r1 None",
            "closed call-1 failed",
            "closed call-2 failed",
            "turn cancelled",
        ]
    );
    assert_eq!(
        settled,
        [
            ("r1".to_string(), StubSettled::Cancelled),
            ("r2".to_string(), StubSettled::Cancelled),
        ]
    );
}

/// The launch `build_agent` assembles for Qoder carries the settings right
/// after the registry's `--acp`. On Windows, where a Qoder installation
/// resolves, the launch names the real program rather than a cmd wrapper,
/// whose reparsing would strip the settings' quotes (see `acp::qoder`).
#[tokio::test]
async fn qoder_launch_carries_the_lazy_loading_settings() {
    let tail = Arc::new(StderrTail::new());
    let agent = build_agent(
        AgentType::Qoder,
        &BTreeMap::new(),
        Path::new("."),
        &tail,
        None,
        false,
    )
    .await
    .expect("Qoder's launch builds");
    let launch = format!("{agent:?}");
    let expected = format!(
        "{:?}, {:?}, {:?}",
        "--acp", "--settings", QODER_LAUNCH_SETTINGS
    );
    assert!(launch.contains(&expected), "{launch}");
}

#[cfg(windows)]
#[tokio::test]
async fn qoder_build_and_spawn_preserve_argv_and_the_workspace() {
    use tokio::io::AsyncReadExt;

    let node = crate::commands::acp::resolve_command_on_path("node")
        .expect("the fixture needs a real node");
    let root = tempfile::tempdir().unwrap();
    let tricky = root.path().join("Qoder A&%USERNAME% 中文");
    let shim = crate::acp::qoder::tests::npm_fixture(&tricky, false);
    let bin = shim.parent().unwrap();
    let entry = bin.join("node_modules/@qoder-ai/qodercli/bundle/qodercli.js");
    std::fs::write(
        &entry,
        "console.log(JSON.stringify({argv: process.argv.slice(2), cwd: process.cwd(), program: process.execPath}));\n",
    )
    .unwrap();
    let node_dir = tricky.join("Node");
    std::fs::create_dir_all(&node_dir).unwrap();
    let native_node = node_dir.join("node.exe");
    std::fs::copy(std::fs::canonicalize(node).unwrap(), &native_node).unwrap();
    std::fs::write(bin.join("node.js"), "// npm must exclude this from lookup").unwrap();
    let workspace = tricky.join("Workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let dispatcher = crate::acp::qoder::tests::dispatcher_fixture(root.path());

    // Both an npm qoder shim and the official dispatcher -> npm qodercli
    // path go through the production builder and AcpAgent spawn.
    for first_dir in [bin, dispatcher.parent().unwrap()] {
        let path = std::env::join_paths([first_dir, bin, &node_dir]).unwrap();
        let env = BTreeMap::from([
            ("Path".into(), path.to_string_lossy().into_owned()),
            ("PATHEXT".into(), ".EXE;.JS;.CMD".into()),
            ("QODER_CLI_BIN".into(), String::new()),
        ]);
        temp_env::async_with_vars([("PATH", Some(path.as_os_str()))], async {
            let tail = Arc::new(StderrTail::new());
            let agent =
                build_agent(AgentType::Qoder, &env, &workspace, &tail, None, false)
                    .await
                    .unwrap();
            let (stdin, mut stdout, mut stderr, mut child) = agent.spawn_process().unwrap();
            drop(stdin);
            let output = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                let mut out = Vec::new();
                let mut err = Vec::new();
                let (out_result, err_result, status) = tokio::join!(
                    stdout.read_to_end(&mut out),
                    stderr.read_to_end(&mut err),
                    child.wait()
                );
                out_result.unwrap();
                err_result.unwrap();
                (status.unwrap(), out, err)
            })
            .await;
            if output.is_err() {
                let _ = child.kill().await;
            }
            let (status, out, err) = output.expect("the fixture exits");
            assert!(status.success(), "{}", String::from_utf8_lossy(&err));
            let received: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(
                received["argv"],
                serde_json::json!(["--acp", "--settings", QODER_LAUNCH_SETTINGS])
            );
            assert_eq!(
                std::fs::canonicalize(received["cwd"].as_str().unwrap()).unwrap(),
                std::fs::canonicalize(&workspace).unwrap()
            );
            assert_eq!(
                std::fs::canonicalize(received["program"].as_str().unwrap()).unwrap(),
                std::fs::canonicalize(&native_node).unwrap()
            );
        })
        .await;
    }
}

/// A Stop while a permission request is pending, run the way codeg runs it:
/// `session/cancel`, the request answered `cancelled`, the turn ended at
/// once. Qoder (1.1.76 through 1.1.81) never closes the call that request
/// gated, so codeg closes it ahead of the turn's end, where its card still
/// takes the report; another agent's call is left open for the agent's own
/// closing report.
#[tokio::test]
async fn a_stop_with_a_permission_pending_closes_a_qoder_call_before_the_turn_ends() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let custom = AgentType::custom(IDLE_PROBE_AGENT).expect("a valid custom id");
        for (agent_type, closed_by_codeg) in [(AgentType::Qoder, true), (custom, false)] {
            let mut lp = CustomLoop::start_for(
                agent_type,
                vec![vec![
                    custom_update(serde_json::json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": "call-w",
                        "title": "Write X.md",
                        "kind": "edit",
                        "status": "pending",
                        "rawInput": {"file_path": "/tmp/X.md", "content": "x\n"},
                    })),
                    (
                        PERMISSION_REQUEST_FRAME,
                        serde_json::json!({
                            "sessionId": "s1",
                            "toolCall": {"toolCallId": "call-w"},
                            "options": [
                                {"optionId": "proceed_once", "name": "Allow", "kind": "allow_once"},
                                {"optionId": "cancel", "name": "Reject", "kind": "reject_once"},
                            ],
                        }),
                    ),
                ]],
            )
            .await;
            lp.state.write().await.turn_in_flight = true;
            lp.cmd_tx
                .send(ConnectionCommand::Prompt {
                    blocks: vec![PromptInputBlock::Text {
                        text: "write X.md".into(),
                    }],
                    user_message: None,
                    internal_suffix: Vec::new(),
                    reply_token: None,
                    receipt: None,
                    extension_frames: Vec::new(),
                    origin: None,
                })
                .await
                .expect("the loop is running");
            lp.until("the permission card", |e| {
                matches!(e, AcpEvent::PermissionRequest { .. })
            })
            .await;
            lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
            let end = lp
                .until("the stopped turn's end", |e| {
                    matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
                })
                .await;
            let closings: Vec<_> = lp.seen[..end]
                .iter()
                .filter_map(|e| match e {
                    AcpEvent::ToolCallUpdate {
                        tool_call_id,
                        status,
                        content,
                        ..
                    } if tool_call_id == "call-w" => Some((status.clone(), content.clone())),
                    _ => None,
                })
                .collect();
            if closed_by_codeg {
                assert_eq!(
                    closings,
                    [(
                        Some("failed".to_string()),
                        Some(STOPPED_CALL_RESULT.to_string())
                    )],
                    "{agent_type:?}"
                );
            } else {
                assert!(closings.is_empty(), "{agent_type:?}: {closings:?}");
            }
            lp.respond.notify_one();
            lp.shutdown().await;
        }
    })
    .await;
}

/// qodercli 1.1.67's `AskUserQuestion` form, verbatim off the wire.
fn qoder_ask_form() -> serde_json::Value {
    serde_json::json!({
        "mode": "form",
        "sessionId": "s1",
        "toolCallId": "toolu_b857",
        "message": "Answer Questions",
        "requestedSchema": {
            "type": "object",
            "title": "Answer Questions",
            "properties": {"q0": {
                "type": "string",
                "title": "Choice",
                "description": "Pick A or B?\nA: Option A.\nB: Option B.",
                "oneOf": [{"const": "A", "title": "A"}, {"const": "B", "title": "B"}],
            }},
            "required": ["q0"],
        },
        "_meta": {"qoder": {"toolName": "AskUserQuestion"}},
    })
}

/// Qoder streams its ask as a tool call of its own and completes it itself,
/// so the answered card codeg synthesizes for codex would only clobber that
/// call's input. The answer still goes back, keyed by the form's field —
/// and is kept, as sent, for that completion to show.
#[tokio::test]
async fn a_qoder_ask_is_answered_without_a_synthesized_card() {
    let (reply, events, state) =
        answer_form_elicitation(AgentType::Qoder, qoder_ask_form()).await;
    assert_eq!(
        state.read().await.qoder_ask_replies.get("toolu_b857"),
        Some(serde_json::json!({"q0": "A"}).as_object().unwrap())
    );
    assert_eq!(reply["action"], "accept", "{reply}");
    assert_eq!(reply["content"], serde_json::json!({"q0": "A"}), "{reply}");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AcpEvent::ToolCall { .. })),
        "{events:?}"
    );
}

/// The opening `tool_call` qodercli 1.1.67 streams for an `AskUserQuestion`.
fn qoder_ask_opening_frame(tool_call_id: &str, meta: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": tool_call_id,
        "status": "pending",
        "title": "Ask user",
        "kind": "other",
        "content": [{"type": "content", "content": {"type": "text", "text": "{\"questions\": []}"}}],
        "rawInput": {"questions": [
            {"question": "Pick A or B?", "header": "Choice", "multiSelect": false,
             "options": [{"label": "A", "description": "Option A."}, {"label": "B", "description": "Option B."}]},
            {"question": "Which extras?", "header": "Extras", "multiSelect": true,
             "options": [{"label": "X", "description": "Extra X."}, {"label": "Y", "description": "Extra Y."}]},
        ]},
        "_meta": meta,
    })
}

/// The completion qodercli 1.1.67 streams once the ask settles: the same
/// text in `content` and `rawOutput`.
fn qoder_ask_completion_frame(
    tool_call_id: &str,
    status: &str,
    text: &str,
) -> serde_json::Value {
    serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": tool_call_id,
        "status": status,
        "content": [{"type": "content", "content": {"type": "text", "text": text}}],
        "rawOutput": text,
    })
}

const QODER_ASK_ANSWERED: &str = "Your questions have been answered: \"Pick A or B?\"=\"B\", \
    \"Which extras?\"=\"X, free text\". You can now continue with these answers in mind.";

/// Over the real 1.1.67 frames, the completion of an answered ask reaches
/// the card as the answers — the sentence alone renders nothing selected.
#[tokio::test]
async fn a_qoder_ask_completion_carries_its_answers() {
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let qoder_meta = serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}});

    let (_, _, opening_output, _) = pi_emit(
        AgentType::Qoder,
        &mut cache,
        &mut cb,
        qoder_ask_opening_frame("toolu_b857", qoder_meta),
    )
    .await;
    assert!(opening_output.is_none(), "{opening_output:?}");
    pi_emit(
        AgentType::Qoder,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "toolu_b857",
            "status": "in_progress",
        }),
    )
    .await;
    let (_, _, raw_output, _) = pi_emit(
        AgentType::Qoder,
        &mut cache,
        &mut cb,
        qoder_ask_completion_frame("toolu_b857", "completed", QODER_ASK_ANSWERED),
    )
    .await;

    let envelope: serde_json::Value =
        serde_json::from_str(&raw_output.expect("the answers")).unwrap();
    assert_eq!(
        envelope,
        serde_json::json!({
            "answers": [
                {"header": "Choice", "question": "Pick A or B?", "selected": ["B"]},
                {"header": "Extras", "question": "Which extras?", "selected": ["X, free text"]},
            ],
            "declined": false,
        })
    );
    assert_eq!(
        asks_in_flight(&cb.dialect_state),
        0,
        "settled asks are forgotten"
    );
}

/// A `session/load` replay sends an answered ask once, already completed,
/// with Qoder's recorded `{questions, answers}` object as `rawOutput` (the
/// 1.1.67 replay of the session above, verbatim); it reaches the card as
/// the same answers the transcript gives.
#[tokio::test]
async fn a_replayed_qoder_ask_carries_its_recorded_answers() {
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let mut replayed = qoder_ask_opening_frame(
        "toolu_b857",
        serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}}),
    );
    replayed["status"] = serde_json::json!("completed");
    replayed["rawOutput"] = serde_json::json!({
        "questions": replayed["rawInput"]["questions"].clone(),
        "answers": {"Pick A or B?": "B", "Which extras?": "X, free text"},
    });

    let (_, _, raw_output, _) = pi_emit(AgentType::Qoder, &mut cache, &mut cb, replayed).await;

    let envelope: serde_json::Value =
        serde_json::from_str(&raw_output.expect("the answers")).unwrap();
    assert_eq!(
        envelope,
        serde_json::json!({
            "answers": [
                {"header": "Choice", "question": "Pick A or B?", "selected": ["B"]},
                {"header": "Extras", "question": "Which extras?", "selected": ["X, free text"]},
            ],
            "declined": false,
        })
    );
    assert_eq!(
        asks_in_flight(&cb.dialect_state),
        0,
        "a settled ask is not kept"
    );
}

/// Drive frames through one session, as a live connection does, and
/// return the last tool-call event's `raw_output`.
async fn qoder_frames(
    state: &Arc<RwLock<SessionState>>,
    cb: &mut CodeBuddyLiveState,
    frames: Vec<serde_json::Value>,
) -> Option<String> {
    let mut cache = ToolCallOutputCache::default();
    for frame in frames {
        let update: SessionUpdate = serde_json::from_value(frame).unwrap();
        emit_conversation_update(
            state,
            &EventEmitter::Noop,
            AgentType::Qoder,
            update,
            None,
            &mut cache,
            cb,
        )
        .await;
    }
    let guard = state.read().await;
    guard
        .in_process_events_after(0)
        .unwrap_or_default()
        .iter()
        .rev()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCall { raw_output, .. }
            | AcpEvent::ToolCallUpdate { raw_output, .. } => Some(raw_output.clone()),
            _ => None,
        })
        .flatten()
}

fn qoder_session() -> Arc<RwLock<SessionState>> {
    Arc::new(RwLock::new(SessionState::new(
        "conn-q".to_string(),
        AgentType::Qoder,
        None,
        "win".to_string(),
        None,
    )))
}

/// When codeg answered the form, the completion shows what it sent: the
/// chosen label and the user's own text apart, which the sentence Qoder
/// streams (`"X, free text"`) can no longer tell.
#[tokio::test]
async fn a_qoder_ask_completion_shows_the_reply_codeg_sent() {
    let state = qoder_session();
    let mut cb = CodeBuddyLiveState::default();
    let opening = qoder_ask_opening_frame(
        "toolu_b857",
        serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}}),
    );
    qoder_frames(&state, &mut cb, vec![opening]).await;
    state.write().await.qoder_ask_replies.insert(
        "toolu_b857".to_string(),
        serde_json::json!({"q0": "B", "q1": ["X", "free text"]})
            .as_object()
            .unwrap()
            .clone(),
    );

    let raw_output = qoder_frames(
        &state,
        &mut cb,
        vec![
            serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "toolu_b857",
                "status": "in_progress",
            }),
            qoder_ask_completion_frame("toolu_b857", "completed", QODER_ASK_ANSWERED),
        ],
    )
    .await;

    let envelope: serde_json::Value =
        serde_json::from_str(&raw_output.expect("the answers")).unwrap();
    assert_eq!(
        envelope["answers"],
        serde_json::json!([
            {"header": "Choice", "question": "Pick A or B?", "selected": ["B"]},
            {"header": "Extras", "question": "Which extras?", "selected": ["X", "free text"]},
        ])
    );
    assert!(state.read().await.qoder_ask_replies.is_empty(), "taken");
}

/// A reply is shown only by the completion it was sent for: a call that
/// fails instead drops it and keeps Qoder's own output, and an update that
/// does not settle the call leaves it in place.
#[tokio::test]
async fn a_qoder_ask_reply_is_shown_only_by_its_completion() {
    let state = qoder_session();
    let mut cb = CodeBuddyLiveState::default();
    let opening = qoder_ask_opening_frame(
        "toolu_b857",
        serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}}),
    );
    qoder_frames(&state, &mut cb, vec![opening]).await;
    state.write().await.qoder_ask_replies.insert(
        "toolu_b857".to_string(),
        serde_json::json!({"q0": "B"}).as_object().unwrap().clone(),
    );

    qoder_frames(
        &state,
        &mut cb,
        vec![serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "toolu_b857",
            "status": "in_progress",
        })],
    )
    .await;
    assert_eq!(state.read().await.qoder_ask_replies.len(), 1, "still owed");

    let failure = "Error: the question tool failed.";
    let raw_output = qoder_frames(
        &state,
        &mut cb,
        vec![qoder_ask_completion_frame("toolu_b857", "failed", failure)],
    )
    .await;
    assert_eq!(raw_output.as_deref(), Some(failure));
    assert!(state.read().await.qoder_ask_replies.is_empty(), "dropped");
}

/// What a reconnect hydrates from — the session's own record of the call —
/// agrees with what streamed: Qoder's original questions stay the input,
/// and the output is the answers, not the sentence.
#[tokio::test]
async fn a_qoder_ask_settles_with_its_questions_and_answers() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-q".to_string(),
        AgentType::Qoder,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let opening = qoder_ask_opening_frame(
        "toolu_b857",
        serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}}),
    );
    let questions = opening["rawInput"].clone();
    for frame in [
        opening,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "toolu_b857",
            "status": "in_progress",
        }),
        qoder_ask_completion_frame("toolu_b857", "completed", QODER_ASK_ANSWERED),
    ] {
        let update: SessionUpdate = serde_json::from_value(frame).unwrap();
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            AgentType::Qoder,
            update,
            None,
            &mut cache,
            &mut cb,
        )
        .await;
    }

    let guard = state.read().await;
    let call = guard
        .active_tool_calls
        .get("toolu_b857")
        .expect("the ask is recorded");
    assert_eq!(call.input.as_ref(), Some(&questions));
    let Some(crate::acp::session_state::ToolCallOutput::Json { value }) = &call.output else {
        panic!("the answers are the output: {:?}", call.output);
    };
    assert_eq!(value["answers"][0]["selected"], serde_json::json!(["B"]));
    assert_eq!(value["declined"], false);
}

/// Only an answered Qoder ask is rewritten: a declined one keeps Qoder's
/// rejection, and neither another Qoder tool nor another agent carrying the
/// same `_meta` is taken for an ask.
#[tokio::test]
async fn only_an_answered_qoder_ask_is_rewritten() {
    let rejection = "The user doesn't want to proceed with this tool use. The tool use \
                     was rejected.";
    let qoder_meta = serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}});
    let other_tool = serde_json::json!({"qoder": {"toolName": "Bash"}});
    for (agent_type, meta, status, text) in [
        (AgentType::Qoder, qoder_meta.clone(), "failed", rejection),
        (
            AgentType::Qoder,
            other_tool,
            "completed",
            QODER_ASK_ANSWERED,
        ),
        (
            AgentType::ClaudeCode,
            qoder_meta,
            "completed",
            QODER_ASK_ANSWERED,
        ),
    ] {
        let mut cache = ToolCallOutputCache::default();
        let mut cb = CodeBuddyLiveState::default();
        pi_emit(
            agent_type,
            &mut cache,
            &mut cb,
            qoder_ask_opening_frame("toolu_1", meta),
        )
        .await;
        let (_, _, raw_output, _) = pi_emit(
            agent_type,
            &mut cache,
            &mut cb,
            qoder_ask_completion_frame("toolu_1", status, text),
        )
        .await;
        assert_eq!(raw_output.as_deref(), Some(text), "{agent_type:?} {status}");
    }
}

/// A custom agent running qodercli speaks the Qoder dialect, so it gets the
/// CLI's quirks as the built-in does: form elicitation, its own MCP config
/// file (no wire servers), the in-stream ask and the Stop result.
#[test]
fn a_custom_qodercli_agent_gets_the_qoder_quirks() {
    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
        NpxSpec,
    };
    let _guard = hydrate_test_guard();
    let def = CustomAgentDef {
        registry_id: "my-qoder".to_string(),
        name: "My Qoder".to_string(),
        description: String::new(),
        version: String::new(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: "@qoder-ai/qodercli@1.2.1".to_string(),
                cmd: Some("qodercli".to_string()),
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
    let agent = AgentType::Custom("my-qoder");
    let caps = serde_json::to_value(build_client_capabilities(agent, HostToolsPolicy::Default))
        .unwrap();
    assert!(caps.get("elicitation").is_some(), "{caps}");
    assert!(agent_reads_own_mcp_config(agent));
    let dialect = crate::acp::dialect::dialect_for(agent);
    assert!(dialect.answers_questions_in_stream());
    assert_eq!(dialect.stopped_call_result(), Some(STOPPED_CALL_RESULT));
    hydrate(&[]);
}
