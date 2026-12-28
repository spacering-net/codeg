//! OpenCode tests: the live path end to end, and the OpenCode dialect's
//! helpers it goes through.

use super::*;
use crate::acp::dialect::opencode::live::{OpenCodeChildSession, OpenCodeLiveState};
use crate::acp::dialect::opencode::tools::{opencode_live_tool_output, stamp_opencode_tool_name};
use crate::acp::dialect::opencode::{
    opencode_child_update_as_session_update, opencode_goal_marker, opencode_goal_value,
    opencode_retry_event, OpenCodeMemory, OPENCODE_CHILD_UPDATE_METHOD,
};
use crate::acp::dialect::{dialect_for, OpenFailure, Spawn};
use crate::acp::opencode_source::{limit_env, Limit};
use crate::acp::provider_binding::OnlyProvider;

/// The OpenCode dialect's live memory of a connection.
fn oc_live(cb: &CodeBuddyLiveState) -> &OpenCodeLiveState {
    &cb.dialect_state
        .get::<OpenCodeMemory>()
        .expect("the OpenCode dialect's memory")
        .live
}

/// OpenCode 2.2.5's list as it sent it to codeg's capabilities, plus a
/// `steer`. Only ZCode leaves any of them out, the commands codeg drives
/// itself; OpenCode lists its `goal` like every other agent, though over
/// ACP it does not work yet (see the OpenCode entry in `acp::registry`).
#[test]
fn opencode_lists_goal_and_zcode_leaves_its_own_commands_out() {
    let commands: Vec<agent_client_protocol::schema::v1::AvailableCommand> =
        serde_json::from_value(serde_json::json!([
            {"name": "init", "description": "guided AGENTS.md setup", "input": null},
            {"name": "review", "description": "review changes [commit|branch|pr], defaults to uncommitted", "input": null},
            {"name": "goal", "description": "keep working until an objective is met [pause|resume|clear]", "input": null},
            {"name": "compact", "description": "Compact the session", "input": null},
            {"name": "steer", "description": "steer the running turn", "input": null},
        ]))
        .unwrap();
    let names = |agent_type| {
        available_command_infos(agent_type, &commands)
            .into_iter()
            .map(|command| command.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(AgentType::ZCode), ["init", "review", "compact"]);
    for agent_type in [
        AgentType::OpenCode,
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::KimiCode,
    ] {
        assert_eq!(
            names(agent_type),
            ["init", "review", "goal", "compact", "steer"],
            "{agent_type:?}"
        );
    }
}

#[test]
fn opencode_goal_value_reads_its_own_key() {
    let goal = meta_map(serde_json::json!({"opencode/goal": {
        "id": "g1", "objective": "ship it", "status": "paused",
        "reason": "Paused by the user", "rounds": 1, "maxRounds": 50,
    }}));
    let value = opencode_goal_value(Some(&goal)).expect("goal");
    let marker = crate::acp::codex_goal::goal_marker(value).expect("marker");
    assert_eq!(marker.tool_name, "update_goal");
    assert_eq!(marker.title, "Goal updated (paused): ship it");
    // `null` is the clear, not an absent key.
    let cleared = meta_map(serde_json::json!({"opencode/goal": null}));
    assert_eq!(opencode_goal_value(Some(&cleared)), Some(&serde_json::Value::Null));
    // Clearing the paused goal still makes a card (it raises the notice).
    let mut last = None;
    assert!(opencode_goal_marker(&mut last, value).is_some());
    let clear = opencode_goal_marker(&mut last, &serde_json::Value::Null).expect("clear");
    assert_eq!(clear.title, "Goal updated (complete): ship it");
    // A clear this connection saw nothing before still makes one.
    let unseen = opencode_goal_marker(&mut last, &serde_json::Value::Null).expect("clear");
    assert_eq!(unseen.title, "update_goal");
    // Neither of the other agents' keys.
    let other = meta_map(serde_json::json!({"goal": {"objective": "x"}}));
    assert!(opencode_goal_value(Some(&other)).is_none());
    assert!(opencode_goal_value(None).is_none());
}

/// OpenCode 2.2.0 answers `session/load` of a session it does not have —
/// one only the 1.x tables hold — with -32602 and the session id (the body
/// below as the real binary sent it, id aside). That is the banner, not a
/// silent `session/new` over the row's history.
#[test]
fn opencode_dialect_takes_its_session_not_found_as_not_found() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let not_found = error(serde_json::json!({
        "code": -32602,
        "message": "Invalid params: session not found: ses_2a1e8a8d6ffeCtz2V8G7aJ6Qx3",
        "data": { "sessionId": "ses_2a1e8a8d6ffeCtz2V8G7aJ6Qx3" }
    }));
    let open_failure =
        |e: &agent_client_protocol::Error| dialect_for(AgentType::OpenCode).session_open_failure(e);
    assert_eq!(
        open_failure(&not_found),
        Some(OpenFailure::Classified("resource_not_found"))
    );
    // The shared classifier does not read OpenCode's shape: it is the
    // dialect's, consulted first (`run_connection`'s `forgotten_session`).
    assert_eq!(classify_session_load_error(&not_found), None);
    // OpenCode's history is its own database, not codeg's transcript.
    assert!(!recovers_load_failure_locally(
        AgentType::OpenCode,
        Some("resource_not_found")
    ));

    // Its other -32602 answers keep the old ladder: a session that does
    // exist in another directory is not one OpenCode forgot.
    let elsewhere = error(serde_json::json!({
        "code": -32602,
        "message": "Invalid params: session ses_x does not belong to cwd: /p",
        "data": { "sessionId": "ses_x", "cwd": "/p" }
    }));
    assert_eq!(open_failure(&elsewhere), None);
    assert_eq!(classify_session_load_error(&elsewhere), None);
    let no_id = error(serde_json::json!({
        "code": -32602,
        "message": "Invalid params: session not found",
        "data": {}
    }));
    assert_eq!(open_failure(&no_id), None);
    assert_eq!(classify_session_load_error(&no_id), None);
}

/// The captured opencode 1.18.23 completion envelope for a codeg-mcp
/// `ask_user_question` — the clean answer text on both channels, the
/// `rawOutput` one wrapped in `{output, metadata}`.
fn opencode_ask_raw_output() -> serde_json::Value {
    serde_json::json!({
        "output": "The user answered your question(s):\n1. [框架] 选一个前端框架\n   → 选项 A\n",
        "metadata": {"truncated": false},
    })
}

/// The envelope must never shadow `content`: it wraps the very same string,
/// and the JSON blob is what made an answered question render "no selection".
#[test]
fn opencode_live_tool_output_prefers_content() {
    let content = Some(
        "The user answered your question(s):\n1. [框架] 选一个前端框架\n   → 选项 A\n"
            .to_string(),
    );
    assert_eq!(
        opencode_live_tool_output(None, None, content.as_deref(), &Some(opencode_ask_raw_output())),
        None
    );
}

/// With no `content` the envelope is unwrapped to the bare result text —
/// never the stringified object. Whitespace-only content counts as none.
#[test]
fn opencode_live_tool_output_unwraps_output_when_content_empty() {
    let raw = Some(opencode_ask_raw_output());
    let expected =
        "The user answered your question(s):\n1. [框架] 选一个前端框架\n   → 选项 A\n";
    assert_eq!(
        opencode_live_tool_output(None, None, None, &raw).as_deref(),
        Some(expected)
    );
    assert_eq!(
        opencode_live_tool_output(None, None, Some("   "), &raw).as_deref(),
        Some(expected)
    );
}

/// Failures send `{error, metadata}`, and a command that writes only to
/// stderr leaves `output` empty while the combined stream stays in
/// `metadata.output` — both mirror `parsers/opencode.rs`.
#[test]
fn opencode_live_tool_output_falls_back_to_error_and_metadata_output() {
    let failed = Some(serde_json::json!({
        "error": "The tool call was aborted",
        "metadata": {},
    }));
    assert_eq!(
        opencode_live_tool_output(None, None, None, &failed).as_deref(),
        Some("The tool call was aborted")
    );

    let stderr_only = Some(serde_json::json!({
        "output": "",
        "metadata": {"output": "boom\n", "exit": 1},
    }));
    assert_eq!(
        opencode_live_tool_output(None, None, None, &stderr_only).as_deref(),
        Some("boom\n")
    );
}

