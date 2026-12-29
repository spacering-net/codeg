//! Tests of the Grok dialect's hooks, on plain frames and fixture homes.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::RwLock;

use super::memory::{track_grok_spawn_call, GrokMemory};
use super::usage::{
    grok_current_model_context_window, grok_offline_context_window, grok_window_change_usage,
    GrokUsage,
};
use super::*;
use crate::acp::dialect::{dialect_for, ToolFrame};
use crate::acp::session_state::SessionState;

fn frame<'a>(method: &'a str, params: &'a Value) -> RawFrame<'a> {
    RawFrame { method, params }
}

fn ext_update(update: Value) -> Value {
    json!({ "sessionId": "sess-1", "update": update })
}

fn grok_state() -> SharedState {
    Arc::new(RwLock::new(SessionState::new(
        "conn-grok".to_string(),
        AgentType::Grok,
        None,
        "win".to_string(),
        None,
    )))
}

#[test]
fn grok_is_the_dialect_of_the_built_in() {
    assert_eq!(
        dialect_for(AgentType::Grok).name(),
        std::any::type_name::<Grok>()
    );
}

// -- launch ------------------------------------------------------------------

fn launch<'a>(
    agent: AgentType,
    channel: LaunchChannel,
    knob_env: &'a BTreeMap<String, String>,
) -> Launch<'a> {
    Launch {
        agent,
        family: AgentType::Grok,
        channel,
        knob_env,
        runtime_env: knob_env,
        cwd: Path::new("/nonexistent"),
    }
}

/// A custom agent reads the permission mode from the `GROK_HOME` it launches
/// with (a fixture here), and a recipe's own root flag is never repeated.
#[test]
fn grok_root_args_add_what_the_recipe_lacks() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "[ui]\npermission_mode = \"dontAsk\"\n",
    )
    .unwrap();
    let knobs = BTreeMap::from([(
        "GROK_HOME".to_string(),
        home.path().to_string_lossy().into_owned(),
    )]);
    let custom = launch(AgentType::Custom("my-grok"), LaunchChannel::Npx, &knobs);
    assert_eq!(
        Grok.launch_root_args(&custom, &["agent", "stdio"]),
        Some(vec![
            "--no-auto-update".to_string(),
            "--permission-mode".to_string(),
            "dontAsk".to_string(),
        ])
    );
    assert_eq!(
        Grok.launch_root_args(
            &custom,
            &["--no-auto-update", "--permission-mode=plan", "agent", "stdio"]
        ),
        Some(Vec::new())
    );

    // A home with no config: the update flag only.
    let empty = tempfile::tempdir().unwrap();
    let bare = BTreeMap::from([(
        "GROK_HOME".to_string(),
        empty.path().to_string_lossy().into_owned(),
    )]);
    let custom = launch(AgentType::Custom("my-grok"), LaunchChannel::Npx, &bare);
    assert_eq!(
        Grok.launch_root_args(&custom, &["agent", "stdio"]),
        Some(vec!["--no-auto-update".to_string()])
    );
}

/// On a model provider the process runs in the view, and what the view is made
/// of stays with codeg.
#[test]
fn a_launch_on_a_provider_runs_in_its_view() {
    let vars = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
        pairs.iter().map(owned).collect()
    };
    let there = [
        ("CODEG_GROK_0123456789_KEY", "sk"),
        ("CODEG_LAUNCH_HOME_VIEW", "/data/view"),
        ("CODEG_LAUNCH_HOME_VIEW_ADDS", "[model.m1]"),
        ("GROK_HOME", "/home/me/.grok"),
    ];
    let runtime: BTreeMap<String, String> = vars(&there).into_iter().collect();
    let mut env = vars(&there);
    assert!(Grok.launch_env(
        &launch(AgentType::Grok, LaunchChannel::Binary, &runtime),
        &mut env
    ));
    assert_eq!(env, vars(&[("CODEG_GROK_0123456789_KEY", "sk"), ("GROK_HOME", "/data/view")]));
}

