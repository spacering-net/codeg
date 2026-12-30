//! The Antigravity dialect's hooks, on plain data. The launch helpers' own
//! tests and the end-to-end frame tests stay in `acp::connection::tests`
//! (`antigravity`, `kiro_ext_tests`, `launch`), which now reach them through
//! the dialect.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::RwLock;

use super::launch::{
    ANTIGRAVITY_AUTH_METHOD_ENV, ANTIGRAVITY_SANDBOX_ENV, ANTIGRAVITY_SKIP_PERMISSIONS_ENV,
};
use super::tools::{
    antigravity_child_conversation, antigravity_clean_live_output,
    antigravity_native_tool_title, fold_antigravity_mcp_raw_input, AntigravityMemory,
};
use super::*;

const CUSTOM: AgentType = AgentType::Custom("agy-b");

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

fn launching<'a>(
    agent: AgentType,
    channel: LaunchChannel,
    knob_env: &'a BTreeMap<String, String>,
    runtime_env: &'a BTreeMap<String, String>,
) -> Launch<'a> {
    Launch {
        agent,
        family: AgentType::Antigravity,
        channel,
        knob_env,
        runtime_env,
        cwd: Path::new("/work/project"),
    }
}

fn spawning<'a>(
    agent: AgentType,
    vars: &'a BTreeMap<String, String>,
    session_id: Option<&'a str>,
) -> Spawn<'a> {
    Spawn {
        agent,
        family: AgentType::Antigravity,
        knob_env: vars,
        runtime_env: vars,
        cwd: Path::new("/work/project"),
        session_id,
    }
}

fn session(agent: AgentType) -> SessionState {
    SessionState::new("conn-agy".to_string(), agent, None, "win".to_string(), None)
}

/// #1629: only a session without any model is asked for the saved one; a
/// custom agent's may go on without.
#[test]
fn a_session_without_a_model_is_asked_for_the_saved_one() {
    let state = session(AgentType::Antigravity);
    let options = |id: &str| -> Vec<SessionConfigOptionInfo> {
        serde_json::from_value(json!([{
            "id": id,
            "name": id,
            "kind": {
                "type": "select",
                "current_value": "a",
                "options": [{"value": "a", "name": "A"}],
                "groups": [],
            },
        }]))
        .expect("parses")
    };
    let saved = env(&[("model", "gemini-4-neon"), ("thought_level", "medium")]);
    for none in [Vec::new(), options("mode")] {
        assert_eq!(Antigravity.models_to_ask_for(&state, &saved, &none), ["gemini-4-neon"]);
        assert!(Antigravity.models_to_ask_for(&state, &env(&[]), &none).is_empty());
    }
    assert!(Antigravity.models_to_ask_for(&state, &saved, &options("model")).is_empty());
    assert!(Antigravity.needs_a_model(AgentType::Antigravity));
    assert!(!Antigravity.needs_a_model(CUSTOM));
}

/// The value the child would see for `key` (the last entry wins).
fn value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[test]
fn launch_knobs_name_the_tree_a_custom_launch_opens() {
    let mut knobs = env(&[("GEMINI_HOME", "/from/env")]);
    assert!(Antigravity.launch_knobs(&["acp", "--gemini-dir", "/srv/agy-b"], &mut knobs));
    assert_eq!(knobs["GEMINI_HOME"], "/srv/agy-b", "the recipe's pin wins");

    let mut knobs = env(&[("GEMINI_HOME", "/from/env")]);
    assert!(Antigravity.launch_knobs(&["acp", "--gemini-dir=/srv/b"], &mut knobs));
    assert_eq!(knobs["GEMINI_HOME"], "/srv/b");

    let mut knobs = env(&[("GEMINI_HOME", "/from/env")]);
    assert!(Antigravity.launch_knobs(&["acp"], &mut knobs));
    assert_eq!(knobs["GEMINI_HOME"], "/from/env", "else the env's");

    let mut knobs = BTreeMap::new();
    assert!(Antigravity.launch_knobs(&["acp"], &mut knobs));
    assert_eq!(
        knobs.get("GEMINI_HOME").map(String::as_str),
        Some(""),
        "never codeg's own inherited tree"
    );
}