/// An unrecognized payload still stringifies exactly as before — the fix
/// unwraps a known envelope, it never drops a result on the floor.
#[test]
fn opencode_live_tool_output_keeps_unknown_payloads() {
    let unknown = Some(serde_json::json!({"weird": {"shape": 1}}));
    assert_eq!(
        opencode_live_tool_output(None, None, None, &unknown).as_deref(),
        Some(r#"{"weird":{"shape":1}}"#)
    );
    assert_eq!(opencode_live_tool_output(None, None, None, &None), None);
}

/// The `read` exception to the "let `content` render" parity rule: OpenCode
/// hands the client the file body with its line numbers stripped, so only
/// `metadata.display` still knows where the excerpt starts. Frame captured
/// from opencode 1.18.30 driven over real ACP.
#[test]
fn opencode_live_read_output_keeps_the_line_numbers_history_shows() {
    let raw = Some(serde_json::json!({
        "output": "<path>/w/notes.txt</path>\n<type>file</type>\n<content>\n1: hello world\n2: second line\n</content>",
        "metadata": {
            "preview": "hello world\nsecond line",
            "truncated": false,
            "display": {
                "type": "file",
                "path": "/w/notes.txt",
                "text": "hello world\nsecond line",
                "lineStart": 1,
                "lineEnd": 2,
                "totalLines": 2
            }
        }
    }));
    // Wins over the clean `content` block, which carries the same text
    // WITHOUT `start_line` — the reason a finished read rendered one way
    // live and another after a reload.
    let content = Some("hello world\nsecond line".to_string());
    assert_eq!(
        opencode_live_tool_output(None, None, content.as_deref(), &raw).as_deref(),
        Some(r#"{"start_line":1,"content":"hello world\nsecond line"}"#)
    );
}

#[test]
fn opencode_tool_name_is_stamped_only_on_the_arg_less_opening_frame() {
    // Without an ACP `name` (OpenCode 1.x) the title is the name only on
    // the argument-less opening frame.
    let stamped = |status: &str, raw_input: serde_json::Value, title: &str| {
        stamp_opencode_tool_name(
            status,
            &Some(raw_input),
            None,
            title,
            None,
        )
    };
    // The real opening frame: `pending`, `rawInput: {}`, title = tool id.
    assert_eq!(
        stamped("pending", serde_json::json!({}), "glob"),
        Some(
            serde_json::json!({ "opencode": { "toolName": "glob" } })
                .as_object()
                .unwrap()
                .clone()
        )
    );
    // A replayed (loadSession) frame is also `pending`, but it is built from
    // the COMPLETED state — display title, populated input — so the empty
    // -input gate is what keeps the marker off it.
    assert_eq!(
        stamped("pending", serde_json::json!({"pattern": "*.txt"}), "notes.txt"),
        None
    );
    // Later frames in the lifecycle: nothing to record, the reducer keeps
    // the opening frame's meta.
    assert_eq!(
        stamped("in_progress", serde_json::json!({}), "glob"),
        None
    );
    assert_eq!(stamped("pending", serde_json::json!({}), "   "), None);
}

#[tokio::test]
async fn opencode_tool_name_stamp_leaves_other_agents_and_existing_meta_alone() {
    // The stamp is the OpenCode dialect's: the very opening frame it stamps
    // on OpenCode goes out from any other agent without an `opencode` key.
    for agent in [AgentType::ClaudeCode, AgentType::Codex, AgentType::Grok] {
        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-other".to_string(),
            agent,
            None,
            "win".to_string(),
            None,
        )));
        let mut cache = ToolCallOutputCache::default();
        let mut cb = CodeBuddyLiveState::default();
        let update: SessionUpdate = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_glob",
            "title": "glob",
            "kind": "other",
            "status": "pending",
            "rawInput": {},
        }))
        .expect("a tool_call frame");
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            agent,
            update,
            Some("/w"),
            &mut cache,
            &mut cb,
        )
        .await;
        let events: Vec<AcpEvent> = state
            .read()
            .await
            .in_process_events_after(0)
            .map(|events| events.iter().map(|e| e.payload.clone()).collect())
            .unwrap_or_default();
        let opened = events
            .iter()
            .find_map(|event| match event {
                AcpEvent::ToolCall {
                    tool_call_id, meta, ..
                } if tool_call_id == "call_glob" => Some(meta.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{agent:?}: the call is emitted: {events:#?}"));
        assert!(
            opened
                .as_ref()
                .and_then(|meta| meta.get("opencode"))
                .is_none(),
            "{agent:?}: {opened:?}"
        );
    }
    // Merges into whatever the adapter already sent, and never overwrites an
    // `opencode` key the adapter published itself.
    let with_sibling = stamp_opencode_tool_name(
        "pending",
        &None,
        None,
        "read",
        Some(
            serde_json::json!({ "vendor": { "x": 1 } })
                .as_object()
                .unwrap()
                .clone(),
        ),
    )
    .expect("meta");
    assert_eq!(with_sibling["vendor"], serde_json::json!({ "x": 1 }));
    assert_eq!(with_sibling["opencode"], serde_json::json!({ "toolName": "read" }));

    let preexisting = stamp_opencode_tool_name(
        "pending",
        &None,
        Some("read"),
        "read",
        Some(
            serde_json::json!({ "opencode": { "toolName": "theirs" } })
                .as_object()
                .unwrap()
                .clone(),
        ),
    )
    .expect("meta");
    assert_eq!(
        preexisting["opencode"],
        serde_json::json!({ "toolName": "theirs" })
    );
}

/// End-to-end over the frames opencode 1.18.23 actually put on the wire for a
/// codeg-mcp `ask_user_question` (captured by driving `opencode acp` against a
/// stub MCP server). The card reconstructs the answer from the result TEXT —
/// opencode drops the MCP `structuredContent` — so the completion must hand
/// the frontend that text, not the `{output, metadata}` blob that shadows it
/// and made an answered question render "no selection" while streaming.
#[tokio::test]
async fn opencode_ask_question_completion_emits_the_answer_text() {
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    let (_, _, opening_output, _) = pi_emit(
        AgentType::OpenCode,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_probe_1",
            "title": "codeg-mcp_ask_user_question",
            "kind": "other",
            "status": "pending",
            "locations": [],
            "rawInput": {},
        }),
    )
    .await;
    assert!(
        opening_output.is_none(),
        "the pending frame carries no result: {opening_output:?}"
    );

    let (content, _, raw_output, _) = pi_emit(
        AgentType::OpenCode,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_probe_1",
            "status": "completed",
            "content": [{
                "type": "content",
                "content": {
                    "type": "text",
                    "text": "The user answered your question(s):\n1. [框架] 选一个前端框架\n   → 选项 A\n",
                },
            }],
            "rawOutput": opencode_ask_raw_output(),
        }),
    )
    .await;

    assert_eq!(
        content.as_deref(),
        Some("The user answered your question(s):\n1. [框架] 选一个前端框架\n   → 选项 A\n"),
        "the clean answer text reaches the card"
    );
    assert!(
        raw_output.is_none(),
        "the envelope must not shadow it: {raw_output:?}"
    );
}

/// The unwrap is agent-gated: every other agent keeps the existing
/// `json_value_to_text` behavior for an object `rawOutput`.
#[tokio::test]
async fn non_opencode_keeps_the_stringified_envelope() {
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let (_, _, raw_output, _) = pi_emit(
        AgentType::ClaudeCode,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-1",
            "status": "completed",
            "rawOutput": {"output": "hi", "metadata": {"truncated": false}},
        }),
    )
    .await;
    assert_eq!(
        raw_output.as_deref(),
        Some(r#"{"output":"hi","metadata":{"truncated":false}}"#)
    );
}

async fn opencode_emit_all(
    frames: &[serde_json::Value],
) -> (Arc<RwLock<SessionState>>, Vec<AcpEvent>) {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let events = opencode_emit_more(&state, &mut cache, &mut cb, frames).await;
    (state, events)
}

/// Feed more frames on an existing connection; returns only the events
/// they produced.
async fn opencode_emit_more(
    state: &Arc<RwLock<SessionState>>,
    cache: &mut ToolCallOutputCache,
    cb: &mut CodeBuddyLiveState,
    frames: &[serde_json::Value],
) -> Vec<AcpEvent> {
    let before = state
        .read()
        .await
        .in_process_events_after(0)
        .map(|events| events.len())
        .unwrap_or_default();
    for frame in frames {
        let update: SessionUpdate =
            serde_json::from_value(frame.clone()).expect("OpenCode 2.2.0 wire shape");
        emit_conversation_update(
            state,
            &EventEmitter::Noop,
            AgentType::OpenCode,
            update,
            Some("/w"),
            cache,
            cb,
        )
        .await;
    }
    state
        .read()
        .await
        .in_process_events_after(0)
        .map(|events| events.iter().skip(before).map(|e| e.payload.clone()).collect())
        .unwrap_or_default()
}

const OC_ROOT: &str = "ses_e8267c824ffe6NWsy77YDestM5";
const OC_CHILD: &str = "ses_e8267be71ffeC80gJzN200uuKr";

fn oc_child_meta(id: &str, title: &str) -> serde_json::Value {
    serde_json::json!({
        "opencode/child-session": {"id": id, "parentID": OC_ROOT, "depth": 1, "title": title}
    })
}

/// The `subagent` launch of the capture: opening frame, two running frames,
/// then — after the child's own frames — its completion.
fn oc_subagent_launch(id: &str, description: &str) -> Vec<serde_json::Value> {
    let input = serde_json::json!({
        "agent": "general",
        "description": description,
        "prompt": "Read hello.txt and report.",
    });
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": id, "name": "subagent",
            "title": "subagent", "kind": "think", "status": "pending",
            "locations": [], "rawInput": {},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "in_progress",
            "kind": "think", "title": "subagent", "locations": [], "rawInput": input,
        }),
    ]
}

fn oc_child_frames(child: &str, title: &str) -> Vec<serde_json::Value> {
    let meta = oc_child_meta(child, title);
    let call = format!("{child}:call_sub_0_12");
    vec![
        serde_json::json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": "msg_17d9841a0001CyawuhY5pxRsXh:reasoning:0",
            "content": {"type": "text", "text": "Child thinking."},
            "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": call, "name": "read",
            "title": format!("{title}: read"), "kind": "read", "status": "pending",
            "locations": [], "rawInput": {}, "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "in_progress",
            "kind": "read", "title": format!("{title}: read"),
            "locations": [{"path": "/w/hello.txt"}], "rawInput": {"path": "hello.txt"},
            "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed",
            "locations": [{"path": "/w/hello.txt"}],
            "content": [{"type": "content", "content": {"type": "text",
                "text": "Read file hello.txt, lines 1-1\n1: hello world"}}],
            "rawOutput": {"metadata": {"truncated": false}}, "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "msg_17d98429b00125QWQ0AIhbDzmp",
            "content": {"type": "text", "text": "Child report: hello.txt read."},
            "_meta": meta,
        }),
    ]
}

fn oc_subagent_completion(id: &str, child: &str) -> serde_json::Value {
    serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed",
        "locations": [],
        "content": [{"type": "content", "content": {"type": "text", "text": format!(
            "<subagent sessionID=\"{child}\" state=\"completed\">\nChild report: hello.txt read.\n</subagent>"
        )}}],
        "rawOutput": {"metadata": {"sessionID": child, "status": "completed", "truncated": false}},
    })
}

