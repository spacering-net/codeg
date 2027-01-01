//! Tests of the `mcp` area.

use std::time::Duration;

use super::*;
use crate::acp::collab::CollabConfig;
use crate::acp::question::QuestionConfig;
use crate::db::service::collab_service::{reserve, NewAgent, Reserved};
use crate::db::test_helpers;
use crate::db::AppDatabase;

/// What an injection needs, every setting off.
fn injection_over(db: &AppDatabase) -> DelegationInjection {
    DelegationInjection {
        collab: crate::acp::collab::testing::idle(&db.conn),
        tokens: Arc::new(crate::acp::delegation::listener::TokenRegistry::default()),
        socket_path: PathBuf::from("/tmp/codeg-mcp.sock"),
        agent_availability: Arc::new(TestAllAgentsAvailable),
        feedback: crate::acp::feedback::FeedbackRuntimeConfig::new(),
        ask: crate::acp::question::QuestionRuntimeConfig::new(),
        sessions: crate::acp::session_info::SessionInfoRuntimeConfig::new(),
        authoring: crate::acp::chat_authoring::ChatAuthoringRuntimeConfig::new(),
        browser: crate::acp::browser_tools::BrowserToolsRuntimeConfig::new(),
        computer: crate::acp::computer_tools::ComputerToolsRuntimeConfig::new(),
        questions: Arc::new(TestNoQuestions),
        plan_approvals: Arc::new(TestNoPlanApprovals),
    }
}

/// [`injection_over`] a database of its own.
pub(super) async fn injection() -> DelegationInjection {
    injection_over(&test_helpers::fresh_in_memory_db().await)
}

/// The tool groups a launch is given; `None` when it gets no companion.
async fn given(
    injection: &DelegationInjection,
    groups: LaunchGroups,
    host_tools: HostToolsPolicy,
) -> Option<Vec<String>> {
    let mut servers: Vec<McpServer> = Vec::new();
    inject_codeg_mcp_with_binary_locator(
        &mut servers,
        injection,
        "conn",
        std::path::Path::new("/tmp"),
        groups,
        host_tools,
        || Some(PathBuf::from("/opt/codeg/codeg-mcp")),
    )
    .await?;
    let McpServer::Stdio(server) = &servers[0] else {
        panic!("a stdio server: {servers:?}");
    };
    let mut args = server.args.iter().skip_while(|arg| *arg != "--features");
    let features = args.nth(1).expect("a --features value");
    Some(features.split(',').map(str::to_owned).collect())
}

#[test]
fn canonical_spec_to_mcp_server_stdio() {
    // Use an absolute path so the test is portable across machines that
    // may or may not have `npx` on PATH.
    let spec = serde_json::json!({
        "type": "stdio",
        "command": "/usr/local/bin/npx",
        "args": ["-y", "@mcp_hub_org/cli@latest", "run", "figma-developer-mcp"],
        "env": {"FIGMA_API_KEY": "secret"},
    });
    let server = canonical_spec_to_mcp_server("figma", &spec).expect("stdio spec should map");
    match server {
        McpServer::Stdio(s) => {
            assert_eq!(s.name, "figma");
            assert_eq!(s.command, std::path::PathBuf::from("/usr/local/bin/npx"));
            assert_eq!(s.args.len(), 4);
            assert_eq!(s.env.len(), 1);
            assert_eq!(s.env[0].name, "FIGMA_API_KEY");
        }
        other => panic!("expected Stdio variant, got {other:?}"),
    }
}

#[test]
fn canonical_spec_resolves_bare_command_to_absolute() {
    // Bare command names get resolved via PATH so the resulting payload
    // satisfies the ACP "command MUST be absolute" requirement. We use
    // `cargo` because the test process must have it on PATH.
    let spec = serde_json::json!({
        "type": "stdio",
        "command": "cargo",
    });
    let server = canonical_spec_to_mcp_server("x", &spec).expect("bare command should resolve");
    match server {
        McpServer::Stdio(s) => assert!(
            s.command.is_absolute(),
            "expected absolute path, got {}",
            s.command.display()
        ),
        other => panic!("expected Stdio variant, got {other:?}"),
    }
}