#[test]
fn launch_args_carry_the_panel_knobs_on_every_channel() {
    let row = env(&[
        (ANTIGRAVITY_SKIP_PERMISSIONS_ENV, "1"),
        ("GEMINI_HOME", "/custom/gemini"),
    ]);
    for channel in [
        LaunchChannel::Npx,
        LaunchChannel::Binary,
        LaunchChannel::Uvx,
        LaunchChannel::System,
    ] {
        let mut args = vec!["acp".to_string()];
        assert!(Antigravity.launch_args(
            &launching(AgentType::Antigravity, channel, &row, &row),
            &mut args
        ));
        assert_eq!(
            args,
            [
                "acp",
                "--dangerously-skip-permissions",
                "--gemini-dir",
                "/custom/gemini"
            ],
            "{channel:?}"
        );
    }

    // A custom agent reads its knob view, and its recipe's own flags stay.
    let knobs = env(&[(ANTIGRAVITY_SANDBOX_ENV, "1")]);
    let row = BTreeMap::new();
    let mut args: Vec<String> = ["acp", "--gemini-dir", "/srv/b"]
        .iter()
        .map(|a| (*a).to_string())
        .collect();
    assert!(Antigravity.launch_args(
        &launching(CUSTOM, LaunchChannel::Binary, &knobs, &row),
        &mut args
    ));
    assert_eq!(args, ["acp", "--gemini-dir", "/srv/b", "--sandbox"]);
}

#[test]
fn launch_env_runs_the_credential_policy_where_it_always_ran() {
    let row = env(&[
        (ANTIGRAVITY_AUTH_METHOD_ENV, "gemini-api-key"),
        ("GEMINI_API_KEY", "key"),
    ]);
    let inherited = || {
        vec![
            ("GEMINI_HOME".to_string(), "/inherited".to_string()),
            ("GOOGLE_API_KEY".to_string(), "leaked".to_string()),
            ("GEMINI_API_KEY".to_string(), "key".to_string()),
        ]
    };
    let applied = |merged: &[(String, String)]| {
        value(merged, "GEMINI_HOME") == Some("")
            && value(merged, "GOOGLE_API_KEY") == Some("")
            && value(merged, "GEMINI_API_KEY") == Some("key")
    };

    // The managed copy and a system install, built-in or custom.
    for channel in [LaunchChannel::Binary, LaunchChannel::System] {
        for agent in [AgentType::Antigravity, CUSTOM] {
            let mut merged = inherited();
            assert!(Antigravity.launch_env(&launching(agent, channel, &row, &row), &mut merged));
            assert!(applied(&merged), "{channel:?} {agent:?}: {merged:?}");
        }
    }
    // npx / uvx: a custom agent only.
    for channel in [LaunchChannel::Npx, LaunchChannel::Uvx] {
        let mut merged = inherited();
        assert!(!Antigravity.launch_env(
            &launching(AgentType::Antigravity, channel, &row, &row),
            &mut merged
        ));
        assert_eq!(merged, inherited(), "{channel:?}");
        let mut merged = inherited();
        assert!(Antigravity.launch_env(&launching(CUSTOM, channel, &row, &row), &mut merged));
        assert!(applied(&merged), "{channel:?}: {merged:?}");
    }
}

#[test]
fn seeding_reads_the_sign_in_and_only_the_built_ins_store() {
    let home = tempfile::tempdir().unwrap();
    let gemini = home.path().join("gemini");
    let row = env(&[
        ("GEMINI_HOME", gemini.to_str().unwrap()),
        (ANTIGRAVITY_AUTH_METHOD_ENV, "gemini-api-key"),
        ("GEMINI_API_KEY", "key"),
    ]);

    let mut state = session(AgentType::Antigravity);
    assert!(Antigravity.seed_session_state(
        &spawning(AgentType::Antigravity, &row, None),
        &mut state
    ));
    assert_eq!(state.antigravity_auth_method, Some("gemini-api-key"));
    assert_eq!(
        state.antigravity_sessions_dir,
        Some(
            crate::parsers::antigravity::resolve_antigravity_sessions_dir_for_env(
                &crate::parsers::AgentEnv::from_overrides(row.clone()),
            )
        )
    );

    let mut state = session(CUSTOM);
    assert!(Antigravity.seed_session_state(&spawning(CUSTOM, &row, None), &mut state));
    assert_eq!(state.antigravity_auth_method, Some("gemini-api-key"));
    assert_eq!(state.antigravity_sessions_dir, None, "a custom agent's history is codeg's");

    // No method recorded: nothing to send.
    let bare = env(&[("GEMINI_HOME", gemini.to_str().unwrap())]);
    let mut state = session(AgentType::Antigravity);
    assert!(Antigravity.seed_session_state(
        &spawning(AgentType::Antigravity, &bare, None),
        &mut state
    ));
    assert_eq!(state.antigravity_auth_method, None);
}

