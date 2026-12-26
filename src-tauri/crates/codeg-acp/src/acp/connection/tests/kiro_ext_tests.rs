//! Kiro extension notification and launch tests (the dialect's own are in
//! `acp::dialect::kiro`; the live emit path below runs through it).

use super::*;
// Antigravity's launch helpers moved into its dialect.
use crate::acp::dialect::antigravity::launch::*;

// Shape of `session/new`'s `models` from kiro-cli 2.24.1 (trimmed).
fn kiro_models() -> serde_json::Value {
    serde_json::json!({
        "currentModelId": "claude-opus-5.5",
        "availableModels": [
            {"modelId": "auto", "name": "auto", "description": "Models chosen by task"},
            {"modelId": "claude-opus-5.5", "name": "claude-opus-5.5", "description": "1M context"},
            {"modelId": "claude-sonnet-5", "name": "claude-sonnet-5"},
            {"modelId": "claude-sonnet-5", "name": "duplicate"},
            {"modelId": "", "name": "blank"}
        ]
    })
}

#[test]
fn kiro_trusts_all_tools_only_when_asked() {
    assert!(kiro_trust_all_tools_enabled(Some("1")));
    assert!(kiro_trust_all_tools_enabled(Some(" true ")));
    for value in [None, Some("0"), Some(""), Some("yes please")] {
        assert!(!kiro_trust_all_tools_enabled(value), "{value:?}");
    }
}

#[test]
fn antigravity_skips_permissions_only_when_asked() {
    assert!(antigravity_skip_permissions_enabled(Some("1")));
    assert!(antigravity_skip_permissions_enabled(Some(" true ")));
    assert!(antigravity_skip_permissions_enabled(Some("TRUE")));
    for value in [None, Some("0"), Some(""), Some("yes"), Some("turbo")] {
        assert!(!antigravity_skip_permissions_enabled(value), "{value:?}");
    }
}

#[test]
fn antigravity_knobs_map_to_their_launch_flags() {
    let env = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    };
    assert!(antigravity_knob_args(&env(&[])).is_empty());
    assert!(antigravity_knob_args(&env(&[
        (ANTIGRAVITY_SKIP_PERMISSIONS_ENV, "0"),
        (ANTIGRAVITY_SANDBOX_ENV, "0"),
        (ANTIGRAVITY_DISABLE_TELEMETRY_ENV, "no"),
    ]))
    .is_empty());
    assert_eq!(
        antigravity_knob_args(&env(&[
            (ANTIGRAVITY_DISABLE_TELEMETRY_ENV, "true"),
            (ANTIGRAVITY_SANDBOX_ENV, "1"),
            (ANTIGRAVITY_SKIP_PERMISSIONS_ENV, "1"),
        ])),
        vec![
            "--dangerously-skip-permissions",
            "--sandbox",
            "--disable-telemetry"
        ]
    );
}

/// The arguments a launch appends after `acp`, from ONE helper both
/// distribution branches call — a managed copy and a system install must
/// behave the same, and the settings panel must never be a no-op for the
/// users who installed through codeg.
#[test]
fn antigravity_launch_args_carry_the_panel_knobs_and_the_gemini_dir() {
    let mut args: Vec<String> = vec!["acp".to_string()];
    antigravity_launch_args(&mut args, &BTreeMap::new());
    assert_eq!(args, vec!["acp"], "nothing set: the CLI's own defaults");

    let runtime = BTreeMap::from([
        (
            ANTIGRAVITY_SKIP_PERMISSIONS_ENV.to_string(),
            "1".to_string(),
        ),
        (ANTIGRAVITY_SANDBOX_ENV.to_string(), "1".to_string()),
        (
            ANTIGRAVITY_DISABLE_TELEMETRY_ENV.to_string(),
            "1".to_string(),
        ),
        ("GEMINI_HOME".to_string(), "/custom/gemini".to_string()),
    ]);
    let mut args: Vec<String> = vec!["acp".to_string()];
    antigravity_launch_args(&mut args, &runtime);
    assert_eq!(
        args,
        vec![
            "acp",
            "--dangerously-skip-permissions",
            "--sandbox",
            "--disable-telemetry",
            "--gemini-dir",
            "/custom/gemini",
        ]
    );
}