#[test]
fn canonical_spec_to_mcp_server_http_with_headers() {
    let spec = serde_json::json!({
        "type": "http",
        "url": "https://example.com/mcp",
        "headers": {"Authorization": "Bearer token"},
    });
    let server = canonical_spec_to_mcp_server("remote", &spec).expect("http spec should map");
    match server {
        McpServer::Http(s) => {
            assert_eq!(s.url, "https://example.com/mcp");
            assert_eq!(s.headers.len(), 1);
            assert_eq!(s.headers[0].name, "Authorization");
        }
        other => panic!("expected Http variant, got {other:?}"),
    }
}

#[test]
fn canonical_spec_to_mcp_server_rejects_unknown_type() {
    let spec = serde_json::json!({"type": "websocket", "url": "wss://x"});
    assert!(canonical_spec_to_mcp_server("x", &spec).is_err());
}

#[test]
fn stdio_server_serializes_to_acp_wire_format() {
    // Replicates the Figma MCP entry shipped to the agent and asserts the
    // exact JSON shape claude-agent-acp expects (no `type` tag for stdio,
    // env as [{name, value}] array, command as a string path).
    let spec = serde_json::json!({
        "type": "stdio",
        "command": "/usr/local/bin/npx",
        "args": ["-y", "@mcp_hub_org/cli@latest", "run", "figma-developer-mcp"],
    });
    let server = canonical_spec_to_mcp_server("figma", &spec).expect("stdio spec should map");
    let json = serde_json::to_value(&server).expect("server should serialize");
    assert_eq!(json["name"], "figma");
    assert_eq!(json["command"], "/usr/local/bin/npx");
    assert_eq!(json["args"][0], "-y");
    assert_eq!(json["args"][1], "@mcp_hub_org/cli@latest");
    assert!(
        json.get("type").is_none(),
        "stdio variant must serialize without a `type` tag (claude-agent-acp \
         treats absence-of-type as stdio); got {json:#?}"
    );
}

// ─── inject_codeg_mcp: enabled=false short-circuit ──────────
//
// Guards the "default off" product contract: with every setting off (what a
// fresh install has), the injection must not push a server entry and must not
// register a per-launch token. The early return at the top of
// `inject_codeg_mcp` is the single chokepoint that keeps a
// codeg-mcp stdio MCP out of every ACP session until the user
// opts in via the settings panel.
#[tokio::test]
async fn nothing_is_injected_with_every_setting_off() {
    let injection = injection().await;

    let mut servers: Vec<McpServer> = Vec::new();
    let result = inject_codeg_mcp(
        &mut servers,
        &injection,
        "parent-conn",
        std::path::Path::new("/tmp"),
        LaunchGroups::default(),
        HostToolsPolicy::Default,
    )
    .await;

    assert!(result.is_none(), "nothing is on");
    assert!(
        servers.is_empty(),
        "no MCP server entry; got {servers:?}"
    );
    // Token registry stays untouched — no lookup should resolve to a
    // valid entry because nothing was registered.
    assert!(
        injection.tokens.lookup("any-token").await.is_none(),
        "no token is registered"
    );
}