#[tokio::test]
async fn only_the_built_in_migrates_a_legacy_session_before_launch() {
    use crate::parsers::antigravity::{ACP_SUBDIR, CLI_SUBDIR, SESSIONS_DIR_NAME};
    let home = tempfile::tempdir().unwrap();
    let row = env(&[("GEMINI_HOME", home.path().to_str().unwrap())]);
    // A session the standalone `agy_acp_server` wrote, in its own tree.
    let legacy = home.path().join(ACP_SUBDIR).join(SESSIONS_DIR_NAME);
    std::fs::create_dir_all(&legacy).unwrap();
    crate::parsers::antigravity::write_test_compaction_round(&legacy, "s1", 1_700_000_000);
    let migrated = home
        .path()
        .join(CLI_SUBDIR)
        .join(SESSIONS_DIR_NAME)
        .join("s1.db");

    assert!(Antigravity
        .before_spawn(&spawning(CUSTOM, &row, Some("s1")))
        .is_none());
    assert!(!migrated.exists(), "a custom agent's tree is left alone");

    // A new session has nothing to migrate.
    let fresh = spawning(AgentType::Antigravity, &row, None);
    Antigravity
        .before_spawn(&fresh)
        .expect("the built-in prepares its store")
        .await;
    assert!(!migrated.exists());

    let reopened = spawning(AgentType::Antigravity, &row, Some("s1"));
    Antigravity
        .before_spawn(&reopened)
        .expect("the built-in prepares its store")
        .await;
    assert!(
        std::fs::metadata(&migrated).is_ok_and(|meta| meta.len() > 0),
        "the reopened session is in the CLI's tree"
    );
}

#[test]
fn the_handshake_signs_in_with_the_advertised_method_it_was_seeded_with() {
    let mut state = session(AgentType::Antigravity);
    assert_eq!(Antigravity.handshake_auth(&state, &["oauth-personal"]), None);

    state.antigravity_auth_method = Some("oauth-personal");
    assert_eq!(
        Antigravity.handshake_auth(&state, &["gemini-api-key", "oauth-personal"]),
        Some(HandshakeAuth {
            method_id: "oauth-personal".to_string(),
            timeout: Duration::from_secs(crate::acp::antigravity_login::LOGIN_EXPIRES_SECS),
            required: true,
        }),
        "Google sign-in may run the browser flow, and must not fall through"
    );
    assert_eq!(
        Antigravity.handshake_auth(&state, &["gemini-api-key"]),
        None,
        "a method the agent did not offer is not sent"
    );

    state.antigravity_auth_method = Some("gemini-api-key");
    assert_eq!(
        Antigravity.handshake_auth(&state, &["oauth-personal", "gemini-api-key"]),
        Some(HandshakeAuth {
            method_id: "gemini-api-key".to_string(),
            timeout: ANTIGRAVITY_HANDSHAKE_AUTH_TIMEOUT,
            required: false,
        })
    );
}