#[test]
fn grok_env_policy_runs_on_the_channels_that_ran_it() {
    let sub = BTreeMap::from([("GROK_AUTH_MODE".to_string(), "subscription".to_string())]);
    let scrubbed = |env: &[(String, String)]| {
        env.iter()
            .any(|(k, v)| k == "XAI_API_KEY" && v.is_empty())
    };

    // A binary launch, built-in or custom.
    let mut env = Vec::new();
    assert!(Grok.launch_env(&launch(AgentType::Grok, LaunchChannel::Binary, &sub), &mut env));
    assert!(scrubbed(&env));

    // npx / uvx: only a custom agent's knob reaches the policy there.
    for channel in [LaunchChannel::Npx, LaunchChannel::Uvx] {
        let mut env = Vec::new();
        assert!(!Grok.launch_env(&launch(AgentType::Grok, channel, &sub), &mut env));
        assert!(env.is_empty());
        let mut env = Vec::new();
        assert!(Grok.launch_env(
            &launch(AgentType::Custom("my-grok"), channel, &sub),
            &mut env
        ));
        assert!(scrubbed(&env));
    }

    // A system launch never applied it.
    let mut env = Vec::new();
    assert!(!Grok.launch_env(&launch(AgentType::Grok, LaunchChannel::System, &sub), &mut env));
    assert!(env.is_empty());

    // api_key mode: handled, nothing cleared.
    let api = BTreeMap::from([("GROK_AUTH_MODE".to_string(), "api_key".to_string())]);
    let mut env = Vec::new();
    assert!(Grok.launch_env(&launch(AgentType::Grok, LaunchChannel::Binary, &api), &mut env));
    assert!(env.is_empty());
}

// -- handshake ---------------------------------------------------------------

#[test]
fn grok_advertises_images_and_keeps_the_rest() {
    let told = Grok.prompt_capabilities(PromptCapabilitiesInfo {
        image: false,
        audio: true,
        embedded_context: false,
    });
    assert!(told.image);
    assert!(told.audio);
    assert!(!told.embedded_context);
}

#[test]
fn grok_reads_its_own_mcp_config_and_its_session_meta() {
    assert!(Grok.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, AgentType::Grok, None));
    assert!(!Grok.handshake_flag(HandshakeFlag::NoWireMcp, AgentType::Grok, None));
    assert!(crate::acp::connection::agent_reads_own_mcp_config(
        AgentType::Grok
    ));
    assert!(Grok.selector_flag(SelectorFlag::ReadsSessionMeta));
    assert!(!Grok.selector_flag(SelectorFlag::CapturesLoadModels));
}

// -- tools -------------------------------------------------------------------

fn tool_frame<'a>(
    tool_call_id: &'a str,
    opening: bool,
    status: Option<&'a str>,
    raw_input: &'a mut Option<Value>,
    raw_output: &'a mut Option<Value>,
    meta: &'a mut Option<Map<String, Value>>,
) -> ToolFrame<'a> {
    ToolFrame {
        agent: AgentType::Grok,
        tool_call_id,
        opening,
        name: None,
        title: None,
        kind: None,
        status,
        content: None,
        locations: None,
        raw_input,
        raw_output,
        meta,
    }
}

fn x_ai_tool(key: &str, value: &str) -> Option<Map<String, Value>> {
    json!({ "x.ai/tool": { key: value } }).as_object().cloned()
}