/// An agent another one started: it writes to those it may, starts others only
/// where the tree may go deeper, and asks nobody but them.
#[tokio::test]
async fn an_agent_of_another_gets_the_tools_of_its_place() {
    let db = test_helpers::fresh_in_memory_db().await;
    let folder_id = test_helpers::seed_folder(&db, "/tmp/project").await;
    let root = test_helpers::seed_conversation(&db, folder_id, AgentType::Codex).await;
    let reserved = reserve(
        &db.conn,
        NewAgent {
            parent_id: root,
            name: "review",
            name_key: "review",
            task: "Look at it.",
            options: None,
            folder_id,
            agent_type: AgentType::Codex,
            instance: None,
            label: None,
            title: None,
            assistant: None,
            worktree: false,
            depth_limit: 2,
            parallel_limit: 8,
            epoch: 0,
        },
    )
    .await
    .expect("reserve");
    let Reserved::Yes { conversation, .. } = reserved else {
        panic!("a name nobody has: {reserved:?}");
    };
    let injection = injection_over(&db);
    injection.ask.set(QuestionConfig { enabled: true }).await;
    let depth = |depth_limit, enabled| {
        injection.collab.set_config(CollabConfig {
            enabled,
            depth_limit,
            ..Default::default()
        })
    };
    let of = |conversation_id| LaunchGroups {
        conversation_id: Some(conversation_id),
        ..Default::default()
    };
    let policy = HostToolsPolicy::Default;

    depth(1, true);
    let first = given(&injection, of(root), policy).await;
    assert_eq!(first.as_deref(), Some(&["delegation".to_owned(), "ask".to_owned()][..]));
    let agent = given(&injection, of(conversation.id), policy).await;
    assert_eq!(agent.as_deref(), Some(&["agents".to_owned()][..]), "at the last level");
    depth(2, true);
    let agent = given(&injection, of(conversation.id), policy).await;
    assert_eq!(agent.as_deref(), Some(&["delegation".to_owned()][..]));

    // Switched off since: it still says what it has to.
    depth(2, false);
    let agent = given(&injection, of(conversation.id), policy).await;
    assert_eq!(agent.as_deref(), Some(&["agents".to_owned()][..]));

    // None of them where the agent hosts its own tools.
    depth(2, true);
    assert_eq!(given(&injection, of(conversation.id), HostToolsPolicy::Agent).await, None);
}

/// An agent that asks with a tool of its own isn't given a second one; the
/// personal agent's says which input it asks about.
#[tokio::test]
async fn the_question_tool_goes_to_those_without_one() {
    let injection = injection().await;
    injection.ask.set(QuestionConfig { enabled: true }).await;
    let policy = HostToolsPolicy::Default;
    let none = LaunchGroups::default();
    let own = LaunchGroups {
        own_question_tool: true,
        ..Default::default()
    };
    let personal = LaunchGroups {
        personal_agent: true,
        ..own
    };
    let asks = |groups: Option<Vec<String>>| {
        groups.is_some_and(|groups| groups.iter().any(|group| group == "ask"))
    };
    assert!(asks(given(&injection, none, policy).await));
    assert!(!asks(given(&injection, own, policy).await));
    assert!(asks(given(&injection, personal, policy).await));
}

/// The listener ends what waits by what the launch said of its agent, and holds
/// it to the tools it was given.
#[tokio::test]
async fn a_launchs_token_says_how_long_its_calls_may_wait() {
    let injection = injection().await;
    injection.collab.set_config(CollabConfig {
        enabled: true,
        ..Default::default()
    });
    injection.ask.set(QuestionConfig { enabled: true }).await;
    let mut servers = Vec::new();
    let injected = inject_codeg_mcp_with_binary_locator(
        &mut servers,
        &injection,
        "conn",
        std::path::Path::new("/tmp"),
        LaunchGroups {
            own_question_tool: true,
            max_wait: Some(Duration::from_secs(55)),
            ..Default::default()
        },
        HostToolsPolicy::Default,
        || Some(PathBuf::from("/opt/codeg/codeg-mcp")),
    )
    .await
    .expect("a companion");
    let entry = injection.tokens.lookup(&injected.token).await.expect("its token");
    assert_eq!(entry.max_wait, Some(Duration::from_secs(55)));
    let given = crate::acp::delegation::listener::GivenTools {
        agents: true,
        delegation: true,
        ask: false,
    };
    assert_eq!(entry.given, given, "what its companion was told");
}