/// A custom agent that launches the same CLI gets the same panel flags:
/// that is the whole point of the family lookup. It differs from the
/// built-in in ONE respect — `--gemini-dir` comes only from its own env
/// row, never from a `GEMINI_HOME` codeg's own process was started with
/// (the built-in launch's owner is that process; a custom agent's owner is
/// its env row).
#[test]
fn a_custom_antigravity_gets_the_knobs_but_not_codegs_own_gemini_tree() {
    let runtime = BTreeMap::from([
        (
            ANTIGRAVITY_SKIP_PERMISSIONS_ENV.to_string(),
            "1".to_string(),
        ),
        (ANTIGRAVITY_SANDBOX_ENV.to_string(), "1".to_string()),
    ]);
    let mut args: Vec<String> = vec!["acp".to_string()];
    antigravity_custom_launch_args(&mut args, &runtime);
    assert_eq!(
        args,
        vec!["acp", "--dangerously-skip-permissions", "--sandbox"],
        "the knobs reach a custom agent's launch"
    );

    // Its own row names the tree → it is passed, exactly as for a built-in.
    let mut own = runtime.clone();
    own.insert("GEMINI_HOME".to_string(), "/srv/agy-b".to_string());
    let mut args: Vec<String> = vec!["acp".to_string()];
    antigravity_custom_launch_args(&mut args, &own);
    assert!(
        args.windows(2)
            .any(|w| w == ["--gemini-dir".to_string(), "/srv/agy-b".to_string()]),
        "a custom agent's own GEMINI_HOME still becomes --gemini-dir: {args:?}"
    );
}

/// A recipe the user hand-edited keeps what they wrote: appending a second
/// `--gemini-dir` / `--dangerously-skip-permissions` would have `agy` read
/// the last one and silently override them.
#[test]
fn a_custom_recipe_pins_its_own_flags() {
    let runtime = BTreeMap::from([(
        ANTIGRAVITY_SKIP_PERMISSIONS_ENV.to_string(),
        "1".to_string(),
    )]);
    let mut args: Vec<String> = vec![
        "acp".to_string(),
        "--gemini-dir".to_string(),
        "C:\\Users\\me\\.gemini-b".to_string(),
    ];
    antigravity_custom_launch_args(&mut args, &runtime);
    assert_eq!(
        args,
        vec![
            "acp",
            "--gemini-dir",
            "C:\\Users\\me\\.gemini-b",
            "--dangerously-skip-permissions",
        ],
        "the user's own --gemini-dir survives, the knob is still added"
    );
}

/// The `Binary` launch branch — the one Antigravity takes now, whether it
/// runs codeg's copy or falls back to the user's `agy` — must apply the
/// panel's policy, which is the Antigravity dialect's `launch_env` and
/// `launch_args` (their plain-data tests are the dialect's). This is a
/// source-level guard because the branch only runs inside a spawned process:
/// a regression that drops one of the calls would otherwise be invisible
/// until someone noticed their Turbo switch doing nothing.
#[test]
fn antigravity_launch_policy_is_applied_by_the_binary_launch_branch() {
    // A Windows checkout converts this file to CRLF (`core.autocrlf`), so
    // fold the line endings before matching on `\n`-anchored markers.
    let source = include_str!("../launch.rs").replace("\r\n", "\n");
    // The 8-space arms are `build_agent`'s (the shorter indents elsewhere are
    // the small `env`-plumbing matches), so this pins the launch branches
    // themselves and nothing else.
    let binary_branch = source
        .split_once("\n        AgentDistribution::Binary {\n")
        .and_then(|(_, rest)| rest.split_once("\n        AgentDistribution::Uvx {\n"))
        .map(|(branch, _)| branch)
        .expect("the Binary launch branch is still in build_agent");
    assert!(
        binary_branch.contains("dialect.launch_env(&dialect_launch, &mut merged_env)"),
        "a managed Antigravity launch must filter credentials by the panel's auth method"
    );
    assert!(
        binary_branch.contains("dialect.launch_args(&dialect_launch, &mut cmd_args)"),
        "a managed Antigravity launch must carry the panel's knobs and `--gemini-dir`"
    );
}