#[tokio::test]
async fn grok_drops_its_ask_user_stream_by_meta_then_by_id() {
    let state = grok_state();
    let mut memory = DialectState::default();
    let (mut input, mut output) = (None, None);

    let mut meta = x_ai_tool("kind", "ask_user");
    let edit = Grok
        .tool_frame(
            tool_frame("ask-1", true, Some("pending"), &mut input, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    assert!(edit.drop);

    // A later status-only update lost the meta; the id still drops it.
    let mut bare = None;
    let edit = Grok
        .tool_frame(
            tool_frame("ask-1", false, Some("completed"), &mut input, &mut output, &mut bare),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    assert!(edit.drop);

    // Any other call goes through.
    let edit = Grok
        .tool_frame(
            tool_frame("call-2", false, Some("completed"), &mut input, &mut output, &mut bare),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    assert!(!edit.drop);
}

#[tokio::test]
async fn grok_peels_the_use_tool_envelope_into_title_and_input() {
    let state = grok_state();
    let mut memory = DialectState::default();
    let mut input = Some(json!({
        "tool_name": "codeg-mcp__delegate_to_agent",
        "tool_input": { "agent": "codex", "task": "t" }
    }));
    let (mut output, mut meta) = (None, None);
    let edit = Grok
        .tool_frame(
            tool_frame("call-1", true, Some("pending"), &mut input, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    assert_eq!(edit.title.as_deref(), Some("codeg-mcp__delegate_to_agent"));
    let shown: Value = serde_json::from_str(edit.input_text.as_deref().unwrap()).unwrap();
    assert_eq!(shown, json!({ "agent": "codex", "task": "t" }));
    // The frame itself is left as the agent sent it.
    assert!(input.as_ref().unwrap().get("tool_name").is_some());

    // A native tool's input is its own.
    let mut native = Some(json!({ "command": "ls" }));
    let edit = Grok
        .tool_frame(
            tool_frame("call-2", true, Some("pending"), &mut native, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    assert!(edit.title.is_none());
    assert!(edit.input_text.is_none());
}

/// The launch call is tracked, and a completion arriving AFTER its child
/// paired reports the background child (the ordering variant).
#[tokio::test]
async fn grok_tracks_a_spawn_and_reports_a_child_paired_before_its_completion() {
    let state = grok_state();
    state.write().await.external_id = Some("sess-1".to_string());
    let mut memory = DialectState::default();
    let mut input = Some(json!({ "description": "Look around", "subagent_type": "explore" }));
    let (mut output, mut meta) = (None, x_ai_tool("name", "spawn_subagent"));
    let edit = Grok
        .tool_frame(
            tool_frame("call-1", true, Some("pending"), &mut input, &mut output, &mut meta),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    assert!(edit.events.is_empty());
    let grok = memory.get::<GrokMemory>().unwrap();
    assert_eq!(grok.pending_spawn_ids.len(), 1);
    assert_eq!(
        grok.pending_spawn_ids[0].description.as_deref(),
        Some("Look around")
    );
    assert!(grok.progress_eligible.contains("call-1"));

    // The child pairs while the call is still running.
    let spawned = ext_update(json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-1",
        "description": "Look around",
        "subagent_type": "explore"
    }));
    let events = Grok
        .ext_notification(&frame("_x.ai/session/update", &spawned), false, &mut memory)
        .unwrap();
    assert!(events.is_empty(), "out of turn, and the call has not settled");

    // Its completion: the call settles and the child is outstanding.
    let (mut none_in, mut bare) = (None, None);
    let edit = Grok
        .tool_frame(
            tool_frame("call-1", false, Some("completed"), &mut none_in, &mut output, &mut bare),
            &state,
            &mut memory,
        )
        .unwrap()
        .await;
    match edit.events.as_slice() {
        [AcpEvent::BackgroundActivity {
            session_id,
            outstanding,
            ..
        }] => {
            assert_eq!(session_id, "sess-1");
            assert_eq!(*outstanding, 1);
        }
        other => panic!("expected one BackgroundActivity, got {other:?}"),
    }
    assert!(memory
        .get::<GrokMemory>()
        .unwrap()
        .settled_spawn_ids
        .contains("call-1"));
}

#[test]
fn grok_tool_output_prefers_content_and_reads_its_prompt_text() {
    let mut memory = DialectState::default();
    let raw = Some(json!({ "output_for_prompt": "hello\n", "exit_code": 0 }));
    assert_eq!(
        Grok.tool_output("c", Some("shown"), &raw, &mut memory),
        Some(None)
    );
    assert_eq!(
        Grok.tool_output("c", None, &raw, &mut memory),
        Some(Some("hello\n".to_string()))
    );
    assert_eq!(Grok.tool_output("c", None, &None, &mut memory), Some(None));
}

// -- ext notifications -------------------------------------------------------

#[test]
fn grok_ext_notification_takes_only_its_own_methods() {
    let mut memory = DialectState::default();
    let compact = ext_update(json!({
        "sessionUpdate": "auto_compact_completed",
        "tokens_before": 9,
        "tokens_after": 8
    }));
    assert!(Grok
        .ext_notification(&frame("session/update", &compact), true, &mut memory)
        .is_none());
    match Grok
        .ext_notification(&frame("_x.ai/session_notification", &compact), true, &mut memory)
        .as_deref()
    {
        Some([AcpEvent::ToolCall { status, .. }]) => assert_eq!(status, "completed"),
        other => panic!("expected the compaction card, got {other:?}"),
    }
    // A frame on its methods no mapper reads is still taken, emitting nothing.
    let unknown = ext_update(json!({ "sessionUpdate": "something_new" }));
    assert!(Grok
        .ext_notification(&frame("_x.ai/session/update", &unknown), true, &mut memory)
        .is_some_and(|events| events.is_empty()));
}

#[test]
fn grok_failed_compaction_comes_with_its_coded_error() {
    let mut memory = DialectState::default();
    let failed = ext_update(json!({
        "sessionUpdate": "auto_compact_failed",
        "reason": "API error (status 503)"
    }));
    match Grok
        .ext_notification(&frame("_x.ai/session_notification", &failed), true, &mut memory)
        .as_deref()
    {
        Some(
            [AcpEvent::ToolCall { status, .. }, AcpEvent::Error {
                agent_type, code, ..
            }],
        ) => {
            assert_eq!(status, "failed");
            assert_eq!(*agent_type, AgentType::Grok.to_string());
            assert_eq!(code.as_deref(), Some("compaction_failed"));
        }
        other => panic!("expected the card and its error, got {other:?}"),
    }
}

#[test]
fn grok_ext_notification_pairs_a_sub_agent_in_its_memory() {
    let mut memory = DialectState::default();
    let grok = memory.get_or_default::<GrokMemory>();
    track_grok_spawn_call(grok, true, Some("pending"), "call-1", &None);
    let spawned = ext_update(json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-1"
    }));
    match Grok
        .ext_notification(&frame("_x.ai/session/update", &spawned), true, &mut memory)
        .as_deref()
    {
        Some([AcpEvent::ToolCallUpdate { tool_call_id, .. }]) => {
            assert_eq!(tool_call_id, "call-1");
        }
        other => panic!("expected the card's session stamp, got {other:?}"),
    }
    assert_eq!(
        memory
            .get::<GrokMemory>()
            .unwrap()
            .subagent_to_call
            .get("sub-1")
            .map(String::as_str),
        Some("call-1")
    );
}

#[test]
fn grok_background_task_reads_a_workflow_frame() {
    let workflow = ext_update(json!({
        "sessionUpdate": "workflow_updated",
        "run_id": "wf_1",
        "name": "probe",
        "status": "user_paused",
        "pause_message": "waiting"
    }));
    let delta = Grok
        .background_task(&frame("_x.ai/session_notification", &workflow))
        .expect("a workflow row");
    assert_eq!(delta.task_id, "wf_1");
    assert_eq!(delta.task_type.as_deref(), Some("workflow"));
    assert_eq!(delta.state.as_deref(), Some("paused"));
    assert_eq!(delta.summary.as_deref(), Some("waiting"));
    assert!(Grok
        .background_task(&frame("session/update", &workflow))
        .is_none());
}

#[test]
fn grok_frame_flags_follow_what_its_mapper_renders() {
    let dropped = ext_update(json!({ "sessionUpdate": "image_dropped", "notes": ["gone"] }));
    let done = ext_update(json!({ "sessionUpdate": "turn_completed", "stop_reason": "end_turn" }));
    let on = |flag, params| Grok.frame_flag(flag, &frame("_x.ai/session_notification", params));
    assert!(on(FrameFlag::TurnOutput, &dropped));
    assert!(on(FrameFlag::SkippedOnReplay, &dropped));
    assert!(!on(FrameFlag::Internal, &dropped));
    assert!(!on(FrameFlag::TurnOutput, &done));
    assert!(!on(FrameFlag::SkippedOnReplay, &done));
}

// -- prompts and turns -------------------------------------------------------

#[test]
fn grok_prompt_blocks_put_each_image_on_a_readable_carriage() {
    let blocks = vec![
        PromptInputBlock::Resource {
            uri: "file:///a.png".to_string(),
            mime_type: Some("image/png".to_string()),
            text: None,
            blob: Some("iVBO".to_string()),
        },
        PromptInputBlock::Image {
            data: "PHN2Zz4=".to_string(),
            mime_type: "image/svg+xml".to_string(),
            uri: None,
        },
    ];
    assert_eq!(
        Grok.prompt_blocks(blocks),
        vec![
            PromptInputBlock::Image {
                data: "iVBO".to_string(),
                mime_type: "image/png".to_string(),
                uri: Some("file:///a.png".to_string()),
            },
            PromptInputBlock::Resource {
                uri: "clipboard://grok-image-1".to_string(),
                mime_type: Some("image/svg+xml".to_string()),
                text: None,
                blob: Some("PHN2Zz4=".to_string()),
            },
        ]
    );
}

#[test]
fn grok_turn_frame_reads_its_turn_end_and_prompt_ids() {
    let done = ext_update(json!({
        "sessionUpdate": "turn_completed",
        "prompt_id": " p1 ",
        "stop_reason": "max_tokens"
    }));
    assert_eq!(
        Grok.turn_frame(&frame("_x.ai/session_notification", &done)),
        Some(TurnFrame::Completed {
            prompt_id: Some("p1".to_string()),
            stop_reason: "max_tokens",
        })
    );
    let errored = ext_update(json!({ "sessionUpdate": "turn_completed", "stop_reason": "error" }));
    assert_eq!(
        Grok.turn_frame(&frame("_x.ai/session/update", &errored)),
        Some(TurnFrame::Completed {
            prompt_id: None,
            stop_reason: "unknown",
        })
    );

    let stamped = |kind: &str, prompt_id: Option<&str>| {
        let mut params = json!({
            "sessionId": "sess-1",
            "update": { "sessionUpdate": kind }
        });
        if let Some(id) = prompt_id {
            params["_meta"] = json!({ "promptId": id });
        }
        params
    };
    let chunk = stamped("agent_message_chunk", Some("p2"));
    assert_eq!(
        Grok.turn_frame(&frame("session/update", &chunk)),
        Some(TurnFrame::PromptId {
            prompt_id: "p2".to_string(),
            opens: true,
        })
    );
    let tool = stamped("tool_call", Some("p2"));
    assert_eq!(
        Grok.turn_frame(&frame("session/update", &tool)),
        Some(TurnFrame::PromptId {
            prompt_id: "p2".to_string(),
            opens: false,
        })
    );
    let unstamped = stamped("agent_message_chunk", None);
    assert_eq!(Grok.turn_frame(&frame("session/update", &unstamped)), None);
    let blank = stamped("agent_message_chunk", Some(""));
    assert_eq!(Grok.turn_frame(&frame("session/update", &blank)), None);
}

/// A message sent into a turn that came too late for it runs in a turn of its
/// own: the queue says so, and any of that turn's frames may open it.
#[test]
fn a_late_message_announces_the_turn_it_runs_in() {
    let queue = |running: Value, entries: Value| {
        let params = json!({
            "sessionId": "s1",
            "entries": entries,
            "runningPromptId": running,
            "runningText": "look at b.rs too",
        });
        Grok.turn_frame(&frame("_x.ai/queue/changed", &params))
    };
    for (entries, alone) in [(json!([]), true), (json!([{"id": "p2"}]), false)] {
        assert_eq!(
            queue(json!("interject-fallback-1"), entries),
            Some(TurnFrame::Announced {
                prompt_id: "interject-fallback-1".to_string(),
                message: "look at b.rs too".to_string(),
                alone,
            })
        );
    }
    assert_eq!(queue(json!("p1"), json!([])), None, "a prompt of codeg's");
    assert_eq!(queue(Value::Null, json!([])), None);

    let call = json!({
        "sessionId": "s1",
        "update": { "sessionUpdate": "tool_call" },
        "_meta": { "promptId": "interject-fallback-1" },
    });
    assert_eq!(
        Grok.turn_frame(&frame("session/update", &call)),
        Some(TurnFrame::PromptId {
            prompt_id: "interject-fallback-1".to_string(),
            opens: true,
        })
    );
}

#[test]
fn grok_turn_start_forgets_only_the_turns_own_spawn_bookkeeping() {
    let mut memory = DialectState::default();
    let grok = memory.get_or_default::<GrokMemory>();
    track_grok_spawn_call(grok, true, Some("pending"), "call-1", &None);
    grok.subagent_to_call
        .insert("sub-0".to_string(), "call-0".to_string());
    Grok.turn_started(&mut memory);
    let grok = memory.get::<GrokMemory>().unwrap();
    assert!(grok.pending_spawn_ids.is_empty());
    assert!(grok.progress_eligible.is_empty());
    assert!(grok.spawn_seen.contains("call-1"));
    assert_eq!(grok.subagent_to_call.len(), 1);
}

#[test]
fn grok_response_names_its_prompt() {
    let meta = |id: Value| json!({ "promptId": id }).as_object().cloned();
    assert_eq!(
        Grok.response_prompt_id(meta(json!(" p1 ")).as_ref()),
        Some("p1".to_string())
    );
    assert_eq!(Grok.response_prompt_id(meta(json!("  ")).as_ref()), None);
    assert_eq!(Grok.response_prompt_id(None), None);
}

// -- usage -------------------------------------------------------------------

/// Grok's cumulative token count rides the OUTER `params._meta` of ordinary
/// updates — the only live context signal it offers, and one the typed
/// pipeline drops. The peek must read it there, hold its fire while the
/// number repeats, and re-key it when the window moves.
#[tokio::test]
async fn grok_live_usage_reads_the_outer_meta_and_dedupes() {
    let update = |meta: Value| {
        json!({
            "sessionId": "s",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "hi"}
            },
            "_meta": meta,
        })
    };
    let streaming = update(json!({"totalTokens": 4200, "agentTimestampMs": 3}));
    let streaming = frame("session/update", &streaming);

    // On screen after `last`, on a turn whose model has `window`.
    let step = |window: Option<u64>, last: Option<(u64, u64)>, frame: &RawFrame<'_>| {
        let mut usage = GrokUsage::default();
        if let Some((used, size)) = last {
            usage.turn_started(Some(size));
            let shown = update(json!({ "totalTokens": used }));
            assert_eq!(
                usage.step(&RawFrame { method: "session/update", params: &shown }),
                last
            );
        }
        let moved = usage.turn_started(window);
        (moved, usage.step(frame))
    };
    assert_eq!(
        step(Some(500_000), None, &streaming),
        (None, Some((4200, 500_000)))
    );
    // Same count again → nothing to say (the field rides nearly every chunk).
    assert_eq!(
        step(Some(500_000), Some((4200, 500_000)), &streaming),
        (None, None)
    );
    // A different prior value is a real step → emit.
    assert_eq!(
        step(Some(500_000), Some((3000, 500_000)), &streaming),
        (None, Some((4200, 500_000)))
    );
    // A NEW window (the user switched model between turns) is reported as the
    // turn starts, once, or the ring would keep dividing by the old model's.
    assert_eq!(
        step(Some(256_000), Some((4200, 500_000)), &streaming),
        (Some((4200, 256_000)), None)
    );
    // No resolvable window → still report the count, with the frontend's
    // "unknown window" sentinel as the size, so the ring falls back to the
    // parsed session stats instead of freezing on a previous model's window.
    assert_eq!(step(None, None, &streaming), (None, Some((4200, 0))));
    // `_meta` without the count, and a zero count, are both "no data".
    for meta in [json!({"agentTimestampMs": 3}), json!({"totalTokens": 0})] {
        let silent = update(meta);
        assert_eq!(
            step(Some(500_000), None, &frame("session/update", &silent)),
            (None, None)
        );
    }

    // Through the hooks, on the connection's memory: a turn on a model nothing
    // sizes, then the count as it streams. Only Grok's dialect reads it; other
    // agents have a real `usage_update`.
    let state = grok_state();
    let mut memory = DialectState::default();
    let moved = Grok
        .turn_window_usage(&state, &mut memory)
        .expect("Grok sizes the ring")
        .await;
    assert_eq!(moved, None);
    assert_eq!(Grok.live_usage(&streaming, &mut memory), Some((4200, 0)));
    assert_eq!(Grok.live_usage(&streaming, &mut memory), None);
    let claude = dialect_for(AgentType::ClaudeCode);
    let mut memory = DialectState::default();
    assert_eq!(claude.live_usage(&streaming, &mut memory), None);
    assert!(claude.turn_window_usage(&state, &mut memory).is_none());
}

/// A model switch between turns moves the denominator, and the frontend's
/// reducer drops a `used == 0` update while it holds a positive one — so the
/// previous model's window has to be re-keyed at turn start, not cleared.
#[test]
fn grok_window_change_usage_rekeys_a_live_pair_to_the_new_window() {
    // Same window (no switch) → nothing to do.
    assert_eq!(
        grok_window_change_usage(Some(500_000), Some((4200, 500_000))),
        None
    );
    // Switched to a smaller-window model → carry the count, swap the window.
    assert_eq!(
        grok_window_change_usage(Some(256_000), Some((4200, 500_000))),
        Some((4200, 256_000))
    );
    // Nothing emitted yet → nothing to re-key (the first real count will).
    assert_eq!(grok_window_change_usage(Some(256_000), None), None);
    // Switched to a BYO model nothing can size → relinquish the denominator
    // with the "unknown window" sentinel. This is the case that would
    // otherwise strand the previous model's window forever: no later update
    // can correct it, and a zero-`used` clear would be dropped by the
    // frontend reducer.
    assert_eq!(
        grok_window_change_usage(None, Some((4200, 500_000))),
        Some((4200, 0))
    );
    // …and once relinquished, it stays relinquished (no event storm).
    assert_eq!(grok_window_change_usage(None, Some((4200, 0))), None);
    // Switching BACK to a sized model re-keys off the sentinel.
    assert_eq!(
        grok_window_change_usage(Some(500_000), Some((4200, 0))),
        Some((4200, 500_000))
    );
}

/// The offline half of the live resolver: Grok's own on-disk catalog, then
/// the id heuristic. A BYO endpoint is keyed by whatever id the user typed,
/// so this genuinely can come back empty — `grok_window_change_usage` is
/// what keeps that from stranding a stale window.
#[test]
fn grok_offline_context_window_falls_through_catalog_then_heuristic() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        home.path().join("models_cache.json"),
        r#"{"models":{"grok-4.5":{"info":{"context_window":500000}},
                          "deepseek-chat":{"info":{"context_window":131072}}}}"#,
    )
    .expect("write catalog");
    std::fs::write(
        home.path().join("config.toml"),
        "[model.\"my-byo\"]\nmodel = \"my-byo\"\ncontext_window = 64000\n",
    )
    .expect("write config");

    // Catalog wins, including for a non-`grok` id.
    assert_eq!(
        grok_offline_context_window("deepseek-chat", home.path()),
        Some(131_072)
    );
    // BYO block in config.toml is the second source.
    assert_eq!(
        grok_offline_context_window("my-byo", home.path()),
        Some(64_000)
    );
    // Neither file names it, but the id is Grok-shaped → heuristic answers.
    assert_eq!(
        grok_offline_context_window("grok-9-unreleased", home.path()),
        Some(256_000)
    );
    // Neither file names it AND the id belongs to no known family — the BYO
    // case Codex flagged. `None` here is load-bearing, not a gap.
    assert_eq!(
        grok_offline_context_window("some-local-llama", home.path()),
        None
    );
}