#[test]
fn the_flags_are_the_clis() {
    for agent in [AgentType::Antigravity, CUSTOM] {
        assert!(Antigravity.handshake_flag(
            HandshakeFlag::BridgesInteractionQuestions,
            agent,
            None
        ));
        assert!(Antigravity.handshake_flag(HandshakeFlag::EagerCodegMcp, agent, None));
        for flag in [
            HandshakeFlag::SkipCancelsTurn,
            HandshakeFlag::KeepsTaskStore,
            HandshakeFlag::NoGoalControls,
            HandshakeFlag::NoWireMcp,
        ] {
            assert!(!Antigravity.handshake_flag(flag, agent, None), "{flag:?}");
        }
    }
    // codeg manages the built-in's MCP file, not a custom agent's tree.
    assert!(Antigravity.handshake_flag(
        HandshakeFlag::ReadsOwnMcpConfig,
        AgentType::Antigravity,
        None
    ));
    assert!(!Antigravity.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, CUSTOM, None));

    assert!(Antigravity.selector_flag(SelectorFlag::ModelListOffersValues));
    assert!(!Antigravity.selector_flag(SelectorFlag::CapturesLoadModels));
    assert!(Antigravity.turn_flag(TurnFlag::KeepsReplyTail));
    assert!(Antigravity.turn_flag(TurnFlag::ReadsTurnFailure));
    for flag in [
        TurnFlag::JournalsTurnTimings,
        TurnFlag::ResendsWhenBusy,
        TurnFlag::StopLeavesTail,
        TurnFlag::HoldsCancel,
    ] {
        assert!(!Antigravity.turn_flag(flag), "{flag:?}");
    }
    assert_eq!(
        Antigravity.codeg_tool_spelling(),
        Some(CodegToolSpelling {
            joined_prefixes: &["codeg-mcp_", "mcp_codeg-mcp_"],
            title_prefix: Some("run "),
        })
    );
}

#[tokio::test]
async fn a_quiet_compacted_turn_reads_as_the_compaction_card() {
    const SESSION: &str = "7f1c2a10-6a9e-4c1b-9d55-0b9e3f4d2c11";
    let dir = tempfile::tempdir().unwrap();
    let state: SharedState = Arc::new(RwLock::new(session(AgentType::Antigravity)));
    let started_at_ms = 1_700_000_000_000;
    // No store (a custom agent): no card.
    assert!(Antigravity
        .quiet_turn_card(&state, SESSION, started_at_ms)
        .expect("the dialect reads its store")
        .await
        .is_none());

    state.write().await.antigravity_sessions_dir = Some(dir.path().to_path_buf());
    crate::parsers::antigravity::write_test_compaction_round(dir.path(), SESSION, 1_700_000_000);
    let card = Antigravity
        .quiet_turn_card(&state, SESSION, started_at_ms)
        .expect("the dialect reads its store")
        .await
        .expect("the turn compacted");
    match card {
        AcpEvent::ToolCall { tool_call_id, .. } => {
            assert_eq!(tool_call_id, format!("antigravity:{SESSION}:1:compaction"));
        }
        other => panic!("expected a compaction card, got {other:?}"),
    }
}

#[test]
fn antigravity_native_titles_only_replace_the_run_sentence() {
    let title = |name: Option<&str>, title: &str| antigravity_native_tool_title(name, Some(title));
    assert_eq!(
        title(Some("update_steps"), "Run update_steps").as_deref(),
        Some("update_steps")
    );
    assert_eq!(title(None, "Run send_message").as_deref(), Some("send_message"));
    assert_eq!(
        title(Some("invoke_subagent"), "Run invoke_subagent").as_deref(),
        Some("agent")
    );
    assert_eq!(title(Some("run_command"), "ls -la"), None, "agy's own title stays");
    assert_eq!(title(None, "Run the tests now"), None, "a sentence is not a name");
    // Another agent's frames never reach these rules: its dialect takes none.
    let state: SharedState = Arc::new(RwLock::new(session(AgentType::Gemini)));
    let mut memory = DialectState::default();
    let (mut raw_input, mut raw_output, mut meta) = (None, None, None);
    let gemini_frame = ToolFrame {
        agent: AgentType::Gemini,
        tool_call_id: "call_1",
        opening: true,
        name: Some("update_steps"),
        title: Some("Run update_steps"),
        kind: Some("other"),
        status: Some("inprogress"),
        content: None,
        locations: None,
        raw_input: &mut raw_input,
        raw_output: &mut raw_output,
        meta: &mut meta,
    };
    assert!(crate::acp::dialect::dialect_for(AgentType::Gemini)
        .tool_frame(gemini_frame, &state, &mut memory)
        .is_none());
    assert_eq!(
        antigravity_child_conversation("d7ec694e-3ab4-4496-865b-a202a88d0eac:call_1"),
        Some("d7ec694e-3ab4-4496-865b-a202a88d0eac")
    );
    assert_eq!(antigravity_child_conversation("call_1"), None);
    assert_eq!(antigravity_child_conversation("a:b"), None);
    assert_eq!(
        antigravity_child_conversation("abcdefghijabcdefghijabcdefghijabcdef:call_1"),
        None,
        "a 36-character prefix that is not a UUID"
    );
}