/// The env codeg launches (and signs in) with carries the registry's own
/// `env` entries on top of the panel's — for Antigravity that is the
/// auto-update opt-out, which must reach the MANAGED copy: it sits in
/// codeg's per-version cache dir, where a self-replacement would leave the
/// version directory holding bytes that are not the release it is named
/// after.
#[test]
fn antigravity_launch_env_carries_the_registry_env() {
    let env = antigravity_launch_env(&BTreeMap::new());
    let registry_env: &[(&str, &str)] =
        match registry::get_agent_meta(AgentType::Antigravity).distribution {
            AgentDistribution::Binary { env, .. } => env,
            other => panic!("Antigravity is a managed binary now, got {other:?}"),
        };
    for (key, value) in registry_env {
        assert!(
            env.iter().any(|(k, v)| k == key && v == value),
            "{key}={value} must reach the child, got {env:?}"
        );
    }
    // …and it is really in there: the managed copy never updates itself.
    assert!(
        env.iter()
            .any(|(k, v)| k == "AGY_CLI_DISABLE_AUTO_UPDATE" && v == "true"),
        "the managed copy must not self-update, got {env:?}"
    );
}

/// Run Kiro wire frames through the live emit path, in order, and return
/// every emitted tool-call event as `(kind, raw_input, raw_output, content,
/// meta)`.
async fn kiro_emit(
    frames: Vec<serde_json::Value>,
) -> Vec<(
    &'static str,
    Option<serde_json::Value>,
    Option<String>,
    Option<String>,
    Option<serde_json::Value>,
)> {
    let st = SessionState::new(
        "conn-kiro".to_string(),
        AgentType::Kiro,
        None,
        "win".to_string(),
        None,
    );
    let state = Arc::new(RwLock::new(st));
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    for frame in frames {
        let update: SessionUpdate = serde_json::from_value(frame).expect("valid wire shape");
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            AgentType::Kiro,
            update,
            None,
            &mut cache,
            &mut cb,
        )
        .await;
    }
    let parse = |text: &Option<String>| {
        text.as_deref()
            .map(|t| serde_json::from_str(t).expect("raw_input is JSON"))
    };
    let guard = state.read().await;
    guard
        .in_process_events_after(0)
        .expect("events recorded")
        .iter()
        .filter_map(|e| match &e.payload {
            AcpEvent::ToolCall {
                raw_input,
                raw_output,
                content,
                meta,
                ..
            } => Some((
                "call",
                parse(raw_input),
                raw_output.clone(),
                content.clone(),
                meta.clone(),
            )),
            AcpEvent::ToolCallUpdate {
                raw_input,
                raw_output,
                content,
                meta,
                ..
            } => Some((
                "update",
                parse(raw_input),
                raw_output.clone(),
                content.clone(),
                meta.clone(),
            )),
            _ => None,
        })
        .collect()
}

// Frames below are kiro-cli 2.24.1's, captured over real ACP.

#[tokio::test]
async fn a_kiro_str_replace_becomes_an_edit_not_a_shell_command() {
    let events = kiro_emit(vec![
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Editing a.txt",
            "kind": "edit",
            "content": [{"type": "diff", "path": "/w/a.txt", "oldText": "line two", "newText": "line 2"}],
            "locations": [{"path": "/w/a.txt", "line": 2}],
            "rawInput": {"__tool_use_purpose": "Fix it", "command": "strReplace", "path": "/w/a.txt", "oldStr": "line two", "newStr": "line 2"},
            "_meta": {"kiro": {"toolName": "write"}}
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "kind": "edit",
            "status": "completed",
            "rawInput": {"__tool_use_purpose": "Fix it", "command": "strReplace", "path": "/w/a.txt", "oldStr": "line two", "newStr": "line 2"},
            "rawOutput": {"items": [{"Text": "Successfully replaced 1 occurrence(s) in /w/a.txt."}]}
        }),
    ])
    .await;
    let canonical = serde_json::json!({
        "file_path": "/w/a.txt",
        "old_string": "line two",
        "new_string": "line 2",
        "description": "Fix it"
    });
    let (_, input, _, content, meta) = &events[0];
    assert_eq!(input.as_ref(), Some(&canonical));
    // The Diff is the same edit again; it must not double up in `content`.
    assert_eq!(content, &None);
    assert_eq!(
        meta.as_ref().and_then(|m| m.pointer("/kiro/canonicalToolName")),
        Some(&serde_json::json!("edit"))
    );
    // Kiro's own key is left alone.
    assert_eq!(
        meta.as_ref().and_then(|m| m.pointer("/kiro/toolName")),
        Some(&serde_json::json!("write"))
    );
    // The update names no tool, but re-sends the raw input: rewritten too,
    // or it would replace the canonical one in the reducer.
    let (_, input, output, _, _) = &events[1];
    assert_eq!(input.as_ref(), Some(&canonical));
    assert_eq!(
        output.as_deref(),
        Some("Successfully replaced 1 occurrence(s) in /w/a.txt.")
    );
}