/// Codeg's server alone is given the long limit, on every request that opens a
/// session, where the agent takes it.
#[test]
fn codeg_mcp_may_take_a_day_where_the_agent_lets_it() {
    let server = |name: &str| McpServer::Stdio(McpServerStdio::new(name, "/bin/x"));
    let opened = |agent_type: AgentType, names: &[&str]| {
        let mut servers: Vec<McpServer> = names.iter().map(|name| server(name)).collect();
        raise_codeg_mcp_call_limit(agent_type, &mut servers);
        let (id, cwd) = (SessionId::new("s"), std::path::Path::new("/work"));
        [
            serde_json::to_value(build_new_session_request(agent_type, cwd, servers.clone())),
            serde_json::to_value(build_load_session_request(
                agent_type,
                id.clone(),
                cwd,
                servers.clone(),
            )),
            serde_json::to_value(build_resume_session_request(agent_type, id, cwd, servers)),
        ]
        .map(|request| request.unwrap())
    };
    let none = serde_json::Value::Null;

    for request in opened(AgentType::Grok, &["files", "codeg-mcp"]) {
        assert_eq!(
            request["_meta"],
            serde_json::json!({ "mcpConfig": { "codeg-mcp": { "toolTimeoutMs": 86_400_000 } } })
        );
        assert_eq!(request["mcpServers"][1]["_meta"], none);
    }
    for request in opened(AgentType::Grok, &["files"]) {
        assert_eq!(request["_meta"], none, "nothing to say of the user's");
    }
    for request in opened(AgentType::Trae, &["files", "codeg-mcp"]) {
        assert_eq!(request["_meta"], none);
        assert_eq!(request["mcpServers"][0]["_meta"], none);
        assert_eq!(
            request["mcpServers"][1]["_meta"],
            serde_json::json!({ "tool_timeout_sec": 86_400 })
        );
    }
    for request in opened(AgentType::Hermes, &["codeg-mcp"]) {
        assert_eq!(request["_meta"], none);
        assert_eq!(request["mcpServers"][0]["_meta"], none);
    }
}

/// Who says that an agent can look a conversation up goes by the switch that
/// gives a session the tool for it.
#[tokio::test]
async fn session_info_is_offered_as_its_switch_says() {
    let manager = crate::acp::manager::ConnectionManager::new();
    assert!(!manager.offers_session_info().await, "nothing to inject");
    let injection = injection().await;
    let switch = injection.sessions.clone();
    manager.install_delegation(injection);
    for enabled in [true, false] {
        switch
            .set(crate::acp::session_info::SessionInfoConfig { enabled })
            .await;
        assert_eq!(manager.offers_session_info().await, enabled);
    }
}

/// The root of a `codeg-cli` run given `--output-schema` gets a companion
/// carrying `submit_result` with every setting off, as a task launch gets
/// its reporting tools.
#[tokio::test]
async fn a_cli_runs_root_gets_submit_result_whatever_the_settings() {
    let injection = injection().await;
    let mut servers: Vec<McpServer> = Vec::new();
    let injected = inject_codeg_mcp_with_binary_locator(
        &mut servers,
        &injection,
        "cli-root",
        std::path::Path::new("/tmp"),
        LaunchGroups {
            result: true,
            ..Default::default()
        },
        HostToolsPolicy::Agent,
        || Some(PathBuf::from("/opt/codeg/codeg-mcp")),
    )
    .await
    .expect("a companion for submit_result alone");
    assert!(injected.result_enabled);
    assert!(!injected.delegation_enabled);
    let McpServer::Stdio(server) = &servers[0] else {
        panic!("a stdio server: {servers:?}");
    };
    let features = server
        .args
        .iter()
        .position(|a| a == "--features")
        .map(|i| server.args[i + 1].clone());
    assert_eq!(features.as_deref(), Some("result"));
    assert!(injection.tokens.lookup(&injected.token).await.is_some());
}