#[tokio::test]
async fn grok_turn_context_window_is_what_grok_reported_for_the_model() {
    let state = grok_state();
    // No model selector: nothing to size.
    assert_eq!(grok_current_model_context_window(&state).await, None);

    {
        let mut st = state.write().await;
        st.config_options = Some(vec![crate::acp::types::SessionConfigOptionInfo {
            id: "model".to_string(),
            name: "Model".to_string(),
            description: None,
            category: None,
            kind: crate::acp::types::SessionConfigKindInfo::Select(
                crate::acp::types::SessionConfigSelectInfo {
                    current_value: "grok-x".to_string(),
                    options: Vec::new(),
                    groups: Vec::new(),
                },
            ),
            recommended_value: None,
        }]);
        st.grok_model_specs = Some(std::collections::HashMap::from([(
            "grok-x".to_string(),
            crate::acp::types::GrokModelSpec {
                context_window: Some(256_000),
                ..Default::default()
            },
        )]));
    }
    assert_eq!(grok_current_model_context_window(&state).await, Some(256_000));
    // The turn that starts on it moves the ring it left on another window.
    let mut memory = DialectState::default();
    let usage = &mut memory.get_or_default::<GrokMemory>().usage;
    usage.turn_started(Some(500_000));
    let shown = json!({"_meta": {"totalTokens": 4200}});
    assert_eq!(
        usage.step(&frame("session/update", &shown)),
        Some((4200, 500_000))
    );
    let moved = Grok
        .turn_window_usage(&state, &mut memory)
        .expect("Grok sizes the ring")
        .await;
    assert_eq!(moved, Some((4200, 256_000)));
}
