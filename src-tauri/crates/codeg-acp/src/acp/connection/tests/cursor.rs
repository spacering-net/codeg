//! Cursor tests.

use super::*;

#[test]
fn client_capabilities_advertise_parameterized_model_picker_for_cursor() {
    let caps = serde_json::to_value(build_client_capabilities(
        AgentType::Cursor,
        HostToolsPolicy::Default,
    ))
    .unwrap();
    assert_eq!(
        caps.get("_meta")
            .and_then(|m| m.get("parameterizedModelPicker"))
            .and_then(|v| v.as_bool()),
        Some(true),
        "Cursor initialize must advertise parameterizedModelPicker"
    );
    // Cursor must not pick up Claude/Codex-only extensions.
    assert!(caps
        .get("_meta")
        .and_then(|m| m.get("jetbrains"))
        .is_none());
    assert!(caps
        .get("_meta")
        .and_then(|m| m.get("subagent-transcript"))
        .is_none());
}

#[test]
fn client_capabilities_advertise_parameterized_model_picker_for_custom_cursor_agent() {
    use std::collections::BTreeMap;

    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, BinaryPlatformSpec, CustomAgentDef, CustomAgentSpec,
        CustomDistributionKind,
    };

    let _guard = hydrate_test_guard();
    // Every platform, because `build_meta` REJECTS a binary def with no
    // entry for the machine it runs on — a windows-only spec would leave
    // the id unregistered on every other host and this test would then be
    // asserting against `unregistered_meta`, not a cursor launch recipe.
    let mut binary = BTreeMap::new();
    for platform in [
        "darwin-aarch64",
        "darwin-x86_64",
        "linux-aarch64",
        "linux-x86_64",
        "windows-aarch64",
        "windows-x86_64",
    ] {
        binary.insert(
            platform.to_string(),
            BinaryPlatformSpec {
                archive: format!(
                    "https://downloads.cursor.com/lab/2026.08.11-e8db854/{platform}/agent-cli-package.tar.gz"
                ),
                cmd: if platform.starts_with("windows") {
                    "./dist-package/cursor-agent.cmd".into()
                } else {
                    "./dist-package/cursor-agent".into()
                },
                args: vec!["acp".into()],
                ..Default::default()
            },
        );
    }
    let def = CustomAgentDef {
        registry_id: "test-cursor-acp".into(),
        name: "Test Cursor ACP".into(),
        description: String::new(),
        version: "1.0.0".into(),
        distribution_kind: CustomDistributionKind::Binary,
        spec: CustomAgentSpec {
            binary,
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
    assert!(
        hydrate(&[def]).is_empty(),
        "the def must actually register — an unregistered id falls back to \
         unregistered_meta, which advertises nothing"
    );
    let caps = serde_json::to_value(build_client_capabilities(
        AgentType::Custom("test-cursor-acp"),
        HostToolsPolicy::Default,
    ))
    .unwrap();
    assert_eq!(
        caps.get("_meta")
            .and_then(|m| m.get("parameterizedModelPicker"))
            .and_then(|v| v.as_bool()),
        Some(true),
        "custom cursor-agent acp must advertise parameterizedModelPicker"
    );
    hydrate(&[]);
}

#[test]
fn client_capabilities_skip_parameterized_model_picker_for_non_cursor_custom_agent() {
    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
        NpxSpec,
    };

    let _guard = hydrate_test_guard();
    let def = CustomAgentDef {
        registry_id: "test-codex-acp".into(),
        name: "Test Codex ACP".into(),
        description: String::new(),
        version: "1.7.0".into(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: "@agentclientprotocol/codex-acp@1.7.0".into(),
                args: vec![],
                env: Default::default(),
                cmd: Some("codex-acp".into()),
                node_required: None,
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
    // Same reason as the cursor case: an unregistered id would satisfy the
    // negative assertion for the wrong reason.
    assert!(hydrate(&[def]).is_empty());
    let caps = serde_json::to_value(build_client_capabilities(
        AgentType::Custom("test-codex-acp"),
        HostToolsPolicy::Default,
    ))
    .unwrap();
    assert!(
        caps.get("_meta")
            .and_then(|m| m.get("parameterizedModelPicker"))
            .is_none(),
        "non-cursor custom agents must not advertise parameterizedModelPicker"
    );
    hydrate(&[]);
}

#[test]
fn cursor_force_knob_is_tri_state() {
    // On.
    for on in ["1", "true", "TRUE", " 1 "] {
        assert!(cursor_force_enabled(Some(on)), "{on:?} must enable --force");
    }
    // Explicitly off — the value the panel now writes for "Ask before
    // running", which has to be distinguishable from the unset case.
    for off in ["0", "false", "", "  "] {
        assert!(!cursor_force_enabled(Some(off)), "{off:?} must not force");
    }
    // Never configured. Ask, matching what Cursor sessions have always
    // actually done, and matching what the panel now shows.
    assert!(!cursor_force_enabled(None));
}

/// Cursor 2026.12.14-b001b4d's trust refusal, as its own trust module
/// throws it (loaded under the bundled Node with an isolated home) for
/// `session/new` and `session/load` alike.
fn cursor_trust_refusal(path: &str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(
        -32600,
        format!(
            "Invalid request: Workspace Trust Required: {path} is not trusted. \
             Run 'agent' in this folder interactively to decide, or start the \
             ACP server with --trust, --yolo, or -f if you trust it."
        ),
    )
    .data(serde_json::json!({ "workspacePath": path }))
}

#[test]
fn an_untrusted_cursor_folder_ends_as_its_own_coded_error() {
    // Spaces, quotes and backslashes survive: the path rides unescaped.
    for path in ["/Users/me/my \"proj\"", r"C:\Users\me\proj"] {
        let refusal = cursor_trust_refusal(path);
        let new_failure = tag_new_session_failure(refusal.clone(), AgentType::Cursor, &[], false);
        let load_failure = tag_cursor_workspace_untrusted(&refusal, AgentType::Cursor)
            .expect("a refused session/load is recognised");
        for tagged in [new_failure, load_failure] {
            let raw = tagged.to_string();
            assert!(!raw.contains(AUTH_REQUIRED_SENTINEL), "{raw}");
            assert!(!raw.contains(MCP_SUSPECT_SENTINEL), "{raw}");
            let err = connection_failure(tagged);
            assert_eq!(err.code(), Some("cursor_workspace_trust_required"));
            assert!(
                matches!(&err, AcpError::CursorWorkspaceTrustRequired { path: p } if p == path),
                "{err:?}"
            );
            assert!(!err.to_string().contains(CURSOR_UNTRUSTED_SENTINEL));
        }
    }
}

#[test]
fn only_cursor_refusing_trust_is_read_as_the_trust_gate() {
    let refusal = cursor_trust_refusal("/p");
    // Another agent's identical answer is not Cursor's gate.
    assert!(tag_cursor_workspace_untrusted(&refusal, AgentType::Codex).is_none());
    let other = tag_new_session_failure(refusal, AgentType::Codex, &[], false);
    assert_eq!(connection_failure(other).code(), None);
    // Nor is another invalid request from Cursor.
    let bad_cwd =
        agent_client_protocol::Error::new(-32600, "Invalid request: cwd must be absolute");
    assert!(tag_cursor_workspace_untrusted(&bad_cwd, AgentType::Cursor).is_none());
    // A refused folder stays refused: nothing to retry within the startup
    // budget.
    let refusal = cursor_trust_refusal("/p");
    assert!(!session_establishment_is_retryable(&refusal));
}

/// Cursor's no-user extension requests are answered on every connection,
/// whatever its dialect: an extension agent running `cursor-agent acp`
/// reads as the generic dialect and sends them too. Over the real runtime,
/// with the connection's own handlers in `run_connection`'s order, each gets
/// its outcome envelope instead of `-32601`.
#[tokio::test]
async fn a_generic_dialect_connection_still_answers_cursor_requests() {
    let requests = [
        (
            "cursor/update_todos",
            serde_json::json!({
                "toolCallId": "call_1",
                "todos": [{"content": "x", "status": "pending"}],
                "merge": false,
            }),
        ),
        (
            "cursor/task",
            serde_json::json!({"toolCallId": "call_2", "agentId": "a1"}),
        ),
        (
            "cursor/generate_image",
            serde_json::json!({"toolCallId": "call_3"}),
        ),
    ];
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-ext-cursor".to_string(),
        AgentType::Custom("ext~cursor-acp"),
        None,
        "win".to_string(),
        None,
    )));
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let client = tokio::spawn(
        Client
            .builder()
            .with_handler(ClaimNullSessionIds)
            .with_handler(DialectConnectionFrames {
                dialect: &crate::acp::dialect::Generic,
                state,
                emitter: EventEmitter::Noop,
            })
            .with_handler(CursorExtensionRequests)
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            }),
    );

    let sent = requests.clone();
    let answers = Agent
        .builder()
        .connect_with(agent_end, async move |cx: ConnectionTo<Client>| {
            let mut answers = Vec::new();
            for (method, params) in sent {
                let request = UntypedMessage::new(method, params)?;
                answers.push(
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        cx.send_request_to(Client, request).block_task(),
                    )
                    .await,
                );
            }
            Ok(answers)
        })
        .await
        .expect("agent connection");
    client.abort();

    assert_eq!(answers.len(), requests.len());
    for ((method, params), answer) in requests.iter().zip(answers) {
        let answer = answer
            .unwrap_or_else(|_| panic!("{method} is answered, not left waiting"))
            .unwrap_or_else(|error| panic!("{method} is answered, not refused: {error}"));
        let expected = crate::acp::dialect::cursor::answer_extension_request(method, params)
            .expect("a Cursor request that needs no user");
        assert_eq!(answer, expected, "{method}");
    }
}