/// OpenCode 2 sends a sub-agent's frames on the PARENT's session, marked
/// only with `_meta["opencode/child-session"]`. Routed, the child's
/// thoughts and reply land inside the launch's Agent card (the Claude
/// `parent_tool_use_id` route) and its tool calls nest under it, named
/// and titled as they would be at the top level; the launch itself is an
/// Agent card from its opening frame, and its result is the sub-agent's
/// answer without the `<subagent>` wrapper.
#[tokio::test]
async fn opencode_subagent_frames_land_in_the_launch_card() {
    let launch = "call_main_9_11";
    let mut frames = oc_subagent_launch(launch, "Probe child task");
    frames.extend(oc_child_frames(OC_CHILD, "Probe child task"));
    frames.push(oc_subagent_completion(launch, OC_CHILD));
    let (_, events) = opencode_emit_all(&frames).await;

    // Nothing of the child's reaches the main thread.
    for event in &events {
        match event {
            AcpEvent::ContentDelta {
                parent_tool_use_id, ..
            }
            | AcpEvent::Thinking {
                parent_tool_use_id, ..
            } => assert_eq!(parent_tool_use_id.as_deref(), Some(launch), "{event:?}"),
            _ => {}
        }
    }
    assert!(events.iter().any(|e| matches!(e,
        AcpEvent::Thinking { text, parent_tool_use_id: Some(p), .. }
            if text == "Child thinking." && p == launch)));
    assert!(events.iter().any(|e| matches!(e,
        AcpEvent::ContentDelta { text, parent_tool_use_id: Some(p), .. }
            if text == "Child report: hello.txt read." && p == launch)));

    // The launch: named `subagent` on its opening frame (the frontend
    // aliases it to the Agent card), then the `agent` sentinel with the
    // `subagent_type` the Agent card reads, kept through the completion.
    let launch_events: Vec<&AcpEvent> = events
        .iter()
        .filter(|e| match e {
            AcpEvent::ToolCall { tool_call_id, .. }
            | AcpEvent::ToolCallUpdate { tool_call_id, .. } => tool_call_id == launch,
            _ => false,
        })
        .collect();
    assert_eq!(launch_events.len(), 3, "{launch_events:#?}");
    assert_eq!(
        event_meta(launch_events[0]).unwrap()["opencode"]["toolName"],
        "subagent"
    );
    let AcpEvent::ToolCallUpdate {
        title, raw_input, ..
    } = launch_events[1]
    else {
        panic!("running update: {:?}", launch_events[1]);
    };
    assert_eq!(title.as_deref(), Some("agent"));
    let input: serde_json::Value = serde_json::from_str(raw_input.as_deref().unwrap()).unwrap();
    assert_eq!(input["subagent_type"], "general");
    assert_eq!(input["agent"], "general");
    let AcpEvent::ToolCallUpdate {
        title, raw_output, ..
    } = launch_events[2]
    else {
        panic!("completion: {:?}", launch_events[2]);
    };
    assert_eq!(title.as_deref(), Some("agent"));
    assert_eq!(raw_output.as_deref(), Some("Child report: hello.txt read."));

    // The child's call: its own name and title, nested under the launch.
    let child_call = format!("{OC_CHILD}:call_sub_0_12");
    let child_events: Vec<&AcpEvent> = events
        .iter()
        .filter(|e| match e {
            AcpEvent::ToolCall { tool_call_id, .. }
            | AcpEvent::ToolCallUpdate { tool_call_id, .. } => *tool_call_id == child_call,
            _ => false,
        })
        .collect();
    assert_eq!(child_events.len(), 3, "{child_events:#?}");
    for event in &child_events {
        let meta = event_meta(event).expect("every child frame carries its meta");
        assert_eq!(meta["codeg.parentToolCallId"], launch, "{event:?}");
        assert_eq!(meta["opencode"]["toolName"], "read", "{event:?}");
    }
    let AcpEvent::ToolCall { title, .. } = child_events[0] else {
        panic!("child opening: {:?}", child_events[0]);
    };
    assert_eq!(title, "read");
    let AcpEvent::ToolCallUpdate { title, .. } = child_events[1] else {
        panic!("child running: {:?}", child_events[1]);
    };
    assert_eq!(title.as_deref(), Some("read"));
    let AcpEvent::ToolCallUpdate { raw_output, .. } = child_events[2] else {
        panic!("child completion: {:?}", child_events[2]);
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(raw_output.as_deref().unwrap()).unwrap(),
        serde_json::json!({"start_line": 1, "content": "hello world"})
    );
}

/// A sub-agent's frames with no launch on screen — none seen, or one from
/// a turn that already ended (a background sub-agent) — are dropped: there
/// is no card to put them in, and rendered at the top level they would read
/// as the main agent's own reply. The history parser restores them inside
/// the launch's card on reload.
#[tokio::test]
async fn opencode_subagent_frames_without_a_live_launch_are_dropped() {
    let (_, events) = opencode_emit_all(&oc_child_frames(OC_CHILD, "Probe child task")).await;
    assert!(events.is_empty(), "{events:#?}");

    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let launch = "call_bgsub_0_2";
    opencode_emit_more(
        &state,
        &mut cache,
        &mut cb,
        &oc_subagent_launch(launch, "Background child"),
    )
    .await;
    // The turn ends (`TurnComplete` clears the turn's calls) while the
    // background child keeps working.
    state.write().await.active_tool_calls.clear();
    let late =
        opencode_emit_more(&state, &mut cache, &mut cb, &oc_child_frames(OC_CHILD, "Background child"))
            .await;
    assert!(late.is_empty(), "{late:#?}");
}

/// Two sub-agents running at once: a child is bound to the launch whose
/// `description` is its title (OpenCode titles the child session with it),
/// not merely to the newest launch; the completion's `metadata.sessionID`
/// then settles the binding for certain.
#[tokio::test]
async fn opencode_concurrent_subagents_bind_by_description() {
    let mut frames = oc_subagent_launch("call_a", "alpha task");
    frames.extend(oc_subagent_launch("call_b", "beta task"));
    frames.extend(oc_child_frames("ses_child_a", "alpha task"));
    frames.extend(oc_child_frames("ses_child_b", "beta task"));
    let (_, events) = opencode_emit_all(&frames).await;
    let parent_of = |child: &str| {
        events
            .iter()
            .find_map(|e| match e {
                AcpEvent::ToolCall {
                    tool_call_id, meta, ..
                } if tool_call_id.starts_with(child) => meta
                    .as_ref()
                    .and_then(|m| m["codeg.parentToolCallId"].as_str())
                    .map(str::to_string),
                _ => None,
            })
            .expect("child call emitted")
    };
    assert_eq!(parent_of("ses_child_a"), "call_a");
    assert_eq!(parent_of("ses_child_b"), "call_b");

    // A launch whose completion names a child it was not guessed for
    // takes that child over.
    let mut state = OpenCodeLiveState::default();
    state.note_subagent("call_x", Some("same"), None);
    state.note_subagent("call_y", Some("same"), None);
    let child = OpenCodeChildSession {
        id: "ses_c".to_string(),
        parent_id: Some(OC_ROOT.to_string()),
        title: Some("same".to_string()),
    };
    assert_eq!(state.parent_of_child(&child).as_deref(), Some("call_y"));
    state.bind_child("call_x", "ses_c");
    assert_eq!(state.parent_of_child(&child).as_deref(), Some("call_x"));
}

/// A nested sub-agent (a child's own `subagent` call) owns the grandchild
/// sessions: their frames nest under the nested launch, which itself
/// nests under the outer one.
#[tokio::test]
async fn opencode_nested_subagent_owns_its_grandchildren() {
    let mut opencode = OpenCodeLiveState::default();
    opencode.note_subagent("call_outer", Some("outer"), None);
    let child = OpenCodeChildSession {
        id: "ses_child".to_string(),
        parent_id: Some(OC_ROOT.to_string()),
        title: Some("outer".to_string()),
    };
    assert_eq!(opencode.parent_of_child(&child).as_deref(), Some("call_outer"));
    opencode.note_subagent("ses_child:call_inner", Some("inner"), Some("ses_child"));
    let grandchild = OpenCodeChildSession {
        id: "ses_grandchild".to_string(),
        parent_id: Some("ses_child".to_string()),
        title: Some("inner".to_string()),
    };
    assert_eq!(
        opencode.parent_of_child(&grandchild).as_deref(),
        Some("ses_child:call_inner")
    );
}

/// A dialect's title for a frame is the frame's own: it reaches the event and
/// the session's record of the call, and the shared title rewrite still has the
/// last word — a nested launch is `subagent` (never `Outer task: subagent`)
/// until its input makes it an Agent card, and `agent` from then on.
#[tokio::test]
async fn a_dialects_frame_title_is_shown_and_recorded_under_the_shared_rewrite() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let launch = oc_subagent_launch("call_outer", "Outer task");
    opencode_emit_more(&state, &mut cache, &mut cb, &launch).await;

    let nested = format!("{OC_CHILD}:call_inner");
    let frame = |update: &str, status: &str, raw_input: serde_json::Value| {
        serde_json::json!({
            "sessionUpdate": update, "toolCallId": nested, "name": "subagent",
            "title": "Outer task: subagent", "kind": "think", "status": status,
            "locations": [], "rawInput": raw_input,
            "_meta": oc_child_meta(OC_CHILD, "Outer task"),
        })
    };
    let input = serde_json::json!({
        "agent": "general", "description": "Inner task", "prompt": "Look around.",
    });
    let events = opencode_emit_more(
        &state,
        &mut cache,
        &mut cb,
        &[frame("tool_call", "pending", serde_json::json!({}))],
    )
    .await;
    let [AcpEvent::ToolCall { title, .. }] = events.as_slice() else {
        panic!("one opening: {events:#?}");
    };
    assert_eq!(title, "subagent");
    assert_eq!(
        state.read().await.active_tool_calls[&nested].label,
        "subagent"
    );

    let events = opencode_emit_more(
        &state,
        &mut cache,
        &mut cb,
        &[frame("tool_call_update", "in_progress", input)],
    )
    .await;
    let [AcpEvent::ToolCallUpdate { title, .. }] = events.as_slice() else {
        panic!("one update: {events:#?}");
    };
    assert_eq!(title.as_deref(), Some("agent"));
    assert_eq!(state.read().await.active_tool_calls[&nested].label, "agent");
}

