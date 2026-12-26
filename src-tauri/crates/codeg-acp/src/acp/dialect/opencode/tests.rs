//! The OpenCode dialect's hooks on plain data. The live path end to end (the
//! frames OpenCode put on the wire, through `emit_conversation_update`) is in
//! `connection/tests/opencode.rs`.

use std::sync::Arc;

use serde_json::json;
use tokio::sync::RwLock;

use super::live::OpenCodeLiveCall;
use super::*;
use crate::acp::dialect::selectors::testing::FakeHost;
use crate::acp::dialect::{dialect_for, LaunchChannel};

fn state() -> SharedState {
    Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )))
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().expect("an object").clone()
}

/// A tool-call frame with nothing but what the test names.
fn frame<'a>(
    tool_call_id: &'a str,
    opening: bool,
    name: Option<&'a str>,
    status: Option<&'a str>,
    raw_input: &'a mut Option<Value>,
    raw_output: &'a mut Option<Value>,
    meta: &'a mut Option<Map<String, Value>>,
) -> ToolFrame<'a> {
    ToolFrame {
        agent: AgentType::OpenCode,
        tool_call_id,
        opening,
        name,
        title: name,
        kind: None,
        status,
        content: None,
        locations: None,
        raw_input,
        raw_output,
        meta,
    }
}

#[test]
fn opencode_and_its_family_get_the_opencode_dialect() {
    assert_eq!(
        dialect_for(AgentType::OpenCode).name(),
        std::any::type_name::<OpenCode>()
    );
}

/// The form bit (its `question` tool asks only by form), the compaction bit
/// (else a compaction never reaches a card) and the child-updates key (the
/// only way a background sub-agent's work arrives).
#[test]
fn client_capabilities_ask_for_forms_compaction_and_child_updates() {
    let mut extras = ClientCapabilityExtras::default();
    OpenCode.client_capabilities(&mut extras);
    assert_eq!(
        extras,
        ClientCapabilityExtras {
            elicitation_form: true,
            session_notices: false,
            session_compaction: true,
            meta: map(json!({ OPENCODE_CHILD_UPDATES_CAPABILITY: true })),
        }
    );
}

#[test]
fn handshake_flags_are_no_goal_controls_and_its_own_mcp_config() {
    let flag = |flag| OpenCode.handshake_flag(flag, AgentType::OpenCode, None);
    assert!(flag(HandshakeFlag::NoGoalControls));
    assert!(flag(HandshakeFlag::ReadsOwnMcpConfig));
    assert!(!flag(HandshakeFlag::BridgesInteractionQuestions));
}

#[test]
fn codeg_tools_are_spelled_with_one_underscore() {
    assert_eq!(
        OpenCode.codeg_tool_spelling(),
        Some(CodegToolSpelling {
            joined_prefixes: &["codeg-mcp_"],
            title_prefix: None,
        })
    );
}

#[test]
fn questions_are_opencode_forms_answered_on_the_stream() {
    assert_eq!(OpenCode.elicitation_peer(), Some(ElicitationPeer::OpenCode));
    assert!(OpenCode.answers_questions_in_stream());
}

/// OpenCode 2.2.0's -32602 for a session it has no record of (the body as the
/// real binary sent it, id aside) is "not found"; its other -32602 answers
/// are not.
#[test]
fn session_open_failure_reads_its_session_not_found() {
    let error = |body: Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let not_found = error(json!({
        "code": -32602,
        "message": "Invalid params: session not found: ses_2a1e8a8d6ffeCtz2V8G7aJ6Qx3",
        "data": { "sessionId": "ses_2a1e8a8d6ffeCtz2V8G7aJ6Qx3" }
    }));
    assert_eq!(
        OpenCode.session_open_failure(&not_found),
        Some(OpenFailure::Classified("resource_not_found"))
    );
    let elsewhere = error(json!({
        "code": -32602,
        "message": "Invalid params: session ses_x does not belong to cwd: /p",
        "data": { "sessionId": "ses_x", "cwd": "/p" }
    }));
    assert_eq!(OpenCode.session_open_failure(&elsewhere), None);
    let no_id = error(json!({
        "code": -32602,
        "message": "Invalid params: session not found",
        "data": {}
    }));
    assert_eq!(OpenCode.session_open_failure(&no_id), None);
}

/// What [`AcpDialect::connection_frame`] makes of a notification.
async fn read_frame(host: &FakeHost, method: &str, params: &Value) -> Option<ConnectionFrame> {
    match OpenCode.connection_frame(RawFrame { method, params }, host) {
        Some(read) => Some(read.await),
        None => None,
    }
}