#[test]
fn only_an_exact_flattened_mcp_copy_is_folded() {
    let meta = |prompt: Option<&str>| {
        let mut meta = serde_json::Map::new();
        meta.insert("is_mcp_tool_call".to_string(), json!(true));
        if let Some(prompt) = prompt {
            meta.insert("prompt".to_string(), json!(prompt));
        }
        meta
    };
    let flat = json!({"tabId": "t1", "arguments": {"tabId": "t1"}});
    assert_eq!(
        fold_antigravity_mcp_raw_input(Some(&meta(Some(" Open it "))), Some(&flat)),
        Some(json!({"arguments": {"tabId": "t1"}, "prompt": "Open it"}))
    );
    assert_eq!(
        fold_antigravity_mcp_raw_input(Some(&meta(None)), Some(&flat)),
        Some(json!({"arguments": {"tabId": "t1"}}))
    );
    // Not marked MCP, not an exact copy, or no input: left alone.
    assert_eq!(fold_antigravity_mcp_raw_input(None, Some(&flat)), None);
    let mut unmarked = meta(None);
    unmarked.insert("is_mcp_tool_call".to_string(), json!(false));
    assert_eq!(fold_antigravity_mcp_raw_input(Some(&unmarked), Some(&flat)), None);
    let partial = json!({"tabId": "t2", "arguments": {"tabId": "t1"}});
    assert_eq!(fold_antigravity_mcp_raw_input(Some(&meta(None)), Some(&partial)), None);
    assert_eq!(fold_antigravity_mcp_raw_input(Some(&meta(None)), None), None);
}

#[test]
fn a_command_result_loses_the_harness_preamble() {
    let mut output = Some(json!({
        "output": "Created At: 2026-11-30T10:50:19+08:00\nCompleted At: 2026-11-30T10:50:20+08:00\nCommand exited with code 0.\n\nCommand output:\nREADME.md\n",
        "exit_code": 0,
    }));
    antigravity_clean_live_output(&mut output);
    assert_eq!(output.as_ref().unwrap()["output"], "README.md\n");
    assert_eq!(output.as_ref().unwrap()["exit_code"], 0);

    let mut untouched = Some(json!({"output": 7}));
    antigravity_clean_live_output(&mut untouched);
    assert_eq!(untouched, Some(json!({"output": 7})));
    let mut none = None;
    antigravity_clean_live_output(&mut none);
    assert_eq!(none, None);
}

/// One frame through the dialect's `tool_frame`, as the connection hands it.
#[allow(clippy::too_many_arguments)]
async fn edit_frame(
    state: &SharedState,
    memory: &mut DialectState,
    tool_call_id: &str,
    opening: bool,
    name: Option<&str>,
    title: Option<&str>,
    status: Option<&str>,
    raw_input: &mut Option<serde_json::Value>,
    raw_output: &mut Option<serde_json::Value>,
    meta: &mut Option<serde_json::Map<String, serde_json::Value>>,
) -> ToolEdit {
    let frame = ToolFrame {
        agent: AgentType::Antigravity,
        tool_call_id,
        opening,
        name,
        title,
        kind: Some("other"),
        status,
        content: None,
        locations: None,
        raw_input,
        raw_output,
        meta,
    };
    Antigravity
        .tool_frame(frame, state, memory)
        .expect("the dialect edits every tool frame")
        .await
}