/// A dialect that reads no goal off a frame claims nothing: the shared reading
/// of the connection's goal channel still makes its card. One it does read is
/// its alone, so a frame carrying both makes one card.
#[tokio::test]
async fn a_goal_the_dialect_does_not_read_is_left_to_the_shared_channel() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    state.write().await.neutral_goal_channel = true;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let info = |meta: serde_json::Value| {
        [serde_json::json!({"sessionUpdate": "session_info_update", "_meta": meta})]
    };
    let shared = serde_json::json!({"objective": "shared", "status": "active"});
    let own = serde_json::json!({"objective": "own", "status": "paused"});

    let events = opencode_emit_more(
        &state,
        &mut cache,
        &mut cb,
        &info(serde_json::json!({ "goal": shared })),
    )
    .await;
    assert!(
        matches!(events.as_slice(), [AcpEvent::ToolCall { raw_input: Some(input), .. }]
            if input.contains("shared")),
        "{events:#?}"
    );
    assert!(state.read().await.goal_active);

    let events = opencode_emit_more(
        &state,
        &mut cache,
        &mut cb,
        &info(serde_json::json!({ "goal": shared, "opencode/goal": own })),
    )
    .await;
    assert!(
        matches!(events.as_slice(), [AcpEvent::ToolCall { title, .. }]
            if title == "Goal updated (paused): own"),
        "{events:#?}"
    );
    assert!(!state.read().await.goal_active);
}

/// With `opencode/child-session-updates` advertised, a child's frames come
/// as `opencode/session/child_update` (OpenCode 2.2.0 capture): a status, or
/// the child's own update wrapped whole. Each becomes the `session/update`
/// on the ROOT session it stands for; a child's compaction is dropped.
#[test]
fn opencode_child_update_becomes_the_session_update_it_carries() {
    let created = serde_json::json!({
        "rootSessionId": "ses_e826307d6ffepX5ltg2opas3fw",
        "childSessionId": "ses_e8262f8d8ffe0wvkTrRBVfg0hJ",
        "parentSessionId": "ses_e826307d6ffepX5ltg2opas3fw",
        "depth": 1, "title": "Probe child task", "type": "status", "status": "created",
    });
    assert_eq!(
        opencode_child_update_as_session_update(&created),
        Some(serde_json::json!({
            "sessionId": "ses_e826307d6ffepX5ltg2opas3fw",
            "update": {
                "sessionUpdate": "session_info_update",
                "_meta": {
                    "opencode/child-session": {
                        "id": "ses_e8262f8d8ffe0wvkTrRBVfg0hJ",
                        "parentID": "ses_e826307d6ffepX5ltg2opas3fw",
                        "depth": 1,
                        "title": "Probe child task",
                    },
                    "codeg.opencodeChildStatus": {"status": "created"},
                },
            },
        }))
    );
    let update = serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": "msg_17d9d080d0016QSZY7AlmeeSUm",
        "content": {"type": "text", "text": "Child report: hello.txt read."},
        "_meta": {"opencode/child-session": {
            "id": "ses_e8262f8d8ffe0wvkTrRBVfg0hJ",
            "parentID": "ses_e826307d6ffepX5ltg2opas3fw", "depth": 1, "title": "Probe child task",
        }},
    });
    let wrapped = serde_json::json!({
        "rootSessionId": "ses_e826307d6ffepX5ltg2opas3fw",
        "childSessionId": "ses_e8262f8d8ffe0wvkTrRBVfg0hJ",
        "parentSessionId": "ses_e826307d6ffepX5ltg2opas3fw",
        "depth": 1, "title": "Probe child task", "type": "update", "update": update,
    });
    assert_eq!(
        opencode_child_update_as_session_update(&wrapped),
        Some(serde_json::json!({
            "sessionId": "ses_e826307d6ffepX5ltg2opas3fw",
            "update": update,
        }))
    );
    let compaction = serde_json::json!({
        "rootSessionId": "ses_root", "childSessionId": "ses_child",
        "parentSessionId": "ses_root", "depth": 1, "type": "update",
        "update": {"sessionUpdate": "compaction_update", "compactionId": "msg_1", "status": "in_progress"},
    });
    assert_eq!(opencode_child_update_as_session_update(&compaction), None);
    assert_eq!(
        opencode_child_update_as_session_update(&serde_json::json!({"type": "status"})),
        None,
        "no root session, nothing to route"
    );
}

/// Claims every message that reaches it, recording the notifications — the
/// tail of a test builder chain.
struct RecordNotifications(Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>);

impl<Counterpart: Role> HandleDispatchFrom<Counterpart> for RecordNotifications {
    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        _connection: ConnectionTo<Counterpart>,
    ) -> Result<Handled<Dispatch>, agent_client_protocol::Error> {
        if let Dispatch::Notification(notification) = &message {
            self.0.lock().unwrap().push((
                notification.method().to_string(),
                notification.params().clone(),
            ));
            return Ok(Handled::Yes);
        }
        Ok(Handled::No {
            message,
            retry: false,
        })
    }

    fn describe_chain(&self) -> impl std::fmt::Debug {
        "RecordNotifications"
    }
}

/// Over the real runtime: `opencode/session/child_update` is no ACP method
/// and carries no `sessionId` (and no `_` prefix, which the typed layer would
/// need to read it as an extension), yet it reaches the builder chain as an
/// untyped notification, and what the next handler sees is the rewritten
/// `session/update` — the message a session router claims.
#[tokio::test]
async fn opencode_child_update_reaches_the_chain_as_a_session_update() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = RecordNotifications(Arc::clone(&seen));
    let client = tokio::spawn(
        Client
            .builder()
            .with_handler(DialectConnectionFrames {
                dialect: dialect_for(AgentType::OpenCode),
                state: Arc::new(RwLock::new(SessionState::new(
                    "conn-opencode".to_string(),
                    AgentType::OpenCode,
                    None,
                    "win".to_string(),
                    None,
                ))),
                emitter: EventEmitter::Noop,
            })
            .with_handler(recorder)
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            }),
    );
    let agent_seen = Arc::clone(&seen);
    Agent
        .builder()
        .connect_with(agent_end, async move |cx: ConnectionTo<Client>| {
            for params in [
                serde_json::json!({
                    "rootSessionId": "ses_root", "childSessionId": "ses_child",
                    "parentSessionId": "ses_root", "depth": 1, "title": "t",
                    "type": "status", "status": "running",
                }),
                serde_json::json!({
                    "rootSessionId": "ses_root", "childSessionId": "ses_child",
                    "parentSessionId": "ses_root", "depth": 1, "type": "update",
                    "update": {"sessionUpdate": "compaction_update",
                        "compactionId": "msg_1", "status": "in_progress"},
                }),
                serde_json::json!({
                    "rootSessionId": "ses_root", "childSessionId": "ses_child",
                    "parentSessionId": "ses_root", "depth": 1, "type": "update",
                    "update": {"sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "hi"}},
                }),
            ] {
                cx.send_notification(UntypedMessage::new(
                    OPENCODE_CHILD_UPDATE_METHOD,
                    params,
                )?)?;
            }
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while agent_seen.lock().unwrap().len() < 2
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Ok(())
        })
        .await
        .expect("agent connection");
    client.abort();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "the child's compaction is dropped: {seen:#?}");
    assert!(seen.iter().all(|(method, params)| method == "session/update"
        && params["sessionId"] == "ses_root"));
    assert_eq!(seen[0].1["update"]["sessionUpdate"], "session_info_update");
    assert_eq!(seen[1].1["update"]["content"]["text"], "hi");
}

/// The synthesized `created` status binds the child to its launch at once,
/// before any frame of the child's own (and renders nothing itself).
#[tokio::test]
async fn opencode_child_created_status_binds_the_child_early() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let mut frames = oc_subagent_launch("call_a", "alpha task");
    frames.extend(oc_subagent_launch("call_b", "beta task"));
    let launches = opencode_emit_more(&state, &mut cache, &mut cb, &frames).await;
    let created = opencode_emit_more(
        &state,
        &mut cache,
        &mut cb,
        &[serde_json::json!({
            "sessionUpdate": "session_info_update",
            "_meta": {
                "opencode/child-session": {
                    "id": "ses_child", "parentID": OC_ROOT, "depth": 1, "title": "alpha task",
                },
                "codeg.opencodeChildStatus": {"status": "created"},
            },
        })],
    )
    .await;
    assert_eq!(launches.len(), 4);
    assert!(created.is_empty(), "{created:#?}");
    let bound = |id: &str| {
        oc_live(&cb)
            .subagents
            .iter()
            .find(|launch| launch.tool_call_id == id)
            .and_then(|launch| launch.child_id().map(str::to_string))
    };
    assert_eq!(bound("call_a").as_deref(), Some("ses_child"));
    assert_eq!(bound("call_b"), None);

    // A child whose title matches no launch (a retitled session) goes to
    // the newest launch still without a child.
    let mut opencode = OpenCodeLiveState::default();
    opencode.note_subagent("call_a", Some("alpha task"), None);
    opencode.note_subagent("call_b", Some("beta task"), None);
    let renamed = OpenCodeChildSession {
        id: "ses_renamed".to_string(),
        parent_id: Some(OC_ROOT.to_string()),
        title: Some("renamed".to_string()),
    };
    assert_eq!(opencode.parent_of_child(&renamed).as_deref(), Some("call_b"));
    let alpha = OpenCodeChildSession {
        id: "ses_alpha".to_string(),
        parent_id: Some(OC_ROOT.to_string()),
        title: Some("alpha task".to_string()),
    };
    assert_eq!(opencode.parent_of_child(&alpha).as_deref(), Some("call_a"));
}

// ---- OpenCode 2.2.0 background sub-agent ----------------------------------
//
// `subagent` with `background: true`, captured from `opencode acp` 2.2.0
// with `opencode/child-session-updates` advertised (task 443 capture F;
// sandbox paths shortened to `/w`): the launch completes at once, the turn
// answers, and the child's work and end arrive afterwards as
// `opencode/session/child_update` notifications.

const OC_BG_ROOT: &str = "ses_e82570332ffeM8aWU2r19lLW4X";
const OC_BG_CHILD: &str = "ses_e82570260ffeUoRkJNwoOFwhxy";
const OC_BG_LAUNCH: &str = "call_bgsub_0_2";
const OC_BG_TITLE: &str = "Background child";
/// What the child says last, its answer.
const OC_BG_REPORT: &str = "Background child report.";

/// A child's `opencode/session/child_update` status, as the session update
/// the OpenCode dialect's `connection_frame` rewrites it into.
fn oc_child_status(
    root: &str,
    child: &str,
    title: &str,
    event: serde_json::Value,
) -> serde_json::Value {
    let mut params = serde_json::json!({
        "rootSessionId": root, "childSessionId": child, "parentSessionId": root,
        "depth": 1, "title": title, "type": "status",
    });
    params
        .as_object_mut()
        .unwrap()
        .extend(event.as_object().unwrap().clone());
    opencode_child_update_as_session_update(&params).expect("a child status")["update"].clone()
}