/// The personal agent's connection gets its own group whatever the
/// settings say — and never the delegation, board-authoring or
/// live-feedback ones, even with every one of them switched on: it hands
/// work out only through its dispatch tool, and takes the owner's words
/// only as queued messages.
#[tokio::test]
async fn the_personal_agent_gets_its_group_and_no_delegation_or_authoring() {
    let injection = injection().await;
    injection
        .feedback
        .set(crate::acp::feedback::FeedbackConfig { enabled: true })
        .await;
    injection.collab.set_config(CollabConfig {
        enabled: true,
        ..Default::default()
    });
    injection
        .authoring
        .set(crate::acp::chat_authoring::ChatAuthoringConfig {
            automations_enabled: true,
            work_tasks_enabled: true,
        })
        .await;
    let mut servers: Vec<McpServer> = Vec::new();
    let injected = inject_codeg_mcp_with_binary_locator(
        &mut servers,
        &injection,
        "personal",
        std::path::Path::new("/tmp"),
        LaunchGroups {
            personal_agent: true,
            ..Default::default()
        },
        HostToolsPolicy::Default,
        || Some(PathBuf::from("/opt/codeg/codeg-mcp")),
    )
    .await
    .expect("a companion for the personal agent's tools");
    assert!(!injected.delegation_enabled);
    // With live feedback switched on, the session must still report the
    // tool as absent, or it would accept notes the agent cannot read.
    assert!(!injected.feedback_available);
    let McpServer::Stdio(server) = &servers[0] else {
        panic!("a stdio server: {servers:?}");
    };
    let features = server
        .args
        .iter()
        .skip_while(|a| a.as_str() != "--features")
        .nth(1)
        .cloned()
        .expect("a --features value");
    let groups: Vec<&str> = features.split(',').collect();
    assert!(groups.contains(&"personal_agent"), "{features}");
    for withheld in ["delegation", "agents", "automations", "taskboard", "feedback"] {
        assert!(!groups.contains(&withheld), "{withheld} leaked: {features}");
    }
}