#[tokio::test]
async fn a_launch_takes_the_agent_card_across_its_frames() {
    const LAUNCH: &str = "call_launch";
    let state: SharedState = Arc::new(RwLock::new(session(AgentType::Antigravity)));
    let mut memory = DialectState::default();

    // The opening frame: titled by name, input in the Agent card's keys, and
    // marked as a launch before its child is known (no store here).
    let mut raw_input = Some(json!({
        "Model": "flash", "Prompt": "List the files", "Role": "File Researcher", "TypeName": "research"
    }));
    let (mut raw_output, mut meta) = (None, None);
    let edit = edit_frame(
        &state,
        &mut memory,
        LAUNCH,
        true,
        Some("invoke_subagent"),
        Some("Run invoke_subagent"),
        Some("inprogress"),
        &mut raw_input,
        &mut raw_output,
        &mut meta,
    )
    .await;
    assert_eq!(edit.title.as_deref(), Some("agent"));
    assert_eq!(
        raw_input,
        Some(json!({
            "description": "File Researcher", "prompt": "List the files",
            "subagent_type": "research", "model": "flash"
        }))
    );
    assert_eq!(
        edit.meta.get(crate::parsers::antigravity::SUBAGENT_META_KEY),
        Some(&json!({}))
    );
    assert!(edit.parent_tool_call_id.is_none() && edit.input_text.is_none());

    // Its completion names no tool: still the launch, and its empty output
    // becomes agy's launch receipt — once.
    let (mut raw_input, mut raw_output, mut meta) = (None, None, None);
    let edit = edit_frame(
        &state,
        &mut memory,
        LAUNCH,
        false,
        None,
        None,
        Some("completed"),
        &mut raw_input,
        &mut raw_output,
        &mut meta,
    )
    .await;
    assert_eq!(edit.title, None);
    assert_eq!(
        raw_output,
        Some(json!(crate::parsers::antigravity::SUBAGENT_LAUNCH_ACK))
    );
    assert!(edit
        .meta
        .contains_key(crate::parsers::antigravity::SUBAGENT_META_KEY));
    let mut again = None;
    let (mut raw_input, mut meta) = (None, None);
    edit_frame(
        &state,
        &mut memory,
        LAUNCH,
        false,
        None,
        None,
        Some("completed"),
        &mut raw_input,
        &mut again,
        &mut meta,
    )
    .await;
    assert_eq!(again, None);
    let launches = &memory.get::<AntigravityMemory>().expect("kept").launches;
    assert!(launches.contains(LAUNCH));

    // A native tool renamed by a later frame is no launch any more.
    let (mut raw_input, mut raw_output, mut meta) = (None, None, None);
    let edit = edit_frame(
        &state,
        &mut memory,
        LAUNCH,
        false,
        Some("update_steps"),
        Some("Run update_steps"),
        Some("completed"),
        &mut raw_input,
        &mut raw_output,
        &mut meta,
    )
    .await;
    assert_eq!(edit.title.as_deref(), Some("update_steps"));
    assert!(edit.meta.is_empty());
}

#[tokio::test]
async fn an_mcp_frame_shows_its_history_shaped_input() {
    let state: SharedState = Arc::new(RwLock::new(session(AgentType::Antigravity)));
    let mut memory = DialectState::default();
    let mut raw_input = Some(json!({"tabId": "t1", "arguments": {"tabId": "t1"}}));
    let mut raw_output = None;
    let mut meta = Some(
        json!({"is_mcp_tool_call": true, "prompt": "Open the page"})
            .as_object()
            .cloned()
            .unwrap(),
    );
    let edit = edit_frame(
        &state,
        &mut memory,
        "call_nav",
        true,
        None,
        Some("codeg-mcp_browser_navigate"),
        Some("inprogress"),
        &mut raw_input,
        &mut raw_output,
        &mut meta,
    )
    .await;
    assert_eq!(edit.title, None, "an MCP title is not a native name");
    let shown: serde_json::Value =
        serde_json::from_str(edit.input_text.as_deref().expect("the folded input")).unwrap();
    assert_eq!(
        shown,
        json!({"arguments": {"tabId": "t1"}, "prompt": "Open the page"})
    );
    // A sub-agent's call with no launch on record is left on the timeline.
    let (mut raw_input, mut raw_output, mut meta) = (None, None, None);
    let edit = edit_frame(
        &state,
        &mut memory,
        "d7ec694e-3ab4-4496-865b-a202a88d0eac:call_1",
        true,
        Some("run_command"),
        Some("ls -la"),
        Some("completed"),
        &mut raw_input,
        &mut raw_output,
        &mut meta,
    )
    .await;
    assert!(edit.parent_tool_call_id.is_none() && edit.meta.is_empty());
}