/// Capture F's child's status.
fn oc_bg_status(status: &str) -> serde_json::Value {
    oc_child_status(
        OC_BG_ROOT,
        OC_BG_CHILD,
        OC_BG_TITLE,
        serde_json::json!({ "status": status }),
    )
}

/// Capture F up to the prompt's answer: the launch's opening and running
/// frames around the child's `created`, the completion that sends the
/// child to the background, its `running`, and the main agent's reply.
fn oc_background_launch_turn() -> Vec<serde_json::Value> {
    let running = serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": OC_BG_LAUNCH,
        "status": "in_progress", "kind": "think", "title": "subagent", "locations": [],
        "rawInput": {
            "agent": "general", "description": OC_BG_TITLE, "background": true,
            "prompt": "[[SCRIPT slowsub]] Read hello.txt slowly.",
        },
    });
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": OC_BG_LAUNCH, "name": "subagent",
            "title": "subagent", "kind": "think", "status": "pending", "locations": [],
            "rawInput": {},
        }),
        running.clone(),
        oc_bg_status("created"),
        running,
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": OC_BG_LAUNCH,
            "status": "completed", "locations": [],
            "content": [{"type": "content", "content": {"type": "text", "text": format!(
                "The subagent is working in the background (sessionID: {OC_BG_CHILD}). You will be notified automatically when it finishes.\nDO NOT sleep, poll for progress, ask the subagent for status, or duplicate this subagent's work; avoid working with the same files or topics it is using.\nWork on non-overlapping tasks, or briefly tell the user what you launched and end your response."
            )}}],
            "rawOutput": {"metadata": {"sessionID": OC_BG_CHILD, "status": "running", "truncated": false}},
        }),
        oc_bg_status("running"),
        serde_json::json!({
            "sessionUpdate": "agent_message_chunk", "messageId": "msg_17da8fdbd001sMOQKRx8LnNMWi",
            "content": {"type": "text", "text": "Launched a background subagent."},
        }),
    ]
}

/// …and the child's work once the turn has answered: a `read`, its report,
/// and its `completed`.
fn oc_background_child_work() -> Vec<serde_json::Value> {
    let meta = serde_json::json!({"opencode/child-session": {
        "id": OC_BG_CHILD, "parentID": OC_BG_ROOT, "depth": 1, "title": OC_BG_TITLE,
    }});
    let call = format!("{OC_BG_CHILD}:call_slowsub_0_3");
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": call, "name": "read",
            "title": "Background child: read", "kind": "read", "status": "pending",
            "locations": [], "rawInput": {}, "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "in_progress",
            "kind": "read", "title": "Background child: read",
            "locations": [{"path": "/w/hello.txt"}], "rawInput": {"path": "hello.txt"},
            "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed",
            "locations": [{"path": "/w/hello.txt"}],
            "content": [{"type": "content", "content": {"type": "text",
                "text": "Read file hello.txt, lines 1-1\n1: hello world"}}],
            "rawOutput": {"metadata": {"truncated": false}}, "_meta": meta,
        }),
        serde_json::json!({
            "sessionUpdate": "agent_message_chunk", "messageId": "msg_17da90652001beSHGbdK8zBgrv",
            "content": {"type": "text", "text": OC_BG_REPORT}, "_meta": meta,
        }),
        oc_bg_status("completed"),
    ]
}

/// A connection on capture F's session, which a settle names.
async fn oc_background_connection() -> Arc<RwLock<SessionState>> {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    state.write().await.external_id = Some(OC_BG_ROOT.to_string());
    state
}

/// `(outstanding, settled)` of each `BackgroundActivity` among `events`,
/// checking the parts every OpenCode report shares — the rows included:
/// one per task still out, and in this fixture that can only be the
/// background child, named by its session and pointing at its launch.
fn oc_background_reports(
    events: &[AcpEvent],
) -> Vec<(u32, Vec<crate::acp::types::BackgroundSettledInfo>)> {
    events
        .iter()
        .filter_map(|event| match event {
            AcpEvent::BackgroundActivity {
                session_id,
                turns,
                outstanding,
                outstanding_tasks,
                settled,
                watermark,
            } => {
                assert_eq!(session_id, OC_BG_ROOT);
                assert!(turns.is_empty() && *watermark == 0, "{event:?}");
                assert_eq!(outstanding_tasks.len() as u32, *outstanding, "{event:?}");
                for task in outstanding_tasks {
                    assert_eq!(task.task_id, OC_BG_CHILD);
                    assert_eq!(task.kind, crate::acp::types::BackgroundTaskKind::Agent);
                    assert_eq!(task.tool_use_id.as_deref(), Some(OC_BG_LAUNCH));
                    assert_eq!(task.description.as_deref(), Some(OC_BG_TITLE));
                    assert!(task.started_at_ms > 0, "{task:?}");
                }
                Some((*outstanding, settled.clone()))
            }
            _ => None,
        })
        .collect()
}

fn oc_background_settled(
    status: &str,
    summary: Option<&str>,
    result: Option<&str>,
) -> crate::acp::types::BackgroundSettledInfo {
    crate::acp::types::BackgroundSettledInfo {
        task_id: OC_BG_CHILD.to_string(),
        status: status.to_string(),
        summary: summary.map(str::to_string),
        tool_use_id: Some(OC_BG_LAUNCH.to_string()),
        result: result.map(str::to_string),
        interim: false,
    }
}

/// The launch completes into the background, which is reported as work
/// still out, right after the completion that shows the card running in
/// the background. The child works on after the turn has answered — none of
/// it renders, as no card is on screen for it — and its `completed`
/// settles the card with the child's report: one settle, naming the child
/// and the launch, and nothing left out.
#[tokio::test]
async fn opencode_background_subagent_settles_its_card_after_the_turn() {
    let state = oc_background_connection().await;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let turn =
        opencode_emit_more(&state, &mut cache, &mut cb, &oc_background_launch_turn()).await;
    assert_eq!(oc_background_reports(&turn), vec![(1, vec![])]);
    let completion = turn
        .iter()
        .position(|event| {
            matches!(event, AcpEvent::ToolCallUpdate { tool_call_id, status: Some(status), .. }
                if tool_call_id == OC_BG_LAUNCH && status == "completed")
        })
        .expect("the launch's completion");
    assert!(
        matches!(turn[completion + 1], AcpEvent::BackgroundActivity { .. }),
        "{turn:#?}"
    );
    assert_eq!(state.read().await.background_outstanding, 1);
    assert_eq!(
        state
            .read()
            .await
            .background_outstanding_tasks
            .iter()
            .map(|task| task.task_id.as_str())
            .collect::<Vec<_>>(),
        vec![OC_BG_CHILD],
        "the snapshot can list the child, not just count it"
    );

    // The turn answers (`TurnComplete` clears its calls).
    state.write().await.active_tool_calls.clear();
    let after =
        opencode_emit_more(&state, &mut cache, &mut cb, &oc_background_child_work()).await;
    assert_eq!(after.len(), 1, "only the settle: {after:#?}");
    assert_eq!(
        oc_background_reports(&after),
        vec![(
            0,
            vec![oc_background_settled("completed", None, Some(OC_BG_REPORT))]
        )]
    );
    assert_eq!(state.read().await.background_outstanding, 0);
    assert!(state.read().await.background_outstanding_tasks.is_empty());
}

/// A background child that ends while the turn that launched it still
/// runs: its work renders inside the launch's card, and its end settles the
/// card all the same (the frontend holds the settle until the turn's
/// message is promoted).
#[tokio::test]
async fn opencode_background_subagent_that_ends_inside_its_turn_settles_too() {
    let state = oc_background_connection().await;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let mut frames = oc_background_launch_turn();
    frames.extend(oc_background_child_work());
    let events = opencode_emit_more(&state, &mut cache, &mut cb, &frames).await;
    assert!(events.iter().any(|event| matches!(event,
        AcpEvent::ContentDelta { text, parent_tool_use_id: Some(parent), .. }
            if text == OC_BG_REPORT && parent == OC_BG_LAUNCH)));
    assert_eq!(
        oc_background_reports(&events),
        vec![
            (1, vec![]),
            (
                0,
                vec![oc_background_settled("completed", None, Some(OC_BG_REPORT))]
            ),
        ]
    );
}

/// A blocking launch's child ends before the launch completes, and the
/// completion carries the child's answer itself: no background report, no
/// settle, and nothing of the child kept.
#[tokio::test]
async fn opencode_blocking_subagent_settles_nothing() {
    let state = oc_background_connection().await;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let launch = "call_main_9_11";
    let title = "Probe child task";
    let status = |status: &str| {
        oc_child_status(
            OC_ROOT,
            OC_CHILD,
            title,
            serde_json::json!({ "status": status }),
        )
    };
    let mut frames = oc_subagent_launch(launch, title);
    frames.push(status("created"));
    frames.push(status("running"));
    frames.extend(oc_child_frames(OC_CHILD, title));
    frames.push(status("completed"));
    frames.push(oc_subagent_completion(launch, OC_CHILD));
    let events = opencode_emit_more(&state, &mut cache, &mut cb, &frames).await;
    assert!(oc_background_reports(&events).is_empty(), "{events:#?}");
    assert!(events.iter().any(|event| matches!(event,
        AcpEvent::ToolCallUpdate { tool_call_id, raw_output: Some(answer), .. }
            if tool_call_id == launch && answer == "Child report: hello.txt read.")));
    let child = oc_live(&cb).subagents[0].child.as_ref().expect("bound");
    assert!(child.ended.is_none() && child.answer.text.is_empty());

    // A late end for the same child changes nothing either.
    state.write().await.active_tool_calls.clear();
    let late = opencode_emit_more(&state, &mut cache, &mut cb, &[status("completed")]).await;
    assert!(late.is_empty(), "{late:#?}");
    assert_eq!(state.read().await.background_outstanding, 0);
}