#[tokio::test]
async fn a_kiro_read_past_line_one_is_numbered_from_its_offset() {
    let raw_input = serde_json::json!({
        "__tool_use_purpose": "Read the block",
        "operations": [{"mode": "Line", "path": "/w/c.rs", "offset": 6396, "limit": 30}]
    });
    let events = kiro_emit(vec![
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t2",
            "title": "Reading c.rs:6397-6426",
            "kind": "read",
            "rawInput": raw_input,
            "_meta": {"kiro": {"toolName": "read"}}
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t2",
            "status": "completed",
            "rawInput": raw_input,
            "rawOutput": {"items": [{"Text": "fn a() {}\nfn b() {}"}]}
        }),
    ])
    .await;
    assert_eq!(
        events[0].1,
        Some(serde_json::json!({
            "file_path": "/w/c.rs",
            "offset": 6397,
            "limit": 30,
            "description": "Read the block"
        }))
    );
    let output: serde_json::Value =
        serde_json::from_str(events[1].2.as_deref().expect("output")).unwrap();
    assert_eq!(
        output,
        serde_json::json!({"start_line": 6397, "content": "fn a() {}\nfn b() {}"})
    );
}

#[tokio::test]
async fn a_kiro_shell_result_is_what_the_terminal_printed() {
    let raw_input =
        serde_json::json!({"__tool_use_purpose": "Fail loudly", "command": "echo hi >&2; exit 3"});
    let events = kiro_emit(vec![
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t3",
            "title": "Running: echo hi >&2; exit 3",
            "kind": "execute",
            "rawInput": raw_input,
            "_meta": {"kiro": {"toolName": "shell"}}
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t3",
            "content": [{"type": "content", "content": {"type": "text", "text": "hi\n"}}]
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t3",
            "kind": "execute",
            "status": "completed",
            "rawInput": raw_input,
            "rawOutput": {"items": [{"Json": {"exit_status": "exit status: 3", "stdout": "", "stderr": "hi\n"}}]}
        }),
    ])
    .await;
    assert_eq!(
        events[0].1,
        Some(serde_json::json!({"command": "echo hi >&2; exit 3", "description": "Fail loudly"}))
    );
    // The streamed chunk carries no input: the reducer keeps the prior one.
    assert_eq!(events[1].1, None);
    assert_eq!(events[1].3.as_deref(), Some("hi\n"));
    assert_eq!(events[2].2.as_deref(), Some("hi\nexit status: 3"));
}