/// A child update becomes the `session/update` it stands for, a child's
/// compaction is taken (dropped), and every other method is left alone.
#[tokio::test]
async fn connection_frame_rewrites_child_updates() {
    let host = FakeHost::new(AgentType::OpenCode);
    let status = json!({
        "rootSessionId": "ses_root", "childSessionId": "ses_child",
        "parentSessionId": "ses_root", "depth": 1, "title": "t",
        "type": "status", "status": "running",
    });
    match read_frame(&host, OPENCODE_CHILD_UPDATE_METHOD, &status)
        .await
        .expect("taken up")
    {
        ConnectionFrame::Rewritten { method, params } => {
            assert_eq!(method, "session/update");
            assert_eq!(params["sessionId"], "ses_root");
            assert_eq!(params["update"]["sessionUpdate"], "session_info_update");
            assert_eq!(
                params["update"]["_meta"][OPENCODE_CHILD_STATUS_META_KEY]["status"],
                "running"
            );
        }
        other => panic!("rewritten expected: {other:?}"),
    }
    let compaction = json!({
        "rootSessionId": "ses_root", "childSessionId": "ses_child",
        "parentSessionId": "ses_root", "depth": 1, "type": "update",
        "update": {"sessionUpdate": "compaction_update", "compactionId": "msg_1",
            "status": "in_progress"},
    });
    assert!(matches!(
        read_frame(&host, OPENCODE_CHILD_UPDATE_METHOD, &compaction)
            .await
            .expect("taken up"),
        ConnectionFrame::Taken(events) if events.is_empty()
    ));
    assert!(read_frame(&host, "session/update", &status).await.is_none());
    assert!(read_frame(&host, "_kiro.dev/metadata", &status).await.is_none());
}