/// An end no launch on this connection claims settles nothing — nor does
/// it touch a background launch that is still out.
#[tokio::test]
async fn opencode_unknown_child_end_settles_nothing() {
    let state = oc_background_connection().await;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let stray = |status: &str| {
        oc_child_status(
            OC_BG_ROOT,
            "ses_unknown",
            "Someone else",
            serde_json::json!({"status": status}),
        )
    };
    let none = opencode_emit_more(&state, &mut cache, &mut cb, &[stray("completed")]).await;
    assert!(none.is_empty(), "{none:#?}");

    opencode_emit_more(&state, &mut cache, &mut cb, &oc_background_launch_turn()).await;
    state.write().await.active_tool_calls.clear();
    let none = opencode_emit_more(&state, &mut cache, &mut cb, &[stray("failed")]).await;
    assert!(none.is_empty(), "{none:#?}");
    assert_eq!(state.read().await.background_outstanding, 1);
    let settle =
        opencode_emit_more(&state, &mut cache, &mut cb, &oc_background_child_work()).await;
    assert_eq!(oc_background_reports(&settle).len(), 1);
}

/// A child that fails reports how (its error is the settle's summary),
/// with what it said last; one whose end arrives before its launch's
/// completion settles at the completion.
#[tokio::test]
async fn opencode_background_subagent_failure_and_early_end_settle() {
    let state = oc_background_connection().await;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    opencode_emit_more(&state, &mut cache, &mut cb, &oc_background_launch_turn()).await;
    state.write().await.active_tool_calls.clear();
    let mut work = oc_background_child_work();
    work.pop();
    work.push(oc_child_status(
        OC_BG_ROOT,
        OC_BG_CHILD,
        OC_BG_TITLE,
        serde_json::json!({
            "status": "failed",
            "error": {"type": "provider.api", "message": "Rate limited"},
        }),
    ));
    let failed = opencode_emit_more(&state, &mut cache, &mut cb, &work).await;
    assert_eq!(
        oc_background_reports(&failed),
        vec![(
            0,
            vec![oc_background_settled(
                "failed",
                Some("Rate limited"),
                Some(OC_BG_REPORT)
            )]
        )]
    );

    // The end first, then the completion that says the launch went to the
    // background: settled at once, never counted as out.
    let state = oc_background_connection().await;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let mut frames = oc_background_launch_turn();
    let completion = frames.remove(4);
    frames.truncate(4);
    frames.push(serde_json::json!({
        "sessionUpdate": "agent_message_chunk", "messageId": "msg_child_1",
        "content": {"type": "text", "text": "Done already."},
        "_meta": {"opencode/child-session": {
            "id": OC_BG_CHILD, "parentID": OC_BG_ROOT, "depth": 1, "title": OC_BG_TITLE,
        }},
    }));
    frames.push(oc_bg_status("interrupted"));
    frames.push(completion);
    let events = opencode_emit_more(&state, &mut cache, &mut cb, &frames).await;
    assert_eq!(
        oc_background_reports(&events),
        vec![(
            0,
            vec![oc_background_settled(
                "interrupted",
                None,
                Some("Done already.")
            )]
        )]
    );
    assert_eq!(state.read().await.background_outstanding, 0);
}

/// The answer is what the child's LATEST message says — a new
/// `messageId`, or a tool call, starts it over — capped like every
/// background result.
#[test]
fn opencode_child_answer_is_its_latest_message_capped() {
    let mut opencode = OpenCodeLiveState::default();
    opencode.note_subagent("call_bg", Some("bg"), None);
    let child = OpenCodeChildSession {
        id: "ses_bg".to_string(),
        parent_id: Some(OC_ROOT.to_string()),
        title: Some("bg".to_string()),
    };
    let answer = |opencode: &mut OpenCodeLiveState| {
        opencode.subagents[0]
            .child
            .as_mut()
            .expect("bound")
            .answer
            .take()
    };
    opencode.child_text(&child, Some("msg_1"), "Let me look.");
    opencode.child_text(&child, Some("msg_2"), "The answer ");
    opencode.child_text(&child, Some("msg_2"), "is 42.");
    assert_eq!(answer(&mut opencode).as_deref(), Some("The answer is 42."));

    opencode.child_text(&child, Some("msg_3"), "Checking once more.");
    opencode.child_called_tool(&child);
    assert_eq!(
        answer(&mut opencode),
        None,
        "the tool call ended that message"
    );
    opencode.child_text(&child, Some("msg_4"), "  \n");
    assert_eq!(answer(&mut opencode), None, "a blank message is no answer");

    let max = crate::parsers::claude::BACKGROUND_RESULT_MAX_CHARS;
    let long = "界".repeat(max);
    opencode.child_text(&child, Some("msg_5"), &long);
    opencode.child_text(&child, Some("msg_5"), &long);
    let kept = &opencode.subagents[0].child.as_ref().unwrap().answer;
    assert_eq!(kept.chars, max + 1, "nothing kept past what the cap needs");
    assert_eq!(kept.text.chars().count(), max + 1);
    assert_eq!(answer(&mut opencode), Some(format!("{long}...")));
}

/// 2.x `read` results are the model's text (`Read file …, lines a-b` plus
/// `n: ` lines, a truncation notice after an `offset`/`limit` page); live
/// they are structured exactly as the history parser structures them.
#[tokio::test]
async fn opencode_read_result_is_structured_like_history() {
    let frames = [
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_main_3_5", "name": "read",
            "title": "read", "kind": "read", "status": "pending", "locations": [], "rawInput": {},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_3_5",
            "status": "in_progress", "kind": "read", "title": "read",
            "locations": [{"path": "/w/sub/nested.txt"}],
            "rawInput": {"path": "/w/sub/nested.txt", "offset": 2, "limit": 1},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_3_5",
            "status": "completed", "locations": [{"path": "/w/sub/nested.txt"}],
            "content": [{"type": "content", "content": {"type": "text", "text":
                "Read file /w/sub/nested.txt, lines 2-2\n2: n2\n[Output truncated. Continue reading with offset: 3]"}}],
            "rawOutput": {"metadata": {"truncated": true}},
        }),
    ];
    let (_, events) = opencode_emit_all(&frames).await;
    let raw_output = events.iter().rev().find_map(|e| match e {
        AcpEvent::ToolCallUpdate { raw_output, .. } => raw_output.clone(),
        _ => None,
    });
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw_output.unwrap()).unwrap(),
        serde_json::json!({"start_line": 2, "content": "n2"})
    );
}

/// `skill` results lose their `<skill_content>` envelope, as in history.
#[tokio::test]
async fn opencode_skill_result_is_unwrapped_like_history() {
    let body = "<skill_content name=\"probe-skill\">\n# Skill: probe-skill\n\n# Probe skill\n\nWhen loaded, say \"probe skill loaded\".\n\nBase directory for this skill: /w/skills/probe-skill\n</skill_content>";
    let frames = [
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_main_10_14", "name": "skill",
            "title": "skill", "kind": "other", "status": "pending", "locations": [], "rawInput": {},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_10_14",
            "status": "completed", "locations": [],
            "content": [{"type": "content", "content": {"type": "text", "text": body}}],
            "rawOutput": {"metadata": {"name": "probe-skill", "directory": "/w/skills/probe-skill", "truncated": false}},
        }),
    ];
    let (_, events) = opencode_emit_all(&frames).await;
    let raw_output = events.iter().rev().find_map(|e| match e {
        AcpEvent::ToolCallUpdate { raw_output, .. } => raw_output.clone(),
        _ => None,
    });
    assert_eq!(
        raw_output.as_deref(),
        Some(crate::parsers::opencode::unwrap_skill_content(body).as_str())
    );
    assert!(!raw_output.unwrap().contains("<skill_content"));
}

fn oc_question_frames(multiple: bool) -> Vec<serde_json::Value> {
    let mut question = serde_json::json!({
        "question": "Which color do you prefer?", "header": "Color",
        "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue", "description": "Cool"}],
    });
    if multiple {
        question["multiple"] = serde_json::Value::Bool(true);
    }
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_main_11_15", "name": "question",
            "title": "question", "kind": "other", "status": "pending", "locations": [], "rawInput": {},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_11_15",
            "status": "in_progress", "kind": "other", "title": "question", "locations": [],
            "rawInput": {"questions": [question]},
        }),
    ]
}

/// An answered OpenCode question completes with a sentence for the model
/// and the picks in `metadata.answers`; the card is handed the
/// `{declined, answers}` envelope history builds from the same data.
#[tokio::test]
async fn opencode_question_answers_reach_the_card_as_an_envelope() {
    let mut frames = oc_question_frames(true);
    frames.push(serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call_main_11_15",
        "status": "completed", "locations": [],
        "content": [{"type": "content", "content": {"type": "text", "text":
            "User has answered your questions: \"Which color do you prefer?\"=\"Blue\". You can now continue with the user's answers in mind."}}],
        "rawOutput": {"metadata": {"answers": [["Blue"]], "truncated": false}},
    }));
    let (_, events) = opencode_emit_all(&frames).await;
    let running_input = events.iter().find_map(|e| match e {
        AcpEvent::ToolCallUpdate { raw_input: Some(input), .. } => Some(input.clone()),
        _ => None,
    });
    let running_input: serde_json::Value =
        serde_json::from_str(&running_input.expect("running frame input")).unwrap();
    assert_eq!(running_input["questions"][0]["multiSelect"], true);
    let raw_output = events.iter().rev().find_map(|e| match e {
        AcpEvent::ToolCallUpdate { raw_output, .. } => raw_output.clone(),
        _ => None,
    });
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw_output.unwrap()).unwrap(),
        serde_json::json!({"declined": false, "answers": [{
            "header": "Color", "question": "Which color do you prefer?", "selected": ["Blue"],
        }]})
    );
}

/// A dismissed question unwinds as a failure ("The user dismissed this
/// question"); like history, it is the user's answer — declined — not a
/// failed call.
#[tokio::test]
async fn opencode_dismissed_question_is_declined_not_failed() {
    let mut frames = oc_question_frames(false);
    frames.push(serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call_main_11_15",
        "status": "failed", "kind": "other", "title": "question", "locations": [],
        "content": [{"type": "content", "content": {"type": "text", "text": "The user dismissed this question"}}],
        "rawOutput": {"metadata": {}, "error": "The user dismissed this question"},
    }));
    let (_, events) = opencode_emit_all(&frames).await;
    let Some(AcpEvent::ToolCallUpdate {
        status, raw_output, ..
    }) = events.last()
    else {
        panic!("{events:#?}");
    };
    assert_eq!(status.as_deref(), Some("completed"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(raw_output.as_deref().unwrap()).unwrap(),
        serde_json::json!({"declined": true, "answers": []})
    );
}