#[tokio::test]
async fn a_kiro_glob_and_an_mcp_call_are_named_for_the_frontend() {
    let events = kiro_emit(vec![
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "g1",
            "title": "Finding *.txt in ws",
            "kind": "search",
            "rawInput": {"__tool_use_purpose": "Find", "pattern": "*.txt", "path": "/w"},
            "_meta": {"kiro": {"toolName": "glob"}}
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "m1",
            "title": "Running: @codeg-mcp/get_session_info",
            "rawInput": {"__tool_use_purpose": "Look up", "session_id": 7},
            "_meta": {"kiro": {"toolName": "get_session_info", "mcpServerName": "codeg-mcp"}}
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "m1",
            "status": "completed",
            "rawInput": {"__tool_use_purpose": "Look up", "session_id": 7},
            "rawOutput": {"items": [{"Json": {"content": [{"type": "text", "text": "{\"found\":false}"}]}}]}
        }),
    ])
    .await;
    assert_eq!(
        events[0].4.as_ref().and_then(|m| m.pointer("/kiro/canonicalToolName")),
        Some(&serde_json::json!("glob"))
    );
    // An MCP tool's arguments are its own: passed through untouched.
    assert_eq!(
        events[1].1,
        Some(serde_json::json!({"__tool_use_purpose": "Look up", "session_id": 7}))
    );
    assert_eq!(
        events[1].4.as_ref().and_then(|m| m.pointer("/kiro/canonicalToolName")),
        Some(&serde_json::json!("mcp__codeg-mcp__get_session_info"))
    );
    // The MCP text result, not its `{content:[…]}` envelope — the
    // companion cards parse it.
    assert_eq!(events[2].2.as_deref(), Some(r#"{"found":false}"#));
}

/// The two requests Kiro's model and agent selectors go out on, as the agent
/// side of a test pipe receives them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_model", response = serde_json::Value)]
#[serde(transparent)]
struct FakeKiroSetModel(serde_json::Value);

fn kiro_state() -> Arc<RwLock<SessionState>> {
    Arc::new(RwLock::new(SessionState::new(
        "conn-kiro".to_string(),
        AgentType::Kiro,
        None,
        "win".to_string(),
        None,
    )))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_mode", response = serde_json::Value)]
#[serde(transparent)]
struct FakeKiroSetMode(serde_json::Value);

/// The options probe reports, for an option it applied, what the agent runs
/// when that option is left unset (`SessionState::agent_chosen_config_values`).
/// Kiro's agent and model selectors are built from its handshake rather
/// than listed as config options, so its establishment records them itself:
/// as Kiro opened the session, before the saved picks replace them.
#[tokio::test]
async fn kiro_establishment_records_the_agents_own_picks() {
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let agent = tokio::spawn(
        Agent
            .builder()
            .on_receive_request(
                async |_req: FakeKiroSetModel,
                       responder: Responder<serde_json::Value>,
                       _cx: ConnectionTo<Client>| {
                    responder.respond(serde_json::json!({}))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async |_req: FakeKiroSetMode,
                       responder: Responder<serde_json::Value>,
                       _cx: ConnectionTo<Client>| {
                    responder.respond(serde_json::json!({}))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            }),
    );
    let state = kiro_state();
    let establishment_state = Arc::clone(&state);
    Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let modes: SessionModeState = serde_json::from_value(serde_json::json!({
                "currentModeId": "kiro_default",
                "availableModes": [
                    {"id": "kiro_default", "name": "kiro_default"},
                    {"id": "kiro_planner", "name": "kiro_planner"}
                ]
            }))
            .expect("modes");
            let response = NewSessionResponse::new(SessionId::new("s1")).modes(modes);
            let session = AgentSession::attach(&cx, response)?;
            let models = kiro_models();
            let prefs = BTreeMap::from([
                ("model".to_string(), "claude-sonnet-5".to_string()),
                ("mode".to_string(), "kiro_planner".to_string()),
            ]);
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &establishment_state,
                &EventEmitter::Noop,
                AgentType::Kiro,
                None,
                Some(&models),
                None,
                &prefs,
                Vec::new(),
            )
            .await?;
            Ok(())
        })
        .await
        .expect("the establishment runs");
    agent.abort();

    let state = state.read().await;
    assert_eq!(
        state.agent_chosen_config_values,
        BTreeMap::from([
            ("mode".to_string(), "kiro_default".to_string()),
            ("model".to_string(), "claude-opus-5.5".to_string()),
        ]),
        "Kiro's own picks, from before the replay"
    );
    // …while the session itself runs the saved picks.
    let current =
        current_config_option_values(state.config_options.as_deref().unwrap_or_default());
    assert_eq!(
        current.get("model").map(String::as_str),
        Some("claude-sonnet-5")
    );
    assert_eq!(
        current.get("mode").map(String::as_str),
        Some("kiro_planner")
    );
}