// ─── delegate_target_args: enable-toggle filtering ──────────
//
// The companion's delegate enum must only advertise launchable targets:
// enabled customs are appended, disabled customs are never appended (no
// subtraction entry either), and disabled builtins ride the sorted
// `--disabled-agents` list for companion-side subtraction.
#[test]
fn delegate_target_args_filter_disabled_agents() {
    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
        NpxSpec,
    };
    let _guard = hydrate_test_guard();
    let def = |id: &str| CustomAgentDef {
        registry_id: id.into(),
        name: id.into(),
        description: String::new(),
        version: "1.0.0".into(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: format!("{id}@1.0.0"),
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
    assert!(hydrate(&[def("delegate-on"), def("delegate-off")]).is_empty());

    let disabled = vec![
        "grok".to_string(),
        "codex".to_string(),
        "custom:delegate-off".to_string(),
    ];
    let (custom_slugs, disabled_builtins) = delegate_target_args(&disabled);
    assert_eq!(custom_slugs, vec!["custom:delegate-on".to_string()]);
    assert_eq!(
        disabled_builtins,
        vec!["codex".to_string(), "grok".to_string()],
        "builtins only, sorted for a deterministic arg string"
    );

    // Nothing disabled → both flags stay omitted (customs all advertised).
    let (custom_slugs, disabled_builtins) = delegate_target_args(&[]);
    assert_eq!(
        custom_slugs,
        vec![
            "custom:delegate-off".to_string(),
            "custom:delegate-on".to_string()
        ]
    );
    assert!(disabled_builtins.is_empty());

    hydrate(&[]);
}

#[test]
fn host_tools_agent_also_withholds_the_delegation_group() {
    // `start_agent` is the third door into the room `fs/*` and
    // `terminal/*` open: it has codeg spawn a SECOND agent, in codeg's
    // process tree under that agent's own policy, and relays its output
    // back. Without this gate a sandboxed agent that cannot read `.env`
    // itself just asks a sibling to read it, and the switch's promise is
    // false. This pins the exact boolean `inject_codeg_mcp` computes.
    let delegation_for = |enabled: bool, host_tools: HostToolsPolicy| {
        enabled && host_tools.hosts_channels()
    };
    assert!(delegation_for(true, HostToolsPolicy::Default));
    assert!(!delegation_for(true, HostToolsPolicy::Agent));
    // The settings toggle still wins when it is the one saying no.
    assert!(!delegation_for(false, HostToolsPolicy::Default));

    // With delegation the only enabled group, withholding it must skip the
    // companion entirely rather than launch it with an empty `--features`
    // (which `CompanionFeatures::parse` would see as absent and default
    // back to delegation-only — re-opening the hole).
    let mut flags = CompanionFeatureFlags {
        delegation: delegation_for(true, HostToolsPolicy::Agent),
        ..CompanionFeatureFlags::default()
    };
    assert_eq!(companion_features_arg(flags), None);

    // But the groups that only surface codeg's OWN state keep working —
    // they execute nothing on the user's machine, so withholding them
    // would cost function for no boundary.
    flags.ask = true;
    flags.feedback = true;
    assert_eq!(
        companion_features_arg(flags),
        Some("feedback,ask".to_string())
    );
}

// ─── companion_features_arg: inject/skip decision + --features value ──
//
// The companion now carries two independently-toggled tool groups. It is
// injected when EITHER is on, and the `--features` arg names exactly the
// enabled groups so the companion hides the rest. Crucially, feedback alone
// must still inject the companion (the historical delegation-only gate would
// have skipped it).
#[test]
fn companion_features_arg_inject_skip_decision() {
    let only = |f: fn(&mut CompanionFeatureFlags)| {
        let mut flags = CompanionFeatureFlags::default();
        f(&mut flags);
        companion_features_arg(flags)
    };
    // All off → no companion at all.
    assert_eq!(
        companion_features_arg(CompanionFeatureFlags::default()),
        None
    );
    // Delegation only.
    assert_eq!(
        only(|f| f.delegation = true),
        Some("delegation".to_string())
    );
    // The two tools of an agent that starts none, which are in the first group.
    assert_eq!(only(|f| f.agents = true), Some("agents".to_string()));
    // Feedback only — the decoupling: companion injected for feedback even
    // when delegation is off.
    assert_eq!(only(|f| f.feedback = true), Some("feedback".to_string()));
    // Ask only — likewise injects the companion on its own.
    assert_eq!(only(|f| f.ask = true), Some("ask".to_string()));
    // Sessions only — likewise injects the companion on its own.
    assert_eq!(only(|f| f.sessions = true), Some("sessions".to_string()));
    // Per-spawn tasks group: injects alone.
    assert_eq!(only(|f| f.tasks = true), Some("tasks".to_string()));
    // So does the per-spawn result group of a `codeg-cli` run's root.
    assert_eq!(only(|f| f.result = true), Some("result".to_string()));
    // Each chat-authoring group injects the companion on its own too, so a
    // user who only wants "create a task from chat" still gets the tool.
    assert_eq!(
        only(|f| f.automations = true),
        Some("automations".to_string())
    );
    assert_eq!(only(|f| f.taskboard = true), Some("taskboard".to_string()));
    // The browser group too — a user who only shares browser tabs still
    // gets a companion.
    assert_eq!(only(|f| f.browser = true), Some("browser".to_string()));
    // All on → comma-joined, in the order the companion parses.
    assert_eq!(
        companion_features_arg(CompanionFeatureFlags {
            delegation: true,
            agents: true,
            feedback: true,
            ask: true,
            sessions: true,
            tasks: true,
            result: true,
            automations: true,
            taskboard: true,
            personal_agent: true,
            browser: true,
            browser_eval: true,
            computer: true,
            computer_launch: true,
            computer_clipboard: true,
        }),
        Some(
            "delegation,feedback,ask,sessions,tasks,result,automations,taskboard,\
             personal_agent,browser,browser_eval,computer,computer_launch,computer_clipboard"
                .to_string()
        )
    );
    // The personal agent's group injects the companion on its own.
    assert_eq!(
        only(|f| f.personal_agent = true),
        Some("personal_agent".to_string())
    );
    assert_eq!(only(|f| f.computer_clipboard = true), None);
    // Computer use alone still gets a companion.
    assert_eq!(only(|f| f.computer = true), Some("computer".to_string()));
    // Its launch switch never travels on its own.
    assert_eq!(only(|f| f.computer_launch = true), None);
    // `browser_eval` never travels on its own: the companion requires both
    // tokens, and a lone one in an agent's MCP config would read as if it
    // granted something.
    assert_eq!(only(|f| f.browser_eval = true), None);
    assert_eq!(
        only(|f| {
            f.browser = true;
            f.browser_eval = true;
        }),
        Some("browser,browser_eval".to_string())
    );
}