fn oc_execute_frames() -> Vec<serde_json::Value> {
    let code = "const r = await tools.probe.echo({ text: 'hi from code mode' });\nreturn r";
    vec![
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_main_13_17", "name": "execute",
            "title": "execute", "kind": "other", "status": "pending", "locations": [], "rawInput": {},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_13_17",
            "status": "in_progress", "kind": "other", "title": "execute", "locations": [],
            "rawInput": {"code": code},
        }),
    ]
}

fn oc_execute_completion() -> serde_json::Value {
    serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call_main_13_17",
        "status": "completed", "locations": [],
        "content": [{"type": "content", "content": {"type": "text", "text": "{\n  \"echoed\": \"hi from code mode\"\n}"}}],
        "rawOutput": {"metadata": {
            "toolCalls": [{"tool": "probe.echo", "status": "completed", "input": {"text": "hi from code mode"}}],
            "truncated": false,
        }},
    })
}

/// OpenCode 2 runs every MCP tool through `execute` and reports the calls a
/// script made only in the completion's `metadata.toolCalls`. They reach the
/// card on the call's `_meta` (`codeg.codeModeCalls`, verbatim), alongside —
/// not instead of — what the call's `_meta` already held, and the result
/// text stays the card's output.
#[tokio::test]
async fn opencode_execute_completion_carries_its_calls_on_the_meta() {
    let mut frames = oc_execute_frames();
    frames.push(oc_execute_completion());
    let (_, events) = opencode_emit_all(&frames).await;
    let Some(AcpEvent::ToolCallUpdate {
        meta, raw_output, ..
    }) = events.last()
    else {
        panic!("{events:#?}");
    };
    assert!(raw_output.is_none(), "the result text renders as content");
    let meta = meta.as_ref().expect("the completion carries the calls");
    assert_eq!(
        meta["codeg.codeModeCalls"],
        serde_json::json!([{"tool": "probe.echo", "status": "completed", "input": {"text": "hi from code mode"}}])
    );
    assert_eq!(meta["opencode"]["toolName"], "execute");

    // The running frames carry no meta at all: the opening frame's stays.
    assert!(events[1..events.len() - 1].iter().all(|e| event_meta(e).is_none()));
}

/// A code-mode delegation's card holds the broker's `codeg.delegation`
/// meta; the completion's meta, which REPLACES the call's, must keep it.
#[tokio::test]
async fn opencode_execute_completion_keeps_the_delegation_meta() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    )));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    opencode_emit_more(&state, &mut cache, &mut cb, &oc_execute_frames()).await;
    // What `ConnectionManagerMetaWriter::write_meta` emits.
    let delegation = serde_json::json!({"status": "running", "child_connection_id": "conn-child"});
    emit_with_state(
        &state,
        &EventEmitter::Noop,
        AcpEvent::ToolCallUpdate {
            tool_call_id: "call_main_13_17".to_string(),
            title: None,
            status: None,
            content: None,
            raw_input: None,
            raw_output: None,
            raw_output_append: None,
            locations: None,
            meta: Some(serde_json::json!({ "codeg.delegation": delegation })),
            images: None,
        },
    )
    .await;
    let events =
        opencode_emit_more(&state, &mut cache, &mut cb, &[oc_execute_completion()]).await;
    let meta = event_meta(events.last().unwrap()).expect("completion meta");
    assert_eq!(meta["codeg.delegation"], delegation);
    assert!(meta["codeg.codeModeCalls"].is_array());
}

/// OpenCode completes a command that exited non-zero successfully, the
/// exit code in `metadata.exit` and a closing "Exited with code N" block;
/// the code reaches the card as `codeg.exitCode`.
#[tokio::test]
async fn opencode_shell_exit_code_reaches_the_meta() {
    let frames = [
        serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "call_main_1_3", "name": "shell",
            "title": "shell", "kind": "execute", "status": "pending",
            "locations": [{"path": "/w"}], "rawInput": {"cwd": "/w"},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_1_3",
            "status": "in_progress", "kind": "execute", "title": "ls /definitely-not-here",
            "locations": [{"path": "/w/sub"}], "rawInput": {"command": "ls /definitely-not-here", "workdir": "sub"},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call_main_1_3",
            "status": "completed", "locations": [{"path": "/w/sub"}],
            "content": [
                {"type": "content", "content": {"type": "text", "text": "ls: /definitely-not-here: No such file or directory\n"}},
                {"type": "content", "content": {"type": "text", "text": "Exited with code 1"}},
            ],
            "rawOutput": {"metadata": {"status": "completed", "truncated": false, "exit": 1}},
        }),
    ];
    let (_, events) = opencode_emit_all(&frames).await;
    // The opening frame is stamped from its ACP `name`, though its input
    // (`{cwd}`) is not empty.
    assert_eq!(event_meta(&events[0]).unwrap()["opencode"]["toolName"], "shell");
    let meta = event_meta(events.last().unwrap()).expect("completion meta");
    assert_eq!(meta["codeg.exitCode"], 1);
    assert_eq!(meta["opencode"]["toolName"], "shell");

    // A clean exit says nothing new: the call's meta is left alone.
    let mut clean = frames.to_vec();
    clean[2]["rawOutput"]["metadata"]["exit"] = serde_json::json!(0);
    let (_, events) = opencode_emit_all(&clean).await;
    assert!(event_meta(events.last().unwrap()).is_none());
}

/// OpenCode 2.2.0's retry announcement (capture): the shared retry banner,
/// numbered by retry, with the error and the wait; the `null` that follows
/// emits nothing (the banner clears when the retried step streams).
#[test]
fn opencode_retry_announcement_is_the_retry_banner() {
    let meta = serde_json::json!({
        "opencode/retry": {
            "attempt": 2,
            "nextRetryAt": "2026-10-27T13:46:53.539Z",
            "error": {
                "type": "provider.internal",
                "message": "probe forced error 503",
                "status": 503,
                "response": {"body": "{\"error\": {\"message\": \"probe forced error 503\"}}"},
            },
        }
    });
    let now = chrono::DateTime::parse_from_rfc3339("2026-10-27T13:46:51.539Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let Some(AcpEvent::TurnRetrying {
        message,
        error_status,
        attempt,
        max_retries,
        retry_delay_ms,
        ..
    }) = opencode_retry_event(meta.as_object(), now)
    else {
        panic!("retry banner expected");
    };
    assert_eq!(message, "probe forced error 503");
    assert_eq!(error_status, Some(503));
    assert_eq!(attempt, Some(1));
    assert_eq!(max_retries, None);
    assert_eq!(retry_delay_ms, Some(2000));
    let cleared = serde_json::json!({"opencode/retry": null});
    assert!(opencode_retry_event(cleared.as_object(), now).is_none());
}

/// The retry announcement reaches the banner through the live path; a
/// child session's own retry does not.
#[tokio::test]
async fn opencode_retry_frames_reach_the_banner_from_the_main_session_only() {
    let retry = serde_json::json!({
        "attempt": 2,
        "nextRetryAt": "2026-10-27T13:46:53.539Z",
        "error": {"type": "provider.internal", "message": "probe forced error 503", "status": 503},
    });
    let (_, events) = opencode_emit_all(&[
        serde_json::json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": retry}}),
        serde_json::json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": null}}),
        serde_json::json!({"sessionUpdate": "session_info_update", "_meta": {
            "opencode/retry": retry,
            "opencode/child-session": {"id": "ses_child", "parentID": OC_ROOT, "depth": 1},
        }}),
    ])
    .await;
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(matches!(events[0], AcpEvent::TurnRetrying { .. }));
}

/// A tool call's name comes from the ACP `name` whenever OpenCode 2 sends
/// one — on a replayed frame that already carries input too, and under a
/// sub-agent's prefixed title.
#[test]
fn opencode_tool_name_is_stamped_from_the_acp_name() {
    let replayed = stamp_opencode_tool_name(
        "pending",
        &Some(serde_json::json!({"pattern": "*.txt"})),
        Some("glob"),
        "glob",
        None,
    )
    .expect("stamped");
    assert_eq!(replayed["opencode"]["toolName"], "glob");
    let child = stamp_opencode_tool_name(
        "pending",
        &Some(serde_json::json!({})),
        Some("read"),
        "Probe child task: read",
        None,
    )
    .expect("stamped");
    assert_eq!(child["opencode"]["toolName"], "read");
}

// ─── is_subagent_invocation ─────────────────────────────────

#[test]
fn subagent_detects_opencode_with_subagent_type_regardless_of_title() {
    // OpenCode's ACP title is the user-facing description (e.g. the
    // task's `description` field), NOT the internal tool name. The
    // historical-parser equivalent at parsers/opencode.rs:425-429
    // anchors on `tool == "task"`, which we can't replicate here
    // because ACP doesn't expose the internal tool name — so we rely
    // solely on agent_type + subagent_type. Verify the detection
    // triggers regardless of the title shape.
    let input = Some(r#"{"subagent_type":"researcher","prompt":"x"}"#.to_string());
    assert!(is_subagent_invocation(AgentType::OpenCode, &input));
}

// ─── the model a session runs on ────────────────────────────

/// The state of an OpenCode connection launched with `env`.
fn launched_with(env: &BTreeMap<String, String>) -> Arc<RwLock<SessionState>> {
    let mut state = SessionState::new(
        "conn-opencode".to_string(),
        AgentType::OpenCode,
        None,
        "win".to_string(),
        None,
    );
    dialect_for(AgentType::OpenCode).seed_session_state(
        &Spawn {
            agent: AgentType::OpenCode,
            family: AgentType::OpenCode,
            knob_env: env,
            runtime_env: env,
            cwd: Path::new("/work/project"),
            session_id: None,
        },
        &mut state,
    );
    Arc::new(RwLock::new(state))
}

/// The model OpenCode is on after it was told to use the given one.
type TakesModel = fn(String) -> Result<String, agent_client_protocol::Error>;

/// Open a session that reports `reported` as its model and offers `offered`,
/// with the model `saved`; `takes` answers a set. Gives the models codeg set on
/// it, and how it ended.
async fn establish_on_model(
    state: &Arc<RwLock<SessionState>>,
    reported: &'static str,
    offered: &'static [&'static str],
    saved: Option<&str>,
    takes: TakesModel,
) -> (Vec<String>, Result<(), AcpError>) {
    establish_on_models(state, reported, (offered, offered), saved, takes).await
}