#[test]
fn is_subagent_tool_reads_a_non_empty_subagent_type() {
    assert!(OpenCode.is_subagent_tool(Some(r#"{"subagent_type":"researcher","prompt":"x"}"#)));
    assert!(!OpenCode.is_subagent_tool(Some(r#"{"subagent_type":"","prompt":"x"}"#)));
    assert!(!OpenCode.is_subagent_tool(Some(r#"{"prompt":"subagent_type"}"#)));
    assert!(!OpenCode.is_subagent_tool(Some("subagent_type: not json")));
    assert!(!OpenCode.is_subagent_tool(None));
}

/// Every goal update makes a card, and the objective it named is kept in the
/// dialect's memory, so the `null` that clears it still names the goal.
#[test]
fn goal_report_reads_opencode_goal_and_remembers_the_objective() {
    let mut memory = DialectState::default();
    let active = map(json!({ OPENCODE_GOAL_META_KEY: {
        "id": "g1", "objective": "ship it", "status": "active", "rounds": 0, "maxRounds": 50,
    }}));
    let report = OpenCode
        .goal_report(Some(&active), &mut memory)
        .expect("a goal report");
    assert!(report.active);
    assert!(report.marker.is_some());
    assert_eq!(
        memory
            .get::<OpenCodeMemory>()
            .and_then(|memory| memory.goal_objective.as_deref()),
        Some("ship it")
    );

    let cleared = map(json!({ OPENCODE_GOAL_META_KEY: null }));
    let report = OpenCode
        .goal_report(Some(&cleared), &mut memory)
        .expect("a goal report");
    assert!(!report.active);
    assert_eq!(
        report.marker.expect("a card").title,
        "Goal updated (complete): ship it"
    );

    // Not OpenCode's key, or no `_meta`: not its report.
    let other = map(json!({"goal": {"objective": "x"}}));
    assert!(OpenCode.goal_report(Some(&other), &mut memory).is_none());
    assert!(OpenCode.goal_report(None, &mut memory).is_none());
}

/// The main session's retry is the shared banner and leaves the frame to the
/// shared reading; a child's lifecycle is taken; anything else is not the
/// dialect's.
#[tokio::test]
async fn session_info_reads_retries_and_takes_child_lifecycles() {
    let state = state();
    let mut memory = DialectState::default();
    let retry = map(json!({ OPENCODE_RETRY_META_KEY: {
        "attempt": 2,
        "nextRetryAt": "2026-10-27T13:46:53.539Z",
        "error": {"type": "provider.internal", "message": "probe forced error 503", "status": 503},
    }}));
    let edit = OpenCode
        .session_info(&retry, &state, &mut memory)
        .expect("a retry")
        .await;
    assert!(!edit.taken);
    assert_eq!(edit.events.len(), 1);
    assert!(matches!(
        &edit.events[0],
        AcpEvent::TurnRetrying { message, error_status: Some(503), attempt: Some(1), .. }
            if message == "probe forced error 503"
    ));

    let cleared = map(json!({ OPENCODE_RETRY_META_KEY: null }));
    assert!(OpenCode.session_info(&cleared, &state, &mut memory).is_none());
    let unrelated = map(json!({"title": "x"}));
    assert!(OpenCode.session_info(&unrelated, &state, &mut memory).is_none());

    let created = map(json!({
        OPENCODE_CHILD_SESSION_META_KEY: {
            "id": "ses_child", "parentID": "ses_root", "depth": 1, "title": "alpha",
        },
        OPENCODE_CHILD_STATUS_META_KEY: {"status": "created"},
    }));
    let edit = OpenCode
        .session_info(&created, &state, &mut memory)
        .expect("a child's lifecycle")
        .await;
    assert!(edit.taken);
    assert!(edit.events.is_empty());
}

/// A chunk of the main session is none of the dialect's business.
#[test]
fn chunk_frame_leaves_the_main_session_alone() {
    let state = state();
    let mut memory = DialectState::default();
    let meta = map(json!({"vendor": 1}));
    for meta in [None, Some(&meta)] {
        let chunk = ChunkFrame {
            agent: AgentType::OpenCode,
            stream: ChunkStream::Message,
            text: "hi",
            message_id: None,
            meta,
        };
        assert!(OpenCode.chunk_frame(chunk, &state, &mut memory).is_none());
    }
}

/// The opening frame names the tool: stamped on `_meta` (unless the adapter
/// sent an `opencode` key itself), and kept for the frame's output, which
/// lets the result text render.
#[tokio::test]
async fn tool_frame_stamps_the_opening_name_and_tool_output_reads_it() {
    let state = state();
    let mut memory = DialectState::default();
    let (mut input, mut output, mut meta) = (Some(json!({})), None, None);
    let edit = OpenCode
        .tool_frame(
            frame("call_1", true, Some("glob"), Some("pending"), &mut input, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .expect("OpenCode edits every frame")
        .await;
    assert!(!edit.drop);
    assert_eq!(edit.meta, map(json!({ "opencode": { "toolName": "glob" } })));
    assert_eq!(edit.parent_tool_call_id, None);
    assert_eq!(edit.frame_title, None);
    // The text `content` carries is what renders: no output of the dialect's.
    assert_eq!(
        OpenCode.tool_output("call_1", Some("notes.txt"), &None, &mut memory),
        Some(None)
    );
    // Read once per frame.
    assert!(memory
        .get::<OpenCodeMemory>()
        .is_some_and(|memory| memory.frame_calls.is_empty()));

    let mut theirs = Some(map(json!({ "opencode": { "toolName": "theirs" } })));
    let (mut input, mut output) = (Some(json!({})), None);
    let edit = OpenCode
        .tool_frame(
            frame("call_2", true, Some("read"), Some("pending"), &mut input, &mut output, &mut theirs),
            &state,
            &mut memory,
        )
        .expect("OpenCode edits every frame")
        .await;
    assert!(edit.meta.is_empty(), "{:?}", edit.meta);
}

/// A dismissed `question` fails through the tool's error; the card shows it
/// as the user's (declined) answer, like the history parser.
#[tokio::test]
async fn tool_frame_shows_a_dismissed_question_as_answered() {
    let state = state();
    let mut memory = DialectState::default();
    let questions = json!({"questions": [{"question": "Which?", "options": []}]});
    let (mut input, mut output, mut meta) = (Some(questions), None, None);
    OpenCode
        .tool_frame(
            frame("call_q", true, Some("question"), Some("pending"), &mut input, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .expect("OpenCode edits every frame")
        .await;
    let mut input = None;
    let mut output = Some(json!({"error": "The user dismissed this question"}));
    let mut meta = None;
    let edit = OpenCode
        .tool_frame(
            frame("call_q", false, None, Some("failed"), &mut input, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .expect("OpenCode edits every frame")
        .await;
    assert_eq!(edit.status, Some("completed"));
    // Settled: the call's name is no longer kept for the turn.
    let live = &memory.get::<OpenCodeMemory>().expect("memory").live;
    assert!(live.calls.is_empty());
}

/// A turn forgets its calls, and keeps the sub-agent launches (a background
/// child outlives the turn that launched it).
#[test]
fn turn_started_forgets_the_turns_calls_only() {
    let mut memory = DialectState::default();
    {
        let memory = memory.get_or_default::<OpenCodeMemory>();
        memory
            .live
            .calls
            .insert("call_1".to_string(), OpenCodeLiveCall::default());
        memory.live.note_subagent("call_bg", Some("bg"), None);
        memory
            .frame_calls
            .insert("call_1".to_string(), FrameCall::default());
    }
    OpenCode.turn_started(&mut memory);
    let memory = memory.get::<OpenCodeMemory>().expect("memory");
    assert!(memory.live.calls.is_empty());
    assert!(memory.frame_calls.is_empty());
    assert_eq!(memory.live.subagents.len(), 1);
}

/// The same model at another provider is the same model.
#[test]
fn a_model_is_named_without_its_provider() {
    for (value, model) in [
        ("codeg-0a1b2c3d4e/fake-1", "fake-1"),
        ("openrouter/moonshotai/kimi-k3", "moonshotai/kimi-k3"),
        ("fake-1", "fake-1"),
    ] {
        assert_eq!(OpenCode.model_name(value), model);
    }
}

/// The 1.x refusal is the built-in agent's: a custom agent of the family is
/// not checked at all (so no binary is run here).
#[test]
fn check_launch_leaves_a_custom_agent_alone() {
    let env = BTreeMap::new();
    let launch = Launch {
        agent: AgentType::Custom("my-opencode"),
        family: AgentType::OpenCode,
        channel: LaunchChannel::Binary,
        knob_env: &env,
        runtime_env: &env,
        cwd: Path::new("/work/project"),
    };
    assert!(OpenCode
        .check_launch(&launch, Path::new("/opt/opencode"), Some("1.18.30"), "2.6.6")
        .is_none());
}