/// [`establish_on_model`] of a session that offers `opened` when it opens, and
/// `offered` once a model was set.
async fn establish_on_models(
    state: &Arc<RwLock<SessionState>>,
    reported: &'static str,
    (opened, offered): (&'static [&'static str], &'static [&'static str]),
    saved: Option<&str>,
    takes: impl Fn(String) -> Result<String, agent_client_protocol::Error> + Send + Sync + 'static,
) -> (Vec<String>, Result<(), AcpError>) {
    use agent_client_protocol::schema::v1::SetSessionConfigOptionResponse;

    fn options(model: &str, offered: &[&str]) -> Vec<SessionConfigOption> {
        let offered: Vec<serde_json::Value> = offered
            .iter()
            .map(|value| serde_json::json!({"value": value, "name": value}))
            .collect();
        serde_json::from_value(serde_json::json!([{
            "type": "select",
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": model,
            "options": offered,
        }]))
        .expect("parses")
    }

    let received: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let set = Arc::clone(&received);
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx: ConnectionTo<Client>| {
                    let wire = serde_json::to_value(&req).expect("serializes");
                    let value = wire["value"].as_str().unwrap_or_default().to_string();
                    set.lock().unwrap().push(value.clone());
                    match takes(value) {
                        Ok(model) => responder.respond(SetSessionConfigOptionResponse::new(
                            options(&model, offered),
                        )),
                        Err(refused) => responder.respond_with_error(refused),
                    }
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });
    let state = Arc::clone(state);
    let preferred: BTreeMap<String, String> = saved
        .map(|model| ("model".to_string(), model.to_string()))
        .into_iter()
        .collect();
    let ended = Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let initial = options(reported, opened);
            let response =
                NewSessionResponse::new(SessionId::new("s1")).config_options(initial.clone());
            let session = AgentSession::attach(&cx, response)?;
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &state,
                &EventEmitter::Noop,
                AgentType::OpenCode,
                None,
                None,
                None,
                &preferred,
                initial,
            )
            .await
        })
        .await;
    agent.abort();
    let received = received.lock().unwrap().clone();
    (received, ended.map_err(connection_failure))
}

/// OpenCode reports the default model for a session nothing was set on, and
/// then runs the turn on another one. So a saved model is set also when it is
/// the one reported.
#[tokio::test]
async fn opencode_is_told_the_saved_model_even_when_it_reports_it() {
    const OFFERED: &[&str] = &["alpha/m1", "beta/m1"];
    let state = launched_with(&BTreeMap::new());
    let (set, ended) =
        establish_on_model(&state, "alpha/m1", OFFERED, Some("alpha/m1"), Ok).await;
    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(set, ["alpha/m1"]);

    // Nothing saved is nothing to set, and a model that is gone isn't sent.
    for saved in [None, Some("gone/m1")] {
        let state = launched_with(&BTreeMap::new());
        let (set, ended) = establish_on_model(&state, "alpha/m1", OFFERED, saved, Ok).await;
        assert!(ended.is_ok(), "{ended:?}");
        assert!(set.is_empty(), "{saved:?}: {set:?}");
    }
}

#[tokio::test]
async fn a_session_of_one_provider_opens_on_a_model_of_that_provider() {
    let mut env = BTreeMap::new();
    limit_env(&mut env, OnlyProvider::BuiltIn("beta"), Some("m2"));
    for (saved, expected) in [
        (None, "beta/m2"),
        (Some("beta/m1"), "beta/m1"),
        (Some("alpha/m1"), "beta/m1"),
        (Some("alpha/m9"), "beta/m2"),
    ] {
        let state = launched_with(&env);
        let (set, ended) =
            establish_on_model(&state, "beta/m2", &["beta/m1", "beta/m2"], saved, Ok).await;
        assert!(ended.is_ok(), "{ended:?}");
        assert_eq!(set, [expected], "{saved:?}");
    }
}

/// The user's own `enabled_providers` outranks what the launch passes: only
/// another provider is there. The connection ends before anything is sent.
#[tokio::test]
async fn a_session_on_another_provider_than_the_source_s_ends() {
    let mut env = BTreeMap::new();
    limit_env(&mut env, OnlyProvider::BuiltIn("beta"), Some("m2"));
    let state = launched_with(&env);
    let (set, ended) =
        establish_on_model(&state, "alpha/m1", &["alpha/m1"], Some("alpha/m1"), Ok).await;
    let error = ended.expect_err("nothing of the source is there");
    assert_eq!(error.code(), Some("source_not_in_effect"));
    assert!(error.to_string().starts_with("OpenCode offers no model of beta"), "{error}");
    // It was asked for them, in case it was only not ready yet.
    assert!(set.iter().all(|model| model.starts_with("beta/")), "{set:?}");
    assert!(state.read().await.config_options.is_none(), "no selectors to pick from");
}

/// A cold start answers with the models OpenCode brings itself, before it read
/// the providers it was given.
#[tokio::test]
async fn a_session_that_opened_too_early_is_asked_again() {
    const EARLY: &[&str] = &["opencode/free", "opencode/other"];
    const THERE: &[&str] = &["beta/m1", "beta/m2"];
    let mut env = BTreeMap::new();
    limit_env(&mut env, OnlyProvider::BuiltIn("beta"), Some("m2"));
    let state = launched_with(&env);
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let takes = move |model: String| {
        let nth = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if nth < 3 {
            return Err(agent_client_protocol::Error::invalid_params());
        }
        Ok(model)
    };
    let (set, ended) =
        establish_on_models(&state, "beta/m2", (EARLY, THERE), Some("alpha/m1"), takes).await;
    assert!(ended.is_ok(), "{ended:?}");
    // The default, then the saved one by its name, over and over; once they
    // are there the session opens on the saved one.
    assert_eq!(set, ["beta/m2", "beta/m1", "beta/m2", "beta/m1", "beta/m1"]);
}

/// A session that is reopened has a model: asking for the source's default
/// doesn't move it there.
#[tokio::test]
async fn a_session_reopened_too_early_stays_on_its_model() {
    const EARLY: &[&str] = &["opencode/free"];
    const THERE: &[&str] = &["beta/m1", "beta/m2", "beta/m3"];
    let mut env = BTreeMap::new();
    limit_env(&mut env, OnlyProvider::BuiltIn("beta"), Some("m2"));
    for (saved, expected) in [(None, "beta/m3"), (Some("beta/m1"), "beta/m1")] {
        let state = launched_with(&env);
        state.write().await.opencode_limit = Limit::of(&env, true);
        let (set, ended) =
            establish_on_models(&state, "beta/m3", (EARLY, THERE), saved, Ok).await;
        assert!(ended.is_ok(), "{ended:?}");
        assert_eq!(set, ["beta/m2", expected], "{saved:?}");
    }
}

/// A model of the source's provider is reported, but OpenCode refused the set
/// or answered with another model: the next turn could run elsewhere.
#[tokio::test]
async fn a_source_s_session_ends_when_its_model_is_not_confirmed() {
    const OFFERED: &[&str] = &["beta/m1", "beta/m2"];
    let refuses: TakesModel = |_| Err(agent_client_protocol::util::internal_error("locked"));
    let stays: TakesModel = |_| Ok("beta/m1".to_string());
    let mut env = BTreeMap::new();
    limit_env(&mut env, OnlyProvider::BuiltIn("beta"), Some("m2"));
    for takes in [refuses, stays] {
        let state = launched_with(&env);
        let (set, ended) = establish_on_model(&state, "beta/m2", OFFERED, None, takes).await;
        assert_eq!(set, ["beta/m2"]);
        let error = ended.expect_err("the model isn't confirmed");
        assert_eq!(error.code(), Some("source_not_in_effect"));
        assert!(error.to_string().contains("didn't confirm the model"), "{error}");
        assert!(state.read().await.config_options.is_none(), "no selectors to pick from");
    }

    // OpenCode's own settings name no provider to keep to: the session opens.
    let own = launched_with(&BTreeMap::new());
    let (set, ended) =
        establish_on_model(&own, "beta/m2", OFFERED, Some("beta/m2"), refuses).await;
    assert_eq!(set, ["beta/m2"]);
    assert!(ended.is_ok(), "{ended:?}");
}

/// The same when OpenCode has nothing at all to offer and opens no session;
/// a launch without a limit keeps OpenCode's own words.
#[tokio::test]
async fn a_source_without_any_model_is_named_when_no_session_opens() {
    let refused = || agent_client_protocol::util::internal_error("No models are available");
    let mut env = BTreeMap::new();
    let own = launched_with(&env);
    let error = tag_source_not_in_effect(refused(), AgentType::OpenCode, &own).await;
    assert_eq!(connection_failure(error).code(), None);

    limit_env(&mut env, OnlyProvider::BuiltIn("beta"), None);
    let limited = launched_with(&env);
    let error = tag_source_not_in_effect(refused(), AgentType::OpenCode, &limited).await;
    assert!(source_not_in_effect_message(&error).is_some());
    assert_eq!(connection_failure(error).code(), Some("source_not_in_effect"));
}

/// OpenCode refuses a prompt while the stopped one is not answered yet, so a
/// message sent right after a Stop goes out once it is.
#[tokio::test]
async fn a_prompt_right_after_a_stop_waits_for_the_stopped_one_s_answer() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut lp = CustomLoop::start_for(
            AgentType::OpenCode,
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
        lp.state.write().await.turn_in_flight = true;
        lp.cmd_tx.send(prompt_command("two")).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        lp.agent_sends(vec![grok_barrier()]);
        let read = lp.until_barrier().await;
        assert!(!lp.seen[stopped..read].iter().any(|e| matches!(
            e,
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Prompting
            }
        )));

        lp.respond.notify_one();
        lp.until_text("second").await;
        lp.close_turn().await;
        assert!(matches!(
            lp.seen.last(),
            Some(AcpEvent::TurnComplete { stop_reason, .. }) if stop_reason == "end_turn"
        ));
        lp.shutdown().await;
    })
    .await;
}
