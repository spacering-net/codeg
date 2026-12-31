//! Antigravity tests.

use super::*;
// The launch, tool and turn helpers moved into the Antigravity dialect.
use crate::acp::dialect::antigravity::antigravity_turn_compaction;
use crate::acp::dialect::antigravity::launch::*;
use crate::acp::dialect::antigravity::tools::{antigravity_launch_ack, AntigravityMemory};
use crate::agents::home_view;

/// Whether `agent_type`'s connection bridges `interaction_<hex>` questions,
/// read the way `run_connection` pins it: the dialect's flag, else the
/// adapter's own name for a custom agent the family table cannot place.
fn bridges_interactions(
    agent_type: AgentType,
    agent_info: Option<&agent_client_protocol::schema::v1::Implementation>,
) -> bool {
    crate::acp::dialect::dialect_for(agent_type).handshake_flag(
        crate::acp::dialect::HandshakeFlag::BridgesInteractionQuestions,
        agent_type,
        None,
    ) || speaks_antigravity_interactions(agent_type, agent_info)
}

#[test]
fn native_antigravity_tasks_follow_the_running_adapter() {
    use agent_client_protocol::schema::v1::Implementation;
    assert!(native_antigravity_task_store(Some(&Implementation::new(
        "Antigravity ACP Server", "1.5.13"
    ))));
    assert!(!native_antigravity_task_store(Some(&Implementation::new(
        "antigravity-acp", "1.5.0"
    ))));
    assert!(!native_antigravity_task_store(None));
}

#[test]
fn antigravity_interactions_follow_the_running_adapter_name() {
    use agent_client_protocol::schema::v1::Implementation;
    let agy = Implementation::new(ANTIGRAVITY_ACP_AGENT_NAME, "1.4.1");
    let custom = AgentType::Custom("antigravity-b");
    // The built-in agent needs no proof, as before: its dialect says so.
    assert!(bridges_interactions(AgentType::Antigravity, None));
    assert!(bridges_interactions(AgentType::Antigravity, Some(&agy)));
    // A custom registration of the same adapter.
    assert!(speaks_antigravity_interactions(custom, Some(&agy)));
    assert!(bridges_interactions(custom, Some(&agy)));
    // Any other custom adapter, or one that reports nothing, is left alone:
    // `interaction_` is not a reserved prefix.
    assert!(!speaks_antigravity_interactions(custom, None));
    assert!(!bridges_interactions(custom, None));
    for name in [
        "acme-acp",
        "antigravity",
        "antigravity-acp-fork",
        "agy_acp_server",
    ] {
        let other = Implementation::new(name, "1.4.1");
        assert!(
            !speaks_antigravity_interactions(custom, Some(&other)),
            "{name}"
        );
    }
    // A built-in type is never let in by what its adapter reports.
    assert!(!speaks_antigravity_interactions(
        AgentType::Codex,
        Some(&agy)
    ));
    assert!(!bridges_interactions(AgentType::Codex, Some(&agy)));
}

fn antigravity_runtime(method: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(
        ANTIGRAVITY_AUTH_METHOD_ENV.to_string(),
        method.to_string(),
    )])
}

#[test]
fn antigravity_env_policy_scrubs_credentials_the_chosen_method_does_not_use() {
    // Browser login: a GEMINI_API_KEY (or the Agent Platform trio)
    // inherited from the developer's shell must be cleared, or the server
    // silently authenticates as something the user did not pick.
    let mut env = vec![
        ("PATH".to_string(), "/usr/bin".to_string()),
        ("GEMINI_API_KEY".to_string(), "leaked".to_string()),
        ("GOOGLE_CLOUD_PROJECT".to_string(), "stale".to_string()),
    ];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("oauth-personal"));
    for key in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_CLOUD_PROJECT"] {
        let hits: Vec<_> = env.iter().filter(|(k, _)| k == key).collect();
        assert_eq!(hits.len(), 1, "{key} must appear exactly once");
        assert!(hits[0].1.is_empty(), "{key} must be cleared for env_remove");
    }
    assert!(env.iter().any(|(k, v)| k == "PATH" && v == "/usr/bin"));

    // gemini-api-key keeps its own credential and clears the rest.
    let mut env = vec![
        ("GEMINI_API_KEY".to_string(), "real-key".to_string()),
        ("GOOGLE_API_KEY".to_string(), "leaked".to_string()),
    ];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("gemini-api-key"));
    assert!(env
        .iter()
        .any(|(k, v)| k == "GEMINI_API_KEY" && v == "real-key"));
    assert!(env.iter().any(|(k, v)| k == "GOOGLE_API_KEY" && v.is_empty()));

    // Agent Platform keeps the GOOGLE_* trio, drops GEMINI_API_KEY.
    let mut env = vec![
        ("GOOGLE_CLOUD_PROJECT".to_string(), "p".to_string()),
        ("GOOGLE_CLOUD_LOCATION".to_string(), "global".to_string()),
        ("GEMINI_API_KEY".to_string(), "leaked".to_string()),
    ];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("agent-platform"));
    assert!(env.iter().any(|(k, v)| k == "GOOGLE_CLOUD_PROJECT" && v == "p"));
    assert!(env
        .iter()
        .any(|(k, v)| k == "GOOGLE_CLOUD_LOCATION" && v == "global"));
    assert!(env.iter().any(|(k, v)| k == "GEMINI_API_KEY" && v.is_empty()));

    // A row saved as Gemini Enterprise (`oauth-business`) is Google
    // sign-in since agy 1.5.29, which reads no GOOGLE_CLOUD_* variable:
    // the project and location it stored are cleared too.
    let mut env = vec![
        ("GOOGLE_CLOUD_PROJECT".to_string(), "corp-proj".to_string()),
        ("GOOGLE_CLOUD_LOCATION".to_string(), "us-central1".to_string()),
        ("GEMINI_API_KEY".to_string(), "leaked".to_string()),
        ("GOOGLE_API_KEY".to_string(), "leaked-google".to_string()),
    ];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("oauth-business"));
    for key in ANTIGRAVITY_CREDENTIAL_ENV_VARS {
        let values: Vec<_> = env
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(values, vec![""], "{key}");
    }
}

#[test]
fn antigravity_translates_gemini_home_to_the_cli_flag() {
    let runtime = BTreeMap::from([("GEMINI_HOME".to_string(), "/srv/agy".to_string())]);
    assert_eq!(
        antigravity_gemini_dir_arg_with_inherited(&runtime, None).as_deref(),
        Some("/srv/agy")
    );

    // `~` 按子进程的家目录变量展开，与历史解析器一致。`child_home_dir` 在
    // Windows 读 USERPROFILE，且拒绝非绝对路径——`/srv` 在 Windows 上没有
    // 盘符，不算绝对路径，所以 Windows 夹具要带盘符（同 file_system_runtime
    // 测试里的 CHILD_HOME_FIXTURE）。
    #[cfg(windows)]
    const CHILD_HOME: (&str, &str) = ("USERPROFILE", r"C:\srv");
    #[cfg(not(windows))]
    const CHILD_HOME: (&str, &str) = ("HOME", "/srv");
    let tilde = BTreeMap::from([
        (CHILD_HOME.0.to_string(), CHILD_HOME.1.to_string()),
        ("GEMINI_HOME".to_string(), "~/agy".to_string()),
    ]);
    let tilde_expected = PathBuf::from(CHILD_HOME.1).join("agy");
    assert_eq!(
        antigravity_gemini_dir_arg_with_inherited(&tilde, None).as_deref(),
        Some(tilde_expected.to_string_lossy().as_ref())
    );

    // 父进程继承的 GEMINI_HOME 也会转换为 `--gemini-dir`，防止目录分裂。
    assert_eq!(
        antigravity_gemini_dir_arg_with_inherited(
            &BTreeMap::new(),
            Some(std::ffi::OsString::from("/inherited/agy")),
        )
        .as_deref(),
        Some("/inherited/agy")
    );

    // runtime_env 显式设为空串表示清除，不再继承父进程 GEMINI_HOME。
    let cleared = BTreeMap::from([("GEMINI_HOME".to_string(), String::new())]);
    assert_eq!(
        antigravity_gemini_dir_arg_with_inherited(
            &cleared,
            Some(std::ffi::OsString::from("/inherited/agy")),
        ),
        None
    );

    assert_eq!(
        antigravity_gemini_dir_arg_with_inherited(&BTreeMap::new(), None),
        None
    );

    // 必须用空字符串占位以触发 `env_remove("GEMINI_HOME")`，连父进程继承值也一并屏蔽。
    let mut env = vec![
        ("HOME".to_string(), "/srv".to_string()),
        ("GEMINI_HOME".to_string(), "/srv/agy".to_string()),
    ];
    apply_antigravity_env_policy(&mut env, &runtime);
    let gemini_home_entries: Vec<_> = env.iter().filter(|(k, _)| k == "GEMINI_HOME").collect();
    assert_eq!(gemini_home_entries.len(), 1);
    assert!(gemini_home_entries[0].1.is_empty());
    assert!(env.iter().any(|(key, _)| key == "HOME"));

    // 迁移目标目录解析需与 `--gemini-dir` 规则保持完全一致。
    assert_eq!(
        resolve_antigravity_launch_gemini_home_with_inherited(&runtime, None),
        Some(PathBuf::from("/srv/agy"))
    );
    assert_eq!(
        resolve_antigravity_launch_gemini_home_with_inherited(&tilde, None),
        Some(tilde_expected)
    );
    assert_eq!(
        resolve_antigravity_launch_gemini_home_with_inherited(
            &BTreeMap::new(),
            Some(std::ffi::OsString::from("/inherited/agy")),
        ),
        Some(PathBuf::from("/inherited/agy"))
    );
    let cleared_home = PathBuf::from(CHILD_HOME.1).join("user");
    let cleared_with_home = BTreeMap::from([
        (
            CHILD_HOME.0.to_string(),
            cleared_home.to_string_lossy().into_owned(),
        ),
        ("GEMINI_HOME".to_string(), String::new()),
    ]);
    assert_eq!(
        resolve_antigravity_launch_gemini_home_with_inherited(
            &cleared_with_home,
            Some(std::ffi::OsString::from("/inherited/agy")),
        ),
        Some(cleared_home.join(".gemini"))
    );
}

#[test]
fn antigravity_non_interactive_auth_method_matches_configured_credentials() {
    let key_env = BTreeMap::from([
        (
            ANTIGRAVITY_AUTH_METHOD_ENV.to_string(),
            "gemini-api-key".to_string(),
        ),
        ("GEMINI_API_KEY".to_string(), "AIza-test".to_string()),
    ]);
    assert_eq!(
        antigravity_non_interactive_auth_method_for_env(&key_env),
        Some("gemini-api-key")
    );

    let missing_key = antigravity_runtime("gemini-api-key");
    assert_eq!(antigravity_non_interactive_auth_method_for_env(&missing_key), None);

    let ap_env = BTreeMap::from([
        (
            ANTIGRAVITY_AUTH_METHOD_ENV.to_string(),
            "agent-platform".to_string(),
        ),
        ("GOOGLE_CLOUD_PROJECT".to_string(), "proj".to_string()),
        ("GOOGLE_CLOUD_LOCATION".to_string(), "global".to_string()),
    ]);
    assert_eq!(
        antigravity_non_interactive_auth_method_for_env(&ap_env),
        Some("agent-platform")
    );

    assert_eq!(
        antigravity_non_interactive_auth_method_for_env(&antigravity_runtime("oauth-personal")),
        None
    );
}

/// Switching the panel back to Google sign-in must re-`authenticate`
/// when the CLI's cached state still names an API-key method, and only
/// then. A row saved as Gemini Enterprise is Google sign-in (agy 1.5.29),
/// and so is a cached `oauth-business` or `terminal-login` to the CLI.
#[test]
fn antigravity_reauthenticates_google_only_when_the_cached_method_differs() {
    for runtime in [
        antigravity_runtime("oauth-personal"),
        antigravity_runtime("oauth-business"),
    ] {
        for cached in ["gemini-api-key", "agent-platform", "vertex-ai"] {
            assert_eq!(
                antigravity_oauth_switch_auth_method(&runtime, Some(cached)),
                Some("oauth-personal"),
                "{cached}"
            );
        }
        for cached in [
            None,
            Some(""),
            Some("oauth-personal"),
            Some(" oauth-personal "),
            Some("oauth-business"),
            Some("terminal-login"),
        ] {
            assert_eq!(
                antigravity_oauth_switch_auth_method(&runtime, cached),
                None,
                "{cached:?}"
            );
        }
    }
    // API-key methods and legacy rows are not this function's business.
    for runtime in [
        antigravity_runtime("gemini-api-key"),
        antigravity_runtime("agent-platform"),
        BTreeMap::new(),
    ] {
        assert_eq!(
            antigravity_oauth_switch_auth_method(&runtime, Some("gemini-api-key")),
            None
        );
    }
}

#[test]
fn antigravity_reads_the_cli_cached_auth_method() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(read_antigravity_cached_auth_method(root.path()), None);
    let cache = root.path().join("antigravity-cli").join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("acp-auth-state.json"), r#"{"methodId":"gemini-api-key"}"#)
        .unwrap();
    assert_eq!(
        read_antigravity_cached_auth_method(root.path()).as_deref(),
        Some("gemini-api-key")
    );
    std::fs::write(cache.join("acp-auth-state.json"), "not json").unwrap();
    assert_eq!(read_antigravity_cached_auth_method(root.path()), None);

    // End to end through the launch's own Gemini-home resolution.
    std::fs::write(cache.join("acp-auth-state.json"), r#"{"methodId":"gemini-api-key"}"#)
        .unwrap();
    let mut runtime = antigravity_runtime("oauth-personal");
    runtime.insert(
        "GEMINI_HOME".to_string(),
        root.path().to_string_lossy().into_owned(),
    );
    assert_eq!(
        antigravity_handshake_auth_method_for_env(&runtime),
        Some("oauth-personal")
    );
}

/// A gateway launch carries no Google credential, whatever the panel
/// recorded: next to `GEMINI_API_KEY` the CLI sends the turn to Google.
#[test]
fn antigravity_gateway_launch_clears_every_google_credential() {
    for method in [
        Some("gemini-api-key"),
        Some("agent-platform"),
        Some("oauth-business"),
        None,
    ] {
        let mut runtime = method.map(antigravity_runtime).unwrap_or_default();
        runtime.insert(
            ANTIGRAVITY_GATEWAY_URL_ENV.into(),
            "https://gw/gemini".into(),
        );
        runtime.insert("AGY_LLM_GATEWAY_API_KEY".into(), "sk-gw".into());
        let mut env: Vec<(String, String)> = runtime
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(
                ANTIGRAVITY_CREDENTIAL_ENV_VARS
                    .iter()
                    .map(|k| (k.to_string(), "set".into())),
            )
            .collect();
        apply_antigravity_env_policy(&mut env, &runtime);
        for key in ANTIGRAVITY_CREDENTIAL_ENV_VARS {
            let values: Vec<_> = env
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(values, vec![""], "{key} for {method:?}");
        }
        for (key, value) in [
            (ANTIGRAVITY_GATEWAY_URL_ENV, "https://gw/gemini"),
            ("AGY_LLM_GATEWAY_API_KEY", "sk-gw"),
        ] {
            assert!(env.iter().any(|(k, v)| k == key && v == value), "{key}");
        }
    }

    // A blank URL is no gateway: the method's own rules apply.
    let mut runtime = antigravity_runtime("gemini-api-key");
    runtime.insert(ANTIGRAVITY_GATEWAY_URL_ENV.into(), "  ".into());
    let mut env = vec![("GEMINI_API_KEY".to_string(), "real-key".to_string())];
    apply_antigravity_env_policy(&mut env, &runtime);
    assert!(env
        .iter()
        .any(|(k, v)| k == "GEMINI_API_KEY" && v == "real-key"));
}

/// A gateway launch signs nothing in, except to move the CLI's cached
/// method off one that would send the turn to Google or refuse the
/// session — and never with the method the panel recorded.
#[test]
fn antigravity_gateway_launch_authenticates_only_to_leave_another_cached_method() {
    // The CLI reads a cached `oauth-business` or `terminal-login` as
    // Google sign-in, which a gateway launch keeps (measured on 1.5.30).
    for cached in [
        None,
        Some(""),
        Some("oauth-personal"),
        Some(" oauth-personal "),
        Some("oauth-business"),
        Some("terminal-login"),
    ] {
        assert_eq!(antigravity_gateway_auth_method(cached), None, "{cached:?}");
    }
    for cached in ["gemini-api-key", "agent-platform", "vertex-ai"] {
        assert_eq!(
            antigravity_gateway_auth_method(Some(cached)),
            Some("oauth-personal"),
            "{cached}"
        );
    }

    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("antigravity-cli").join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let state = cache.join("acp-auth-state.json");
    for (method, cached, expected) in [
        // The API-key method would otherwise always authenticate itself.
        ("gemini-api-key", r#"{"methodId":"oauth-personal"}"#, None),
        (
            "gemini-api-key",
            r#"{"methodId":"gemini-api-key"}"#,
            Some("oauth-personal"),
        ),
        // A row saved as Gemini Enterprise is Google sign-in.
        ("oauth-business", r#"{"methodId":"oauth-personal"}"#, None),
        (
            "agent-platform",
            r#"{"methodId":"agent-platform"}"#,
            Some("oauth-personal"),
        ),
    ] {
        std::fs::write(&state, cached).unwrap();
        let mut runtime = antigravity_runtime(method);
        runtime.insert(
            "GEMINI_HOME".into(),
            root.path().to_string_lossy().into_owned(),
        );
        runtime.insert("GEMINI_API_KEY".into(), "AIza".into());
        runtime.insert("GOOGLE_CLOUD_PROJECT".into(), "p".into());
        runtime.insert("GOOGLE_CLOUD_LOCATION".into(), "global".into());
        runtime.insert(
            ANTIGRAVITY_GATEWAY_URL_ENV.into(),
            "https://gw/gemini".into(),
        );
        assert_eq!(
            antigravity_handshake_auth_method_for_env(&runtime),
            expected,
            "{method} with {cached}"
        );
    }
}

/// A launch in a view opens the view and reads the method it used last there;
/// the CLI never sees where Codeg wrote that down.
#[test]
fn an_antigravity_launch_in_a_view_opens_the_view() {
    let root = tempfile::tempdir().unwrap();
    let (own, view) = (root.path().join("own"), root.path().join("view"));
    let cache = own.join("antigravity-cli").join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        cache.join("acp-auth-state.json"),
        r#"{"methodId":"gemini-api-key"}"#,
    )
    .unwrap();
    let mut runtime = antigravity_runtime("oauth-personal");
    runtime.insert("GEMINI_HOME".into(), own.to_string_lossy().into_owned());
    assert_eq!(
        antigravity_handshake_auth_method_for_env(&runtime),
        Some("oauth-personal"),
        "the folder's own method is another"
    );

    let view = view.to_string_lossy().into_owned();
    runtime.insert(home_view::LAUNCH_KEY.into(), view.clone());
    assert_eq!(antigravity_handshake_auth_method_for_env(&runtime), None);
    let mut at_gateway = runtime.clone();
    at_gateway.insert(ANTIGRAVITY_GATEWAY_URL_ENV.into(), "https://gw/v1".into());
    assert_eq!(antigravity_handshake_auth_method_for_env(&at_gateway), None);
    let mut args = vec!["acp".to_string()];
    antigravity_launch_args(&mut args, &runtime);
    assert_eq!(args, ["acp", "--gemini-dir", view.as_str()]);
    let mut merged: Vec<(String, String)> = runtime.clone().into_iter().collect();
    apply_antigravity_env_policy(&mut merged, &runtime);
    assert!(
        !merged.iter().any(|(name, _)| name == home_view::LAUNCH_KEY),
        "{merged:?}"
    );
}

/// A var the method READS but the panel did not store must still be cleared.
///
/// This is the whole Agent Platform choice: the method takes either a
/// `GOOGLE_API_KEY` or a project + location, and the server suppresses the
/// pair whenever the key is set — so the panel deletes `GOOGLE_API_KEY`
/// from the row when the field is left empty. A policy that only asked
/// "does this method read the var" left the slot open, and an inherited key
/// walked into it and outranked the project the user typed.
///
/// Note the shape this needs: the earlier cases all put the var IN `merged`
/// first, which is the one arrangement that cannot catch this — the bug was
/// about the var being absent.
#[test]
fn antigravity_env_policy_clears_a_kept_var_the_panel_left_empty() {
    // Exactly what the panel persists for "Agent Platform, no API key".
    let mut env = vec![
        ("GOOGLE_CLOUD_PROJECT".to_string(), "mine".to_string()),
        ("GOOGLE_CLOUD_LOCATION".to_string(), "global".to_string()),
    ];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("agent-platform"));
    let google_api_key: Vec<_> = env
        .iter()
        .filter(|(k, _)| k == "GOOGLE_API_KEY")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(
        google_api_key,
        vec![""],
        "an inherited GOOGLE_API_KEY would suppress the project the user filled in"
    );
    // The credentials the panel DID store are untouched.
    assert!(env.iter().any(|(k, v)| k == "GOOGLE_CLOUD_PROJECT" && v == "mine"));
    assert!(env
        .iter()
        .any(|(k, v)| k == "GOOGLE_CLOUD_LOCATION" && v == "global"));

    // Same rule for the API-key method with an empty key field, and for a
    // whitespace-only value — the panel trims before storing, so a blank
    // here is a leftover rather than a credential.
    let mut env = vec![("GEMINI_API_KEY".to_string(), "   ".to_string())];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("gemini-api-key"));
    assert!(env.iter().any(|(k, v)| k == "GEMINI_API_KEY" && v.is_empty()));
}

#[test]
fn antigravity_env_policy_leaves_unrecorded_and_unknown_methods_alone() {
    // Legacy rows (no recorded method) and a garbage value must not have
    // an operator-provided container env scrubbed out from under them;
    // 仅附加 `GEMINI_HOME=""` 以触发 `env_remove`，避免父进程该变量导致 `agy acp` 失败。
    for runtime in [BTreeMap::new(), antigravity_runtime("not-a-method")] {
        let mut env = vec![("GEMINI_API_KEY".to_string(), "operator".to_string())];
        apply_antigravity_env_policy(&mut env, &runtime);
        let mut expected = vec![
            ("GEMINI_API_KEY".to_string(), "operator".to_string()),
            ("GEMINI_HOME".to_string(), String::new()),
        ];
        // An inherited gateway is stripped all the same.
        expected.extend(
            ANTIGRAVITY_GATEWAY_ENV_VARS
                .iter()
                .map(|k| (k.to_string(), String::new())),
        );
        assert_eq!(env, expected);
    }
}

/// With no gateway on the launch, a gateway the codeg process only
/// inherited is stripped; one the row sets is the user's and stays.
#[test]
fn antigravity_launch_without_a_gateway_strips_an_inherited_one() {
    let mut env = vec![("PATH".to_string(), "/usr/bin".to_string())];
    apply_antigravity_env_policy(&mut env, &antigravity_runtime("oauth-personal"));
    for key in ANTIGRAVITY_GATEWAY_ENV_VARS {
        let values: Vec<_> = env
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(values, vec![""], "{key}");
    }

    let mut runtime = antigravity_runtime("oauth-personal");
    runtime.insert("AGY_LLM_GATEWAY_MODELS".into(), "a-low,a-high".into());
    let mut env = vec![(
        "AGY_LLM_GATEWAY_MODELS".to_string(),
        "a-low,a-high".to_string(),
    )];
    apply_antigravity_env_policy(&mut env, &runtime);
    assert!(env
        .iter()
        .any(|(k, v)| k == "AGY_LLM_GATEWAY_MODELS" && v == "a-low,a-high"));
    assert!(env
        .iter()
        .any(|(k, v)| k == ANTIGRAVITY_GATEWAY_URL_ENV && v.is_empty()));
}

/// agy tells a dead executor as ONE reply chunk: only a whole chunk among
/// the turn's last few is the echo the failure line replaces — words
/// merely inside a longer chunk, or another agent's chunks, are not.
#[test]
fn only_a_whole_antigravity_chunk_counts_as_the_echoed_account() {
    use agent_client_protocol::schema::v1::ContentChunk;
    let chunk = |text: &str| SessionUpdate::AgentMessageChunk(ContentChunk::new(text.into()));

    let failure = |text: &str, told: &str| crate::parsers::antigravity::TurnFailure {
        text: text.into(),
        told: told.into(),
        category: "access",
        transient: None,
    };
    let refused = failure("Not eligible.", "Error 403, Message: Not eligible.");

    let mut probe = TurnOutputProbe::new(0);
    probe.note_update(AgentType::ClaudeCode, &chunk("Not eligible."));
    assert_eq!(probe.told(&refused), None);

    probe.note_update(AgentType::Antigravity, &chunk("Let me look. Not eligible."));
    assert_eq!(probe.told(&refused), None);
    probe.note_update(AgentType::Antigravity, &chunk("Not eligible."));
    probe.note_update(AgentType::Antigravity, &chunk("\n\nSources: x"));
    assert_eq!(probe.told(&refused), Some("Not eligible."));
    assert_eq!(probe.told(&failure("", "")), None);

    for _ in 0..ANTIGRAVITY_CHUNKS_KEPT {
        probe.note_update(AgentType::Antigravity, &chunk("more"));
    }
    assert_eq!(probe.told(&refused), None, "only the tail is kept");

    // `agy acp`: the stored words behind a mark. The same words without
    // it are the model's.
    probe.note_update(
        AgentType::Antigravity,
        &chunk("Error 403, Message: Not eligible."),
    );
    assert_eq!(probe.told(&refused), None);
    probe.note_update(
        AgentType::Antigravity,
        &chunk("\n⚠ Error 403, Message: Not eligible.\n"),
    );
    assert_eq!(
        probe.told(&refused),
        Some("⚠ Error 403, Message: Not eligible.")
    );

    // Behind its own sentence agy puts the raw error (1.6.3, verbatim but
    // for the error) or an appeal link.
    let own = "Our servers are experiencing high traffic right now, please try again in a \
               minute.";
    let busy = failure(own, own);
    assert_eq!(probe.told(&busy), None);
    let told = format!("⚠ {own} (agent executor error: Error 503, Message: Busy.)");
    probe.note_update(AgentType::Antigravity, &chunk(&format!("\n{told}\n")));
    assert_eq!(probe.told(&busy), Some(told.as_str()));
}

// agy 1.5.26 loads client MCP servers lazily unless the entry opts out;
// codeg's own entry opts out, the user's are left to agy's default.
#[test]
fn antigravity_codeg_mcp_entry_is_forced_eager() {
    let mut servers = vec![stdio_server("codeg-mcp"), stdio_server("other")];
    keep_antigravity_codeg_mcp_eager(&mut servers);
    let wire = serde_json::to_value(&servers).unwrap();
    assert_eq!(
        wire[0].get("_meta"),
        Some(&serde_json::json!({ "antigravity": { "forceAllToolsEager": true } }))
    );
    assert!(wire[1].get("_meta").is_none_or(serde_json::Value::is_null));
}

/// Antigravity 1.4.0's selectors, as its live `session/new` lists them: one
/// row per model family, then the thinking level of the current one.
fn antigravity_family_options(model: &str, level: &str) -> Vec<SessionConfigOption> {
    serde_json::from_value(serde_json::json!([
        {
            "type": "select",
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": model,
            "options": [
                {"value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash"},
                {"value": "gemini-3.5-flash", "name": "Gemini 3.5 Flash"},
                {"value": "gemini-3.1-pro", "name": "Gemini 3.1 Pro"},
            ],
        },
        {
            "type": "select",
            "id": "thinking_level",
            "name": "Thinking Level",
            "category": "thought_level",
            "currentValue": level,
            "options": [
                {"value": "low", "name": "Low"},
                {"value": "medium", "name": "Medium"},
                {"value": "high", "name": "High"},
            ],
        },
    ]))
    .expect("parses")
}

/// The flat `models` the same 1.4.0 answer keeps for older clients: every
/// thinking-level variant, the ids 1.3.0's model selector listed.
fn antigravity_session_models() -> serde_json::Value {
    let variants: Vec<serde_json::Value> = [
        "gemini-3.8-flash-high",
        "gemini-3.8-flash-low",
        "gemini-3.5-flash-high",
        "gemini-3.1-pro-high",
        "gemini-3.1-pro-low",
    ]
    .iter()
    .map(|id| serde_json::json!({"modelId": id, "name": id}))
    .collect();
    serde_json::json!({
        "currentModelId": "gemini-3.8-flash-high",
        "availableModels": variants,
    })
}

/// A model saved under Antigravity 1.3.0 is a thinking-level variant that
/// 1.4.0's selector no longer lists, but the flat list beside it does, and
/// the agent maps it onto its family and level itself.
#[test]
fn only_antigravity_replays_a_model_its_flat_list_still_offers() {
    let options = antigravity_family_options("gemini-3.8-flash", "high");
    let (model, level) = (&options[0], &options[1]);
    let models = antigravity_session_models();
    let saved = "gemini-3.1-pro-high";

    assert!(config_option_rejects_value(model, saved));
    assert!(session_model_list_offers(
        AgentType::Antigravity,
        model,
        saved,
        Some(&models)
    ));
    // A value neither list names stays screened out.
    assert!(!session_model_list_offers(
        AgentType::Antigravity,
        model,
        "gemini-2.5-pro",
        Some(&models)
    ));
    // So does every pick when no flat list was captured (`session/load`).
    assert!(!session_model_list_offers(
        AgentType::Antigravity,
        model,
        saved,
        None
    ));
    // Only the model selector.
    assert!(!session_model_list_offers(
        AgentType::Antigravity,
        level,
        saved,
        Some(&models)
    ));
    // Only Antigravity: every other agent keeps the screen.
    for agent in [
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::OpenCode,
        AgentType::Grok,
        AgentType::Custom("antigravity-acp"),
    ] {
        assert!(
            !session_model_list_offers(agent, model, saved, Some(&models)),
            "{agent:?}"
        );
    }
}

// ---- OpenCode 2.2.0 live wire -------------------------------------------
//
// The frames below are what `opencode acp` 2.2.0 put on the wire when driven
// over stdio by a scripted model (task 443 capture; only the sandbox paths
// are shortened to `/w`). Each test feeds them, in order, through
// `emit_conversation_update` on one connection's state.

/// agy 1.5.20's native tools, as a real `agy acp` run sent them: titled
/// "Run <name>" with the bare name beside it, a sub-agent's calls on the
/// parent's session under `<child>:` ids, every result opening with the
/// harness's clock lines. Live they get what a reload gives them: the
/// bare name, the Agent card (input in its keys, the child named once the
/// launch is on disk), the child's calls nested in it, clean output.
/// agy 1.5.20 runs `/compact` with one `usage_update` and `end_turn`; the
/// trajectory's `CHECKPOINT` step is what turns that from an "only status
/// updates" failure into the compaction card (issue #1382).
#[tokio::test]
async fn an_antigravity_compact_turn_is_a_compaction_card_not_an_empty_turn() {
    const SESSION: &str = "7f1c2a10-6a9e-4c1b-9d55-0b9e3f4d2c11";
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-agy".to_string(),
        AgentType::Antigravity,
        None,
        "win".to_string(),
        None,
    )));
    state.write().await.antigravity_sessions_dir = Some(dir.path().to_path_buf());
    let started_at_ms = 1_700_000_000_000;
    // Nothing on disk yet: no card.
    assert!(antigravity_turn_compaction(&state, SESSION, started_at_ms)
        .await
        .is_none());

    crate::parsers::antigravity::write_test_compaction_round(
        dir.path(),
        SESSION,
        1_700_000_000,
    );
    let card = antigravity_turn_compaction(&state, SESSION, started_at_ms)
        .await
        .expect("the turn compacted");
    match &card {
        AcpEvent::ToolCall {
            tool_call_id,
            status,
            meta,
            ..
        } => {
            assert_eq!(tool_call_id, &format!("antigravity:{SESSION}:1:compaction"));
            assert_eq!(status, "completed");
            assert_eq!(
                meta.as_ref().map(|m| &m["contextCompaction"]),
                Some(&serde_json::json!({ "version": 1 }))
            );
        }
        other => panic!("expected a compaction card, got {other:?}"),
    }
    // A turn that began after that round is not the one that compacted.
    assert!(
        antigravity_turn_compaction(&state, SESSION, started_at_ms + 1_000)
            .await
            .is_none()
    );

    // The turn the card stands for reads as a clean `end_turn`; the same
    // turn without it was the reported "only status updates" failure.
    let mut probe = TurnOutputProbe::new(0);
    probe.note_update(
        AgentType::Antigravity,
        &serde_json::from_value::<SessionUpdate>(serde_json::json!({
            "sessionUpdate": "usage_update", "used": 11030, "size": 1048576
        }))
        .unwrap(),
    );
    let stderr = StderrTail::new();
    let (reason, report) = finish_turn_reason(&probe, "end_turn", &stderr);
    assert_eq!(reason, "empty");
    assert_eq!(report.map(|r| r.cause), Some(EmptyTurnCause::MetadataOnly));
    probe.saw_agent_output = true;
    assert_eq!(
        finish_turn_reason(&probe, "end_turn", &stderr).0,
        "end_turn"
    );
}

#[tokio::test]
async fn antigravity_native_tools_render_as_their_history_twins() {
    const SESSION: &str = "2ba66639-f43d-4b2e-9729-1c0510243c6d";
    const CHILD: &str = "d7ec694e-3ab4-4496-865b-a202a88d0eac";
    const LAUNCH: &str = "call_4151712681099565128";
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-agy".to_string(),
        AgentType::Antigravity,
        None,
        "win".to_string(),
        None,
    )));
    {
        let mut s = state.write().await;
        s.external_id = Some(SESSION.to_string());
        s.antigravity_sessions_dir = Some(dir.path().to_path_buf());
    }
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let steps = serde_json::json!({"steps":[{"status":"in_progress","title":"Investigate files"}]});
    let invoke = serde_json::json!({"Model":"flash","Prompt":"List the files","Role":"File Researcher","TypeName":"research"});
    let read = serde_json::json!({"Path":"/tmp/agyprobe/ws/README.md"});
    let child_call = format!("{CHILD}:call_12757491812022625554");
    let ls = serde_json::json!({"CommandLine":"ls -la","WaitMsBeforeAsync":5000,"toolSummary":"List files"});
    let frames = [
        serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"call_steps","name":"update_steps","args":steps,"status":"in_progress","kind":"other","title":"Run update_steps","rawInput":steps}),
        serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":"call_steps","name":"update_steps","args":steps,"status":"completed","kind":"other","title":"Run update_steps","rawInput":steps}),
        serde_json::json!({"sessionUpdate":"tool_call","toolCallId":LAUNCH,"name":"invoke_subagent","args":invoke,"status":"in_progress","kind":"other","title":"Run invoke_subagent","rawInput":invoke}),
        serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"call_read","name":"read_file","args":read,"status":"in_progress","kind":"read","title":"File ../../../../tmp/agyprobe/ws/README.md","rawInput":read,"locations":[{"path":"/tmp/agyprobe/ws/README.md"}]}),
    ];
    for (round, batch) in [
        frames.to_vec(),
        // The launch's result lands on disk before its completion frame.
        vec![serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":LAUNCH,"name":"invoke_subagent","args":invoke,"status":"completed","kind":"other","title":"Run invoke_subagent","rawInput":invoke})],
        vec![
            serde_json::json!({"sessionUpdate":"tool_call","toolCallId":child_call,"name":"run_command","args":ls,"status":"pending","kind":"execute","title":"ls -la","rawInput":ls}),
            serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":child_call,"name":"run_command","args":ls,"status":"completed","kind":"execute","title":"ls -la","rawInput":ls,
                "rawOutput":{"output":"Created At: 2026-11-30T10:50:19+08:00\nCompleted At: 2026-11-30T10:50:20+08:00\nCommand exited with code 0.\n\nCommand output:\nREADME.md\nmain.py\n","exit_code":0}}),
        ],
    ]
    .into_iter()
    .enumerate()
    {
        if round == 1 {
            crate::parsers::antigravity::write_test_subagent_launch(dir.path(), SESSION, LAUNCH, CHILD);
        }
        for frame in batch {
            let update: SessionUpdate =
                serde_json::from_value(frame).expect("agy 1.5.20 wire shape");
            emit_conversation_update(
                &state,
                &EventEmitter::Noop,
                AgentType::Antigravity,
                update,
                Some("/w"),
                &mut cache,
                &mut cb,
            )
            .await;
        }
    }
    let events: Vec<AcpEvent> = state
        .read()
        .await
        .in_process_events_after(0)
        .map(|events| events.iter().map(|e| e.payload.clone()).collect())
        .unwrap_or_default();
    let of = |id: &str| -> Vec<&AcpEvent> {
        events
            .iter()
            .filter(|e| match e {
                AcpEvent::ToolCall { tool_call_id, .. }
                | AcpEvent::ToolCallUpdate { tool_call_id, .. } => tool_call_id == id,
                _ => false,
            })
            .collect()
    };
    let title = |e: &AcpEvent| match e {
        AcpEvent::ToolCall { title, .. } => Some(title.clone()),
        AcpEvent::ToolCallUpdate { title, .. } => title.clone(),
        _ => None,
    };

    let steps_events = of("call_steps");
    assert_eq!(steps_events.len(), 2, "{steps_events:#?}");
    for event in &steps_events {
        assert_eq!(title(event).as_deref(), Some("update_steps"), "{event:?}");
    }

    // A file tool keeps agy's own title; its input takes the card's keys.
    let read_events = of("call_read");
    let AcpEvent::ToolCall {
        title: read_title,
        raw_input,
        ..
    } = read_events[0]
    else {
        panic!("read: {read_events:?}");
    };
    assert_eq!(read_title, "File ../../../../tmp/agyprobe/ws/README.md");
    let input: serde_json::Value = serde_json::from_str(raw_input.as_deref().unwrap()).unwrap();
    assert_eq!(input, serde_json::json!({"file_path":"/tmp/agyprobe/ws/README.md"}));

    let launch_events = of(LAUNCH);
    assert_eq!(launch_events.len(), 2, "{launch_events:#?}");
    for event in &launch_events {
        assert_eq!(title(event).as_deref(), Some("agent"), "{event:?}");
    }
    let AcpEvent::ToolCall { raw_input, .. } = launch_events[0] else {
        panic!("opening: {:?}", launch_events[0]);
    };
    let input: serde_json::Value = serde_json::from_str(raw_input.as_deref().unwrap()).unwrap();
    assert_eq!(
        input,
        serde_json::json!({"description":"File Researcher","prompt":"List the files","subagent_type":"research","model":"flash"})
    );
    // Marked from its opening frame (so it takes only the calls that name
    // it), the child named once the launch is on disk.
    assert_eq!(
        event_meta(launch_events[0]).expect("the opening frame marks the launch")
            ["antigravitySubagent"],
        serde_json::json!({})
    );
    assert_eq!(
        event_meta(launch_events[1]).expect("the completion names the child")
            ["antigravitySubagent"]["childSessionId"],
        CHILD
    );
    // agy completes the launch with no output; the card is told it runs on.
    let AcpEvent::ToolCallUpdate { raw_output, .. } = launch_events[1] else {
        panic!("completion: {:?}", launch_events[1]);
    };
    assert_eq!(
        raw_output.as_deref(),
        Some(crate::parsers::antigravity::SUBAGENT_LAUNCH_ACK)
    );
    // Only once: a repeated completion leaves the card's output alone.
    let memory = cb.dialect_state.get_or_default::<AntigravityMemory>();
    let mut again = None;
    antigravity_launch_ack(&state, memory, LAUNCH, true, true, &mut again).await;
    assert_eq!(again, None);
    // Nor does a first completion read after the watcher settled the card.
    state.write().await.apply_event(&AcpEvent::ToolCallUpdate {
        tool_call_id: "call_settled".into(),
        title: None,
        status: None,
        content: None,
        raw_input: None,
        raw_output: Some("[[codeg-background-task]]{}".into()),
        raw_output_append: None,
        locations: None,
        meta: None,
        images: None,
    });
    let memory = cb.dialect_state.get_or_default::<AntigravityMemory>();
    let mut first = None;
    antigravity_launch_ack(&state, memory, "call_settled", true, true, &mut first).await;
    assert_eq!(first, None);

    let child_events = of(&child_call);
    assert_eq!(child_events.len(), 2, "{child_events:#?}");
    for event in &child_events {
        assert_eq!(
            event_meta(event).expect("a child's frame names its launch")["codeg.parentToolCallId"],
            LAUNCH,
            "{event:?}"
        );
    }
    let AcpEvent::ToolCallUpdate { raw_output, .. } = child_events[1] else {
        panic!("completion: {:?}", child_events[1]);
    };
    let output: serde_json::Value =
        serde_json::from_str(raw_output.as_deref().unwrap()).unwrap();
    assert_eq!(output["output"], "README.md\nmain.py\n");
    assert_eq!(output["exit_code"], 0);
}

// ---- Antigravity 1.2's flattened MCP input ------------------------------

/// The `_meta` Antigravity puts on every MCP frame (`unwrap_mcp_tool_call`).
fn antigravity_mcp_meta(prompt: Option<&str>) -> serde_json::Value {
    let mut meta = serde_json::json!({
        "mcp": {"tool": "browser_navigate", "server": "codeg-mcp"},
        "is_mcp_tool_call": true,
    });
    if let Some(prompt) = prompt {
        meta["prompt"] = serde_json::json!(prompt);
    }
    meta
}

async fn antigravity_emitted_input(
    agent_type: AgentType,
    raw_input: serde_json::Value,
    meta: serde_json::Value,
) -> serde_json::Value {
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let (_, emitted, _, _) = pi_emit(
        agent_type,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_nav",
            "rawInput": raw_input,
            "_meta": meta,
        }),
    )
    .await;
    serde_json::from_str(emitted.as_deref().expect("raw_input")).unwrap()
}

/// 1.2 sends each MCP argument twice — flat, and inside `arguments` — with
/// the sentence moved to `_meta.prompt`. Both frame kinds carry it (the
/// opening `tool_call` and the in-progress update that reconciles a
/// permission prompt), and both must reach the card in the shape history
/// has, or the generic card lists every argument twice.
#[tokio::test]
async fn antigravity_mcp_input_folds_back_into_its_history_shape() {
    let arguments = serde_json::json!({"tabId": "t1", "url": "https://example.com/"});
    let mut wire_input = arguments.clone();
    wire_input["arguments"] = arguments.clone();
    for session_update in ["tool_call", "tool_call_update"] {
        let mut cache = ToolCallOutputCache::default();
        let mut cb = CodeBuddyLiveState::default();
        let mut wire = serde_json::json!({
            "sessionUpdate": session_update,
            "toolCallId": "call_nav",
            "status": "in_progress",
            "rawInput": wire_input,
            "_meta": antigravity_mcp_meta(Some("Opening the example page")),
        });
        if session_update == "tool_call" {
            wire["title"] = serde_json::json!("codeg-mcp_browser_navigate");
        }
        let (_, emitted, _, _) =
            pi_emit(AgentType::Antigravity, &mut cache, &mut cb, wire).await;
        let emitted: serde_json::Value =
            serde_json::from_str(emitted.as_deref().expect("raw_input")).unwrap();
        assert_eq!(
            emitted,
            serde_json::json!({
                "arguments": arguments,
                "prompt": "Opening the example page",
            }),
            "{session_update}"
        );
    }
}

/// Only an exact flattened copy on an MCP-marked Antigravity call is
/// folded; every other input reaches the card as sent.
#[tokio::test]
async fn antigravity_mcp_input_fold_leaves_every_other_input_alone() {
    let flattened = serde_json::json!({
        "arguments": {"task_id": "t-1"},
        "task_id": "t-1",
    });
    let cases = [
        // 1.1's own shape is the target already.
        (
            AgentType::Antigravity,
            serde_json::json!({"arguments": {"task_id": "t-1"}, "prompt": "Cancel it"}),
            antigravity_mcp_meta(None),
        ),
        // Not marked as MCP: an ordinary tool may have an `arguments` key.
        (
            AgentType::Antigravity,
            flattened.clone(),
            serde_json::json!({"is_mcp_tool_call": false}),
        ),
        // A tool's own `arguments` argument overwrites the wrapper
        // upstream, so the object under that key is not a copy of the rest.
        (
            AgentType::Antigravity,
            serde_json::json!({"arguments": {"depth": 2}, "task_id": "t-1"}),
            antigravity_mcp_meta(Some("Inspect it")),
        ),
        // A near-copy is not a copy.
        (
            AgentType::Antigravity,
            serde_json::json!({"arguments": {"task_id": "t-1"}, "task_id": "t-2"}),
            antigravity_mcp_meta(Some("Cancel it")),
        ),
        // The same bytes from another agent.
        (
            AgentType::Codex,
            flattened.clone(),
            antigravity_mcp_meta(Some("Cancel it")),
        ),
    ];
    for (agent_type, raw_input, meta) in cases {
        let emitted = antigravity_emitted_input(agent_type, raw_input.clone(), meta).await;
        assert_eq!(emitted, raw_input, "{agent_type:?} {raw_input}");
    }
}

/// One establishment against a fake agent that opens a session with
/// Antigravity 1.4.0's selectors and answers any `set_config_option` the
/// way 1.4.0 answers the 1.3.0 variant `gemini-3.1-pro-high`: with that
/// variant's family and level. Returns the `(configId, value)` pairs the
/// agent received and the values the session settled on.
async fn establish_with_saved_antigravity_model(
    agent_type: AgentType,
    session_models: Option<serde_json::Value>,
    saved_model: &str,
) -> (Vec<(String, String)>, BTreeMap<String, String>) {
    use agent_client_protocol::schema::v1::SetSessionConfigOptionResponse;

    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let agent_received = Arc::clone(&received);
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async |_req: NewSessionRequest,
                       responder: Responder<NewSessionResponse>,
                       _cx: ConnectionTo<Client>| {
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("s1")).config_options(
                            antigravity_family_options("gemini-3.8-flash", "high"),
                        ),
                    )
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx: ConnectionTo<Client>| {
                    let wire = serde_json::to_value(&req).expect("serializes");
                    agent_received.lock().unwrap().push((
                        wire["configId"].as_str().unwrap_or_default().to_string(),
                        wire["value"].as_str().unwrap_or_default().to_string(),
                    ));
                    responder.respond(SetSessionConfigOptionResponse::new(
                        antigravity_family_options("gemini-3.1-pro", "high"),
                    ))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });

    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-antigravity".to_string(),
        agent_type,
        None,
        "antigravity-replay".to_string(),
        None,
    )));
    let establishment_state = Arc::clone(&state);
    let preferred = BTreeMap::from([("model".to_string(), saved_model.to_string())]);
    Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let raw = cx
                .send_request_to(
                    Agent,
                    UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                )
                .block_task()
                .await?;
            let response: NewSessionResponse = serde_json::from_value(raw)
                .map_err(agent_client_protocol::Error::into_internal_error)?;
            let initial = response.config_options.clone().unwrap_or_default();
            let session = AgentSession::attach(&cx, response)?;
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &establishment_state,
                &EventEmitter::Noop,
                agent_type,
                None,
                session_models.as_ref(),
                None,
                &preferred,
                initial,
            )
            .await?;
            Ok(())
        })
        .await
        .expect("the establishment runs");
    agent.abort();

    let received = received.lock().unwrap().clone();
    let state = state.read().await;
    let current =
        current_config_option_values(state.config_options.as_deref().unwrap_or_default());
    (received, current)
}

/// #1309: a row saved while the session's mode lagged its mode selector
/// holds `modeId: default` next to `mode: yolo`. Resuming a session that
/// runs YOLO must leave it there — no `set_mode` back to `default` — and the
/// session's mode must say YOLO, not just the selector.
#[tokio::test]
async fn a_stale_saved_mode_does_not_switch_antigravity_out_of_its_mode_selector() {
    let saved = BTreeMap::from([("mode".to_string(), "yolo".to_string())]);
    let (received, mode, option) =
        establish_antigravity_with_saved_mode("yolo", Some("default"), saved.clone()).await;
    assert_eq!(received, Vec::<String>::new());
    assert_eq!(mode, "yolo");
    assert_eq!(option.as_deref(), Some("yolo"));

    // A session that came back in `default` is put in YOLO through the
    // selector, once.
    let (received, mode, option) =
        establish_antigravity_with_saved_mode("default", Some("default"), saved).await;
    assert_eq!(received, ["mode:yolo"]);
    assert_eq!(mode, "yolo");
    assert_eq!(option.as_deref(), Some("yolo"));
}

/// The replay end to end, against live-shaped Antigravity 1.4.0 answers: a
/// model saved under 1.3.0 reaches the agent exactly as saved, and the
/// session settles on the family and level the agent maps it to.
#[tokio::test]
async fn establishment_replays_a_saved_antigravity_variant_its_flat_list_offers() {
    let (received, current) = establish_with_saved_antigravity_model(
        AgentType::Antigravity,
        Some(antigravity_session_models()),
        "gemini-3.1-pro-high",
    )
    .await;
    assert_eq!(
        received,
        vec![("model".to_string(), "gemini-3.1-pro-high".to_string())]
    );
    assert_eq!(
        current.get("model").map(String::as_str),
        Some("gemini-3.1-pro")
    );
    assert_eq!(
        current.get("thinking_level").map(String::as_str),
        Some("high")
    );

    // Without the flat list (a `session/load` answer captures none), or for
    // any other agent, the screen holds: nothing is sent, and the session
    // keeps the agent's own model.
    for (agent_type, session_models) in [
        (AgentType::Antigravity, None),
        (AgentType::OpenCode, Some(antigravity_session_models())),
    ] {
        let (received, current) = establish_with_saved_antigravity_model(
            agent_type,
            session_models,
            "gemini-3.1-pro-high",
        )
        .await;
        assert!(received.is_empty(), "{agent_type:?} sent {received:?}");
        assert_eq!(
            current.get("model").map(String::as_str),
            Some("gemini-3.8-flash"),
            "{agent_type:?}"
        );
    }

    // A family picked under 1.4.0 is a row of the selector and replays as
    // any pick does.
    let (received, _) = establish_with_saved_antigravity_model(
        AgentType::Antigravity,
        Some(antigravity_session_models()),
        "gemini-3.1-pro",
    )
    .await;
    assert_eq!(
        received,
        vec![("model".to_string(), "gemini-3.1-pro".to_string())]
    );
}

/// One establishment against a fake agy 1.6.5 whose request for the model list
/// failed: the session opens with a `mode` selector alone, and every
/// `set_config_option` is refused in agy's words until the `there_at`th one.
/// Returns the `<configId>:<value>` pairs it received, how it ended, and the
/// model the session settled on.
async fn establish_before_antigravity_has_its_models(
    agent_type: AgentType,
    saved: &[(&str, &str)],
    there_at: usize,
) -> (Vec<String>, Result<(), AcpError>, Option<String>) {
    use agent_client_protocol::schema::v1::SetSessionConfigOptionResponse;

    let received: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let agent_received = Arc::clone(&received);
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx: ConnectionTo<Client>| {
                    let wire = serde_json::to_value(&req).expect("serializes");
                    let id = wire["configId"].as_str().unwrap_or_default().to_string();
                    let value = wire["value"].as_str().unwrap_or_default().to_string();
                    let nth = {
                        let mut received = agent_received.lock().unwrap();
                        received.push(format!("{id}:{value}"));
                        received.len()
                    };
                    if nth < there_at {
                        return responder.respond_with_error(
                            agent_client_protocol::Error::new(
                                -32602,
                                format!("Unknown model ID: {value}"),
                            ),
                        );
                    }
                    let level = if id == "thinking_level" { value.as_str() } else { "medium" };
                    responder.respond(SetSessionConfigOptionResponse::new(
                        antigravity_family_options("gemini-3.1-pro", level),
                    ))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });

    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-antigravity-no-models".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    )));
    let establishment_state = Arc::clone(&state);
    let preferred: BTreeMap<String, String> = saved
        .iter()
        .map(|(id, value)| (id.to_string(), value.to_string()))
        .collect();
    let ended = Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let initial: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([{
                "type": "select",
                "id": "mode",
                "name": "Session Mode",
                "category": "mode",
                "currentValue": "default",
                "options": [{"value": "default", "name": "Default"}],
            }]))
            .expect("parses");
            let response =
                NewSessionResponse::new(SessionId::new("s1")).config_options(initial.clone());
            let session = AgentSession::attach(&cx, response)?;
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &establishment_state,
                &EventEmitter::Noop,
                agent_type,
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
    let model = current_config_option_values(
        state.read().await.config_options.as_deref().unwrap_or_default(),
    )
    .remove("model");
    (received, ended.map_err(connection_failure), model)
}

/// #1629: agy could not fetch its model list as the session opened. The saved
/// model is set again until agy has it, and the rest of the saved choices
/// follow on that model.
#[tokio::test]
async fn antigravity_is_asked_again_for_a_model_it_does_not_have_yet() {
    let saved = [("model", "gemini-3.1-pro"), ("thinking_level", "high")];
    let (received, ended, model) =
        establish_before_antigravity_has_its_models(AgentType::Antigravity, &saved, 3).await;
    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(
        received,
        [
            "model:gemini-3.1-pro",
            "model:gemini-3.1-pro",
            "model:gemini-3.1-pro",
            "thinking_level:high",
        ]
    );
    assert_eq!(model.as_deref(), Some("gemini-3.1-pro"));
}

/// Still without any model, the connection ends saying so, before a message
/// is sent that could only fail — also when no model was ever picked.
#[tokio::test]
async fn antigravity_without_any_model_ends_before_a_message_is_sent() {
    for saved in [&[("model", "gemini-3.1-pro")][..], &[]] {
        let (received, ended, model) = establish_before_antigravity_has_its_models(
            AgentType::Antigravity,
            saved,
            usize::MAX,
        )
        .await;
        let error = ended.expect_err("no turn can run");
        assert_eq!(error.code(), Some("no_model_listed"));
        assert!(error.to_string().contains("listed no models"), "{error}");
        assert!(!error.to_string().contains("__codeg"), "{error}");
        assert_eq!(received.is_empty(), saved.is_empty(), "{received:?}");
        assert_eq!(model, None);
    }
}

// ---- Antigravity: a transient failure is ridden out ---------------------

/// A session id as `agy acp` names one: the trajectory's file name.
const AGY_RETRY_SESSION: &str = "5d0c1e2a-7b4f-4c55-9e3a-a9f1c0de7e57";
/// The failure line for the 404 of 2026-12-07, and what `agy acp` tells in
/// its reply chunk: the stored error, raw, behind a mark.
const AGY_NOT_FOUND_TEXT: &str =
    "Agent execution error: NOT_FOUND (code 404): Requested entity was not found.";
const AGY_NOT_FOUND_CHUNK: &str =
    "\n⚠ NOT_FOUND (code 404): Requested entity was not found.\n";
const AGY_REFUSED_TEXT: &str = "Your current account is not eligible for Gemini Code Assist \
                                for individuals because it is not currently available in \
                                your location.";
const AGY_REFUSED_CHUNK: &str = "\n⚠ agent executor error: Error 403, Message: Your current \
                                 account is not eligible for Gemini Code Assist for \
                                 individuals because it is not currently available in your \
                                 location., Status: PERMISSION_DENIED\n";

/// How the scripted `agy acp` answers one prompt.
#[derive(Debug, Clone, Copy)]
enum AgyAnswer {
    Reply(&'static str),
    /// The executor dies on Google's 404 (transient).
    NotFound,
    /// Google refuses the account (not transient).
    Refused,
}

/// `(attempt, max, delay, status)` of one retry the loop announced.
type AgyRetryNotice = (Option<u32>, Option<u32>, Option<u64>, Option<i64>);

fn agy_chunk(text: &str) -> GrokFrame {
    (
        "session/update",
        serde_json::json!({
            "sessionId": AGY_RETRY_SESSION,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text}
            }
        }),
    )
}

/// `run_conversation_loop` for Antigravity over a scripted `agy acp`. Each
/// prompt takes the next answer the way agy 1.5.25 gives it: the round is
/// stored in a real trajectory first, then ONE reply chunk says what
/// happened, then the turn ends `end_turn`, even when the executor died.
struct AgyLoop {
    dir: tempfile::TempDir,
    state: Arc<RwLock<SessionState>>,
    cmd_tx: mpsc::Sender<ConnectionCommand>,
    events: tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
    /// Every event the loop emitted so far, in order.
    seen: Vec<AcpEvent>,
    /// The text of every prompt the agent received, in order.
    prompts: Arc<std::sync::Mutex<Vec<String>>>,
    client: tokio::task::JoinHandle<()>,
    agent: tokio::task::JoinHandle<()>,
}

impl AgyLoop {
    async fn start(answers: Vec<AgyAnswer>) -> Self {
        use crate::parsers::antigravity::{append_test_round, TestRoundEnd};
        use agent_client_protocol::schema::v1::PromptResponse;
        let dir = tempfile::tempdir().unwrap();
        let trajectories = dir.path().to_path_buf();
        let answers = Arc::new(std::sync::Mutex::new(VecDeque::from(answers)));
        let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let agent_prompts = Arc::clone(&prompts);
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();

        let agent = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async |_req: NewSessionRequest,
                           responder: Responder<NewSessionResponse>,
                           _cx: ConnectionTo<Client>| {
                        responder
                            .respond(NewSessionResponse::new(SessionId::new(AGY_RETRY_SESSION)))
                    },
                    on_receive_request!(),
                )
                .on_receive_request(
                    async move |req: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx: ConnectionTo<Client>| {
                        let query = req
                            .prompt
                            .iter()
                            .find_map(|block| match block {
                                ContentBlock::Text(text) => Some(text.text.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        agent_prompts.lock().unwrap().push(query.clone());
                        let answer = answers
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or(AgyAnswer::Reply("ok"));
                        let (end, told) = match answer {
                            AgyAnswer::Reply(text) => (TestRoundEnd::Reply(text), text),
                            AgyAnswer::NotFound => (TestRoundEnd::NotFound, AGY_NOT_FOUND_CHUNK),
                            AgyAnswer::Refused => (TestRoundEnd::Refused, AGY_REFUSED_CHUNK),
                        };
                        append_test_round(
                            &trajectories,
                            AGY_RETRY_SESSION,
                            chrono::Utc::now(),
                            &query,
                            end,
                        );
                        send_grok_frames(&cx, &[agy_chunk(told)])?;
                        responder.respond(PromptResponse::new(StopReason::EndTurn))
                    },
                    on_receive_request!(),
                )
                .on_receive_notification(
                    async |_cancel: CancelNotification, _cx: ConnectionTo<Client>| {
                        Ok::<(), agent_client_protocol::Error>(())
                    },
                    on_receive_notification!(),
                )
                .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });

        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-agy".to_string(),
            AgentType::Antigravity,
            None,
            "win".to_string(),
            None,
        )));
        state.write().await.antigravity_sessions_dir = Some(dir.path().to_path_buf());
        let events = state.read().await.in_process_stream().subscribe();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let shell = ConnectionShell::new("conn-agy", cmd_rx);
        let loop_state = Arc::clone(&state);
        let client = tokio::spawn(async move {
            let _ = Client
                .builder()
                .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                    let raw = cx
                        .send_request_to(
                            Agent,
                            UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                        )
                        .block_task()
                        .await?;
                    let response: NewSessionResponse = serde_json::from_value(raw)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    let mut session = AgentSession::attach(&cx, response)?;
                    let perms = PendingPermissions::default();
                    let stderr_tail = Arc::new(StderrTail::new());
                    run_conversation_loop(
                        &mut session,
                        "conn-agy",
                        &EventEmitter::Noop,
                        &loop_state,
                        AgentType::Antigravity,
                        &perms,
                        &shell,
                        Arc::new(TerminalRuntime::with_base_env(BTreeMap::new())),
                        "/tmp",
                        false,
                        &[],
                        None,
                        &stderr_tail,
                    )
                    .await?;
                    Ok(())
                })
                .await;
        });

        Self {
            dir,
            state,
            cmd_tx,
            events,
            seen: Vec::new(),
            prompts,
            client,
            agent,
        }
    }

    /// Send a prompt the way `send_prompt_inner` admits one.
    async fn prompt(&mut self, text: &str) {
        self.state.write().await.turn_in_flight = true;
        self.cmd_tx
            .send(ConnectionCommand::Prompt {
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            })
            .await
            .expect("the loop is running");
    }

    /// Record events until one matches, and return its index in `seen`.
    async fn until(&mut self, what: &str, matches: impl Fn(&AcpEvent) -> bool) -> usize {
        let deadline = std::time::Duration::from_secs(10);
        loop {
            let envelope = tokio::time::timeout(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for {what}; saw {:#?}", self.seen)
                })
                .expect("event stream");
            self.seen.push(envelope.payload.clone());
            if matches(&envelope.payload) {
                return self.seen.len() - 1;
            }
        }
    }

    async fn until_turn_end(&mut self) -> usize {
        self.until("the turn end", |e| {
            matches!(e, AcpEvent::TurnComplete { .. })
        })
        .await
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    /// Every retry the loop announced, in order.
    fn retries(&self) -> Vec<AgyRetryNotice> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                AcpEvent::TurnRetrying {
                    attempt,
                    max_retries,
                    retry_delay_ms,
                    error_status,
                    echoed_in_reply: false,
                    ..
                } => Some((*attempt, *max_retries, *retry_delay_ms, *error_status)),
                _ => None,
            })
            .collect()
    }

    /// How many times a continue went out cutting the failure's reply
    /// chunk (the banner again, marked `echoed_in_reply`).
    fn cuts(&self) -> usize {
        self.seen
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    AcpEvent::TurnRetrying {
                        echoed_in_reply: true,
                        ..
                    }
                )
            })
            .count()
    }

    fn failures(&self) -> Vec<SessionFailureRecord> {
        self.seen
            .iter()
            .filter_map(|e| match e {
                AcpEvent::SessionFailure { record } => Some(record.clone()),
                _ => None,
            })
            .collect()
    }

    async fn shutdown(self) {
        let _ = self.cmd_tx.send(ConnectionCommand::Disconnect).await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.client).await;
        self.agent.abort();
    }
}

// The field case (2026-12-07): Google answered one model call 404 and agy
// ended the turn on it, though the session was alive and its next prompt
// went through. The turn now stays open, says it is retrying, asks the
// session to continue, and ends as the continued run does.
#[tokio::test]
async fn an_antigravity_404_flake_is_retried_inside_the_same_turn() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::NotFound, AgyAnswer::Reply("done")]).await;
    agy.prompt("go").await;
    let retrying = agy
        .until("the retry", |e| matches!(e, AcpEvent::TurnRetrying { .. }))
        .await;
    match &agy.seen[retrying] {
        AcpEvent::TurnRetrying { message, .. } => assert_eq!(message, AGY_NOT_FOUND_TEXT),
        other => panic!("expected the retry, got {other:?}"),
    }
    assert!(
        turn_completes(&agy.seen).is_empty(),
        "the failure did not end the turn"
    );
    let done = agy
        .until(
            "the continued reply",
            |e| matches!(e, AcpEvent::ContentDelta { text, .. } if text == "done"),
        )
        .await;
    let end = agy.until_turn_end().await;
    assert!(retrying < done && done < end);
    assert_eq!(
        agy.retries(),
        vec![(
            Some(1),
            Some(3),
            Some(ANTIGRAVITY_RETRY_SCHEDULE_MS[0]),
            Some(404)
        )]
    );
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "end_turn".to_string())]
    );
    assert!(
        agy.failures().is_empty(),
        "a flake ridden out is no failure"
    );
    assert_eq!(
        agy.prompts(),
        vec![
            "go".to_string(),
            crate::parsers::antigravity::TRANSIENT_FAILURE_CONTINUE_PROMPT.to_string()
        ]
    );
    // The chunk that told the failure is no reply: the continue cuts it
    // as it goes out, so the turn's answer (what `codeg-cli` hands back)
    // is the continued run's alone.
    match &agy.seen[retrying] {
        AcpEvent::TurnRetrying {
            echoed_in_reply, ..
        } => assert!(!echoed_in_reply, "not while the continue waits"),
        other => panic!("expected the retry, got {other:?}"),
    }
    assert_eq!(agy.cuts(), 1);
    assert_eq!(
        agy.state.read().await.last_assistant_text.as_deref(),
        Some("done")
    );
    agy.shutdown().await;
}

// A continue that finds the session moved on sends nothing, and the turn
// ends on the failure it was to continue past, even when what ran since
// (here a round another client prompted) failed transiently too: that
// failure is not this turn's, to continue or to end on.
#[tokio::test]
async fn an_antigravity_turn_whose_session_moved_on_does_not_continue_a_later_failure() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::NotFound]).await;
    agy.prompt("go").await;
    agy.until("the retry", |e| matches!(e, AcpEvent::TurnRetrying { .. }))
        .await;
    crate::parsers::antigravity::append_test_round(
        agy.dir.path(),
        AGY_RETRY_SESSION,
        chrono::Utc::now(),
        "from another client",
        crate::parsers::antigravity::TestRoundEnd::NotFound,
    );
    let end = agy.until_turn_end().await;
    assert_eq!(agy.prompts(), vec!["go".to_string()]);
    assert_eq!(agy.retries().len(), 1);
    let failures = agy.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].id, format!("antigravity:{AGY_RETRY_SESSION}:1"));
    assert!(failures[0].echoed_in_reply);
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "end_turn".to_string())]
    );
    agy.shutdown().await;
}

// Strict bounds: a flake that does not clear is retried three times, then
// the fourth failure ends the turn exactly as any failure did before.
#[tokio::test]
async fn an_antigravity_flake_that_persists_ends_the_turn_after_the_last_retry() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::NotFound; 4]).await;
    agy.prompt("go").await;
    let end = agy.until_turn_end().await;
    let attempts: Vec<_> = agy.retries().iter().map(|r| (r.0, r.1)).collect();
    assert_eq!(
        attempts,
        vec![(Some(1), Some(3)), (Some(2), Some(3)), (Some(3), Some(3))]
    );
    let failures = agy.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    let record = &failures[0];
    assert_eq!(record.severity, "error");
    assert_eq!(record.title, AGY_NOT_FOUND_TEXT);
    // The fourth round's failure: prompt and failure per round.
    assert_eq!(record.id, format!("antigravity:{AGY_RETRY_SESSION}:7"));
    assert!(record.echoed_in_reply);
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "end_turn".to_string())]
    );
    // Each retried failure's chunk was cut as its continue went out, and
    // the last one by the terminal record: no account is left as reply
    // text.
    assert_eq!(agy.cuts(), 3);
    let answer = agy.state.read().await.last_assistant_text.clone();
    assert!(
        !answer
            .as_deref()
            .unwrap_or_default()
            .contains("NOT_FOUND"),
        "{answer:?}"
    );
    let prompts = agy.prompts();
    assert_eq!(prompts.len(), 4, "{prompts:?}");
    assert!(prompts[1..]
        .iter()
        .all(|p| p == crate::parsers::antigravity::TRANSIENT_FAILURE_CONTINUE_PROMPT));
    agy.shutdown().await;
}

// A failure that is not a flake surfaces at once, as before.
#[tokio::test]
async fn an_antigravity_refusal_is_not_retried() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::Refused]).await;
    agy.prompt("go").await;
    let end = agy.until_turn_end().await;
    assert!(agy.retries().is_empty());
    let failures = agy.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].category, "access");
    assert_eq!(failures[0].title, AGY_REFUSED_TEXT);
    assert!(failures[0].echoed_in_reply);
    assert_eq!(
        failures[0].echoed_text.as_deref(),
        Some(AGY_REFUSED_CHUNK.trim())
    );
    assert_eq!(agy.state.read().await.last_assistant_text, None);
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "end_turn".to_string())]
    );
    assert_eq!(agy.prompts(), vec!["go".to_string()]);
    agy.shutdown().await;
}

// A Stop while the retry waits ends the turn at once, and the continue
// never goes out (the Stop hands the pending answer to a background
// task, which must not send it). The session takes the next prompt.
#[tokio::test]
async fn a_stop_during_an_antigravity_retry_delay_sends_nothing() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::NotFound, AgyAnswer::Reply("next")]).await;
    agy.prompt("go").await;
    agy.until("the retry", |e| matches!(e, AcpEvent::TurnRetrying { .. }))
        .await;
    agy.cmd_tx
        .send(ConnectionCommand::Cancel)
        .await
        .expect("the loop is running");
    let end = agy.until_turn_end().await;
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "cancelled".to_string())]
    );
    // Well past the delay the continue would have waited out.
    tokio::time::sleep(std::time::Duration::from_millis(
        ANTIGRAVITY_RETRY_SCHEDULE_MS[0] * 2,
    ))
    .await;
    assert_eq!(agy.prompts(), vec!["go".to_string()]);

    agy.prompt("again").await;
    agy.until(
        "the next reply",
        |e| matches!(e, AcpEvent::ContentDelta { text, .. } if text == "next"),
    )
    .await;
    agy.until_turn_end().await;
    assert_eq!(agy.prompts(), vec!["go".to_string(), "again".to_string()]);
    agy.shutdown().await;
}

// The 404 of 2026-12-07 was followed five seconds later by a sub-agent's
// message that woke the session on its own. Woken while the retry waits,
// the session is driving itself again: nothing is sent on top of it, and
// the turn ends on the failure as it did before the retry existed.
#[tokio::test]
async fn an_antigravity_session_woken_during_the_retry_delay_is_not_prompted_over() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::NotFound]).await;
    agy.prompt("go").await;
    agy.until("the retry", |e| matches!(e, AcpEvent::TurnRetrying { .. }))
        .await;
    crate::parsers::antigravity::append_test_wake(
        agy.dir.path(),
        AGY_RETRY_SESSION,
        chrono::Utc::now(),
    );
    let end = agy.until_turn_end().await;
    assert_eq!(agy.prompts(), vec!["go".to_string()]);
    assert_eq!(agy.retries().len(), 1);
    let failures = agy.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].title, AGY_NOT_FOUND_TEXT);
    assert_eq!(failures[0].id, format!("antigravity:{AGY_RETRY_SESSION}:1"));
    // No continue went out, so nothing was cut before the record, which
    // says the failure was told as reply text (what marks this `end_turn`
    // failed for `codeg-cli` and the assistant engine) and cuts it once.
    assert_eq!(agy.cuts(), 0);
    assert!(failures[0].echoed_in_reply);
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "end_turn".to_string())]
    );
    agy.shutdown().await;
}

// Moved on to a round that went through (another client's), the turn
// still ends on the failure it was to continue past, as it would have
// without the retry: its chunk is cut by the record, which marks the
// `end_turn` failed, and is not handed back as the turn's answer.
#[tokio::test]
async fn an_antigravity_turn_whose_session_moved_on_to_a_success_still_ends_failed() {
    let mut agy = AgyLoop::start(vec![AgyAnswer::NotFound]).await;
    agy.prompt("go").await;
    agy.until("the retry", |e| matches!(e, AcpEvent::TurnRetrying { .. }))
        .await;
    crate::parsers::antigravity::append_test_round(
        agy.dir.path(),
        AGY_RETRY_SESSION,
        chrono::Utc::now(),
        "from another client",
        crate::parsers::antigravity::TestRoundEnd::Reply("fine"),
    );
    let end = agy.until_turn_end().await;
    assert_eq!(agy.prompts(), vec!["go".to_string()]);
    assert_eq!(agy.cuts(), 0);
    let failures = agy.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].id, format!("antigravity:{AGY_RETRY_SESSION}:1"));
    assert!(failures[0].echoed_in_reply);
    assert_eq!(agy.state.read().await.last_assistant_text, None);
    assert_eq!(
        turn_completes(&agy.seen),
        vec![(end, "end_turn".to_string())]
    );
    agy.shutdown().await;
}

#[test]
fn antigravity_retries_are_bounded_and_only_for_a_flake_nothing_followed() {
    use crate::parsers::antigravity::{RoundFailure, TransientFailure, TurnFailure};
    let round = |transient, last_step| RoundFailure {
        position: 3,
        failure: TurnFailure {
            text: AGY_NOT_FOUND_TEXT.into(),
            told: String::new(),
            category: "unknown",
            transient,
        },
        last_step,
    };
    let flake = round(Some(TransientFailure::NotFound), true);
    let mut retry = AntigravityRetry::new();
    for delay in ANTIGRAVITY_RETRY_SCHEDULE_MS {
        assert_eq!(retry.next_delay_ms(&flake), Some(*delay));
        retry.sent += 1;
    }
    assert_eq!(retry.next_delay_ms(&flake), None, "the continues are spent");

    let fresh = AntigravityRetry::new();
    assert_eq!(fresh.next_delay_ms(&round(None, true)), None, "no flake");
    let model_key = Some(TransientFailure::UnknownModelKey);
    assert_eq!(
        fresh.next_delay_ms(&round(model_key, false)),
        None,
        "the session moved on"
    );
    assert_eq!(
        fresh.next_delay_ms(&round(model_key, true)),
        Some(ANTIGRAVITY_RETRY_SCHEDULE_MS[0])
    );

    // The shipped schedule: as many continues as the tests run, each wait
    // longer than the last, and a failure that never clears still ends
    // the turn within a minute.
    assert_eq!(
        ANTIGRAVITY_RETRY_DELAYS_MS.len(),
        ANTIGRAVITY_RETRY_SCHEDULE_MS.len()
    );
    assert!(ANTIGRAVITY_RETRY_DELAYS_MS.windows(2).all(|w| w[0] < w[1]));
    assert!(ANTIGRAVITY_RETRY_DELAYS_MS.iter().sum::<u64>() <= 60_000);
}

#[tokio::test]
async fn antigravity_steer_reports_rejection_and_holds_the_turn_through_the_accepted_reply() {
    use crate::acp::feedback::{FeedbackItem, FeedbackStatus};
    use agent_client_protocol::schema::v1::PromptResponse;

    let ok = || Ok(PromptResponse::new(StopReason::EndTurn));
    let mut lp = CustomLoop::start_with_results(
        AgentType::Antigravity,
        vec![
            vec![custom_text("Working.")],
            vec![],
            vec![custom_text("Corrected.")],
        ],
        vec![
            ok(),
            Err(agent_client_protocol::Error::invalid_params().data("bad attachment")),
            ok(),
        ],
    )
    .await;
    lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(
        crate::acp::feedback::MidTurnAdapter::AntigravityCli,
    ));
    lp.open_turn("start", "Working.").await;

    for (id, text) in [("bad", "try this"), ("good", "change course")] {
        let (reply, outcome) = oneshot::channel();
        let (published, recorded) = oneshot::channel();
        lp.cmd_tx
            .send(ConnectionCommand::Steer {
                note_id: "note".to_string(),
                admitted_turns_completed: 0,
                blocks: vec![PromptInputBlock::Text { text: text.into() }],
                expect_turns_completed: None,
                only_into_turn: false,
                extension_frames: Vec::new(),
                reply,
                recorded,
            })
            .await
            .unwrap();
        let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), outcome)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(receipt, SteerOutcome::Submitted);
        emit_with_state(
            &lp.state,
            &EventEmitter::Noop,
            AcpEvent::FeedbackSubmitted {
                item: FeedbackItem::new_native(
                    id.into(),
                    text.into(),
                    chrono::Utc::now(),
                    None,
                    false,
                ),
            },
        )
        .await;
        published.send(id.into()).unwrap();
        if id == "bad" {
            lp.until("rejection", |e| matches!(e, AcpEvent::FeedbackFailed { id, message } if id == "bad" && message.contains("bad attachment"))).await;
            assert_eq!(
                lp.state.read().await.feedback[0].status,
                FeedbackStatus::Failed
            );
        }
    }
    lp.until_text("Corrected.").await;
    lp.respond.notify_one(); // agy releases the original prompt first
    lp.agent_sends(vec![grok_barrier()]);
    lp.until_barrier().await;
    assert!(lp.state.read().await.turn_in_flight);
    assert_eq!(
        lp.state.read().await.feedback[1].status,
        FeedbackStatus::Sent
    );
    lp.close_turn().await;
    assert_eq!(
        lp.state.read().await.feedback[1].status,
        FeedbackStatus::Delivered
    );
    assert_eq!(
        lp.seen
            .iter()
            .filter(|e| matches!(e, AcpEvent::TurnComplete { .. }))
            .count(),
        1
    );
    lp.shutdown().await;
}

#[tokio::test]
async fn custom_antigravity_retracts_rejected_steer_from_transcript_and_keeps_accepted_one() {
    use crate::acp::feedback::FeedbackItem;
    use agent_client_protocol::schema::v1::PromptResponse;

    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let ok = || Ok(PromptResponse::new(StopReason::EndTurn));
        let custom = AgentType::custom(IDLE_PROBE_AGENT).expect("valid custom agent");
        let mut lp = CustomLoop::start_with_results(
            custom,
            vec![
                vec![custom_text("Working.")],
                vec![],
                vec![custom_text("Corrected.")],
            ],
            vec![
                ok(),
                Err(agent_client_protocol::Error::invalid_params().data("permission open")),
                ok(),
            ],
        )
        .await;
        lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(
            crate::acp::feedback::MidTurnAdapter::AntigravityCli,
        ));
        lp.open_turn("start", "Working.").await;

        for (id, text) in [("bad", "rejected steer"), ("good", "accepted steer")] {
            let (reply, outcome) = oneshot::channel();
            let (published, recorded) = oneshot::channel();
            lp.cmd_tx
                .send(ConnectionCommand::Steer {
                    note_id: "note".to_string(),
                    admitted_turns_completed: 0,
                    blocks: vec![PromptInputBlock::Text { text: text.into() }],
                    expect_turns_completed: None,
                    only_into_turn: false,
                    extension_frames: Vec::new(),
                    reply,
                    recorded,
                })
                .await
                .unwrap();
            let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), outcome)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(receipt, SteerOutcome::Submitted);
            emit_with_state(
                &lp.state,
                &EventEmitter::Noop,
                AcpEvent::FeedbackSubmitted {
                    item: FeedbackItem::new_native(
                        id.into(),
                        text.into(),
                        chrono::Utc::now(),
                        None,
                        false,
                    ),
                },
            )
            .await;
            published.send(id.into()).unwrap();
            if id == "bad" {
                lp.until("rejection", |e| {
                    matches!(e, AcpEvent::FeedbackFailed { id, .. } if id == "bad")
                })
                .await;
                lp.agent_sends(vec![custom_text(" Still going."), grok_barrier()]);
                lp.until_barrier().await;
            }
        }
        lp.until_text("Corrected.").await;
        lp.respond.notify_one();
        lp.close_turn().await;
        lp.shutdown().await;

        assert_eq!(
            turn_shape(&recorded_custom_turns().await),
            [
                r#"User: text "start""#,
                r#"Assistant: text "Working. Still going.""#,
                r#"User: text "accepted steer""#,
                r#"Assistant: text "Corrected.""#,
            ]
        );
    })
    .await;
}

#[tokio::test]
async fn antigravity_keeps_the_next_prompt_when_the_previous_turn_is_still_cancelling() {
    use agent_client_protocol::schema::v1::PromptResponse;

    let mut lp = CustomLoop::start_with_results(
        AgentType::Antigravity,
        vec![
            vec![custom_text("working")],
            vec![],
            vec![custom_text("next accepted")],
        ],
        vec![
            Ok(PromptResponse::new(StopReason::Cancelled)),
            Err(agent_client_protocol::Error::invalid_params().data(
                "Can't add this prompt to session s1: the running prompt is being cancelled; wait for it to finish, then send this prompt again",
            )),
            Ok(PromptResponse::new(StopReason::EndTurn)),
        ],
    )
    .await;
    lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(
        crate::acp::feedback::MidTurnAdapter::AntigravityCli,
    ));
    lp.open_turn("one", "working").await;
    lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
    lp.until("stop", |e| {
        matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
    })
    .await;
    lp.state.write().await.turn_in_flight = true;
    lp.cmd_tx.send(prompt_command("two")).await.unwrap();
    lp.respond.notify_one(); // let the cancelled RPC settle
    // The mock rejects the second RPC before sending any frames. Seeing the
    // third RPC's output proves the unaccepted prompt was sent again.
    lp.until_text("next accepted").await;
    lp.close_turn().await;
    assert!(matches!(
        lp.seen.last(), Some(AcpEvent::TurnComplete { stop_reason, .. }) if stop_reason == "end_turn"
    ));
    lp.shutdown().await;
}

#[tokio::test]
async fn antigravity_queues_steers_after_stop_until_the_follow_up_is_taken() {
    use agent_client_protocol::schema::v1::PromptResponse;

    let mut lp = CustomLoop::start_with_results(
        AgentType::Antigravity,
        vec![
            vec![custom_text("working")],
            vec![],
            vec![custom_text("next accepted")],
            vec![custom_text("steer taken")],
        ],
        vec![
            Ok(PromptResponse::new(StopReason::Cancelled)),
            Err(agent_client_protocol::Error::invalid_params().data(
                "Can't add this prompt to session s1: the running prompt is being cancelled; wait for it to finish, then send this prompt again",
            )),
            Ok(PromptResponse::new(StopReason::EndTurn)),
        ],
    )
    .await;
    lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(
        crate::acp::feedback::MidTurnAdapter::AntigravityCli,
    ));
    lp.open_turn("one", "working").await;
    lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
    lp.until("stop", |e| {
        matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
    })
    .await;
    lp.state.write().await.turn_in_flight = true;
    lp.cmd_tx.send(prompt_command("two")).await.unwrap();
    // Queued behind the held follow-up, so it reaches the loop while the
    // CLI is still refusing that follow-up.
    let (reply, outcome) = oneshot::channel();
    lp.cmd_tx
        .send(ConnectionCommand::Steer {
            note_id: "note".to_string(),
            admitted_turns_completed: lp.state.read().await.turns_completed,
            recorded: oneshot::channel().1,
            blocks: vec![PromptInputBlock::Text { text: "steer".into() }],
            expect_turns_completed: None,
            only_into_turn: false,
            extension_frames: Vec::new(),
            reply,
        })
        .await
        .unwrap();
    lp.respond.notify_one(); // let the cancelled RPC settle
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), outcome)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(outcome, Err(AcpError::NoActiveTurn)),
        "a steer must not overtake the follow-up it was meant to steer: {outcome:?}"
    );
    lp.until_text("next accepted").await;
    // Not refused for as long as a refusal takes: the follow-up runs, and can
    // go on for hours while a background task keeps it open.
    tokio::time::sleep(crate::acp::feedback::STEER_REFUSAL_WAIT).await;
    assert!(
        matches!(lp.steer("later").await, Ok(SteerOutcome::Submitted)),
        "a follow-up the CLI took is steered like any turn"
    );
    lp.until_text("steer taken").await;
    lp.respond.notify_one(); // agy releases the follow-up's own prompt first
    lp.close_turn().await;
    lp.shutdown().await;
}

#[tokio::test]
async fn antigravity_settles_a_steer_whose_reply_arrives_after_stop() {
    use crate::acp::feedback::{FeedbackItem, FeedbackStatus};

    let mut lp = CustomLoop::start_for(
        AgentType::Antigravity,
        vec![vec![custom_text("Working.")], vec![]],
    )
    .await;
    lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(
        crate::acp::feedback::MidTurnAdapter::AntigravityCli,
    ));
    lp.open_turn("start", "Working.").await;
    let (reply, outcome) = oneshot::channel();
    let (published, recorded) = oneshot::channel();
    lp.cmd_tx
        .send(ConnectionCommand::Steer {
            note_id: "note".to_string(),
            admitted_turns_completed: 0,
            blocks: vec![PromptInputBlock::Text { text: "fix".into() }],
            expect_turns_completed: None,
            only_into_turn: false,
            extension_frames: Vec::new(),
            reply,
            recorded,
        })
        .await
        .unwrap();
    let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), outcome)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(receipt, SteerOutcome::Submitted);
    emit_with_state(
        &lp.state,
        &EventEmitter::Noop,
        AcpEvent::FeedbackSubmitted {
            item: FeedbackItem::new_native(
                "s".into(),
                "fix".into(),
                chrono::Utc::now(),
                None,
                false,
            ),
        },
    )
    .await;
    published.send("s".into()).unwrap();
    lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
    lp.until("stop", |e| {
        matches!(e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled")
    })
    .await;
    // A follow-up the manager already admitted, still held for the drain,
    // has not opened its turn: the receipt still belongs to this one.
    lp.state.write().await.turn_in_flight = true;
    // Both replies are held by the mock; keep releasing until the
    // detached drain has seen them.
    let respond = Arc::clone(&lp.respond);
    let release = tokio::spawn(async move {
        loop {
            respond.notify_waiters();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    lp.until("the late receipt", |e| {
        matches!(e, AcpEvent::FeedbackConsumed { ids, .. } if ids == &["s".to_string()])
    })
    .await;
    release.abort();
    assert_eq!(
        lp.state.read().await.feedback[0].status,
        FeedbackStatus::Delivered
    );
    lp.shutdown().await;
}

struct AntigravityTestAnswer {
    decline: bool,
    /// Turns stopped through [`SessionQuestionAccess::cancel_turn`].
    stopped: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<tokio::sync::Notify>,
}

impl AntigravityTestAnswer {
    fn new(decline: bool) -> Self {
        Self {
            decline,
            stopped: Arc::default(),
            stop: Arc::default(),
        }
    }
}

#[async_trait::async_trait]
impl crate::acp::question::SessionQuestionAccess for AntigravityTestAnswer {
    async fn register_question(
        &self,
        _connection_id: &str,
        specs: Vec<crate::acp::question::QuestionSpec>,
    ) -> Option<crate::acp::question::RegisteredQuestion> {
        assert_eq!(specs.len(), 1);
        let q = &specs[0];
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(crate::acp::question::QuestionOutcome {
            declined: self.decline,
            answers: vec![crate::acp::question::QuestionAnsweredItem {
                question: q.question.clone(),
                header: q.header.clone(),
                multi_select: false,
                selected: vec![q.options[1].label.clone()],
            }],
        });
        Some(crate::acp::question::RegisteredQuestion {
            question_id: q.id.clone(),
            answer_rx: rx,
        })
    }
    async fn ask(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
        _for_input: Option<String>,
        _within: Option<Duration>,
        _gone: CancellationToken,
    ) -> AskAnswer {
        AskAnswer::Waiting
    }

    async fn cancel_question(&self, _connection_id: &str, _question_id: &str) {}
    async fn cancel_questions_by_parent(&self, _connection_id: &str) {}
    async fn cancel_turn(&self, connection_id: &str) {
        assert_eq!(connection_id, "conn-test");
        self.stopped
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.stop.notify_one();
    }
}

#[test]
fn antigravity_skip_cancels_turn_from_1_5_1() {
    use agent_client_protocol::schema::v1::Implementation;
    let agy = |version: &str| Implementation::new(ANTIGRAVITY_ACP_AGENT_NAME, version);
    assert!(antigravity_skip_cancels_turn(Some(&agy("1.5.2"))));
    assert!(antigravity_skip_cancels_turn(Some(&agy("1.5.1"))));
    assert!(antigravity_skip_cancels_turn(Some(&agy("1.6.0"))));
    assert!(!antigravity_skip_cancels_turn(Some(&agy("1.5.0"))));
    assert!(!antigravity_skip_cancels_turn(Some(&agy("agy_acp_server_1.1.1"))));
    assert!(!antigravity_skip_cancels_turn(None));
}

#[tokio::test]
async fn antigravity_interaction_round_trip_preserves_choice_and_gates() {
    use agent_client_protocol::Channel;
    // (agent, the `agentInfo.name` its adapter reported at initialize, ask
    // feature on, user declines, a declined question stops the turn
    // (antigravity-acp 1.5.1+), bridged)
    for (agent_type, adapter, enabled, decline, skip_cancels, bridged) in [
        (AgentType::Antigravity, None, true, false, true, true),
        (AgentType::Antigravity, None, true, true, true, true),
        // Through 1.5.0 a declined question lets the turn go on.
        (AgentType::Antigravity, None, true, true, false, true),
        // A custom agent running antigravity-acp or native `agy acp` (a second account, say).
        (
            AgentType::Custom("antigravity-b"),
            Some(ANTIGRAVITY_ACP_AGENT_NAME),
            true,
            false,
            true,
            true,
        ),
        (
            AgentType::Custom("antigravity-cli-b"),
            Some(ANTIGRAVITY_CLI_ACP_AGENT_NAME),
            true,
            false,
            true,
            true,
        ),
        // Any other custom adapter keeps its look-alike ids on the approval
        // card, as does one that reported no `agentInfo`.
        (AgentType::Custom("acme"), Some("acme-acp"), true, false, false, false),
        (AgentType::Custom("antigravity-b"), None, true, false, false, false),
        // The ask feature's kill switch keeps the approval card, as it does
        // for every other native ask bridge.
        (AgentType::Antigravity, None, false, false, true, false),
        (AgentType::Codex, None, true, false, false, false),
    ] {
        let (client_end, agent_end) = Channel::duplex();
        let mut session = SessionState::new(
            "conn-test".into(),
            agent_type,
            None,
            "win".into(),
            None,
        );
        // What initialize pins.
        let adapter = adapter.map(|name| {
            agent_client_protocol::schema::v1::Implementation::new(name, "1.4.1")
        });
        if session.agent_type != AgentType::Antigravity {
            session.antigravity_interactions =
                speaks_antigravity_interactions(agent_type, adapter.as_ref());
        }
        session.antigravity_skip_cancels_turn = skip_cancels;
        let state = Arc::new(RwLock::new(session));
        let config = crate::acp::question::QuestionRuntimeConfig::new();
        config
            .set(crate::acp::question::QuestionConfig { enabled })
            .await;
        let answers = Arc::new(AntigravityTestAnswer::new(decline));
        let (stopped, stop) = (Arc::clone(&answers.stopped), Arc::clone(&answers.stop));
        let access: Option<(Arc<dyn crate::acp::question::SessionQuestionAccess>, _)> =
            Some((answers, config));
        // A skipped question also stops the turn on antigravity-acp 1.5.1+
        // (1.5.2 waits for that cancel); a picked one never does.
        let expected_stops = if bridged && decline && skip_cancels { 2 } else { 0 };
        let agent = tokio::spawn(Agent.builder().connect_with(
            agent_end,
            async move |cx: ConnectionTo<Client>| {
                // Two native questions arrive separately on the same connection.
                for i in 0..2 {
                    let mut tool_call_json = serde_json::json!({
                        "toolCallId": format!("interaction_{i}"),
                        "title": format!("Question {i}?"),
                        "status": "pending",
                        "rawInput": {},
                    });
                    if i == 1 {
                        tool_call_json["kind"] = serde_json::json!("other");
                    }
                    let request: RequestPermissionRequest = serde_json::from_value(
                        serde_json::json!({
                            "sessionId": "s1",
                            "toolCall": tool_call_json,
                            "options": [
                                {"optionId": "opaque-first", "name": "Backend", "kind": "allow_once"},
                                {"optionId": "opaque-second", "name": "Frontend", "kind": "allow_once"},
                            ],
                        })
                    ).unwrap();
                    let reply = cx.send_request_to(Client, request).block_task().await?;
                    if bridged && !decline {
                        assert!(matches!(reply.outcome,
                            RequestPermissionOutcome::Selected(ref selected)
                                if selected.option_id.to_string() == "opaque-second"));
                    } else {
                        assert!(matches!(reply.outcome, RequestPermissionOutcome::Cancelled));
                    }
                }
                Ok::<(), agent_client_protocol::Error>(())
            },
        ));
        let client = tokio::spawn({
            let state = Arc::clone(&state);
            let perms = PendingPermissions::default();
            Client
                .builder()
                .on_receive_request(
                    async move |req: RequestPermissionRequest,
                                responder: Responder<RequestPermissionResponse>,
                                _cx: ConnectionTo<Agent>| {
                        if let Err(responder) = try_bridge_antigravity_ask(
                            &access,
                            "conn-test",
                            &state,
                            &EventEmitter::Noop,
                            &perms,
                            &req,
                            responder,
                        )
                        .await
                        {
                            assert!(!bridged, "native interaction unexpectedly fell through");
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ))?;
                        } else {
                            assert!(bridged, "ordinary permission unexpectedly bridged");
                        }
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), agent)
            .await
            .expect("native request must receive its answer")
            .unwrap()
            .unwrap();
        // The bridge stops the turn right after it answers, so wait for
        // the expected stops before the client goes away; aborting the
        // client then ends every bridge task, so no stray stop can come
        // after the count.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while stopped.load(std::sync::atomic::Ordering::SeqCst) < expected_stops {
                stop.notified().await;
            }
        })
        .await
        .expect("a declined question stops the turn");
        client.abort();
        let state = state.read().await;
        assert_eq!(
            stopped.load(std::sync::atomic::Ordering::SeqCst),
            expected_stops
        );
        let events = state.in_process_events_after(0).unwrap_or_default();
        let cards: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.payload {
                AcpEvent::ToolCall {
                    title, raw_output, ..
                } if title == "ask_user_question" => Some(raw_output.as_ref().unwrap()),
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), if bridged { 2 } else { 0 });
        for card in cards {
            let output: serde_json::Value = serde_json::from_str(card).unwrap();
            assert_eq!(output["declined"], decline);
        }
    }
}

/// The frames antigravity-acp 1.4.1 sends around one question, recorded on a
/// live run, with what the bridge does in between. When the bridge recorded
/// an answered (or declined) card, the closing "Response received" update is
/// dropped and the card survives (it used to replace the answer and leave the
/// card reading "no selection"). Without a recorded card (the question went
/// to the approval card, or was abandoned) the closing frame settles the
/// placeholder row as before. Another agent's look-alike id is left alone.
#[tokio::test]
async fn antigravity_interaction_frames_do_not_overwrite_the_bridged_card() {
    use crate::acp::session_state::{ToolCallOutput, ToolCallStatus};
    let id = "interaction_6fc001b5";
    let opening = || -> SessionUpdate {
        serde_json::from_value(serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": "Which area first?",
            "status": "pending",
            "rawInput": {},
        }))
        .expect("1.4.1 opening frame")
    };
    let closing = |status: &str, raw_output: &str| -> SessionUpdate {
        serde_json::from_value(serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": status,
            "rawOutput": raw_output,
        }))
        .expect("1.4.1 closing frame")
    };
    let spec = crate::acp::question::QuestionSpec {
        id: "q1".into(),
        question: "Which area first?".into(),
        header: "Which area".into(),
        multi_select: false,
        options: ["(Recommended) Backend API", "Frontend UI"]
            .into_iter()
            .map(|label| crate::acp::question::QuestionOption {
                label: label.into(),
                description: String::new(),
            })
            .collect(),
        is_secret: false,
        allow_other: false,
    };
    let answered = crate::acp::question::QuestionOutcome {
        answers: vec![crate::acp::question::QuestionAnsweredItem {
            question: spec.question.clone(),
            header: spec.header.clone(),
            multi_select: false,
            selected: vec!["Frontend UI".into()],
        }],
        declined: false,
    };
    let declined = crate::acp::question::QuestionOutcome {
        answers: Vec::new(),
        declined: true,
    };
    // (agent, the card the bridge recorded, closing frame, frames for the id
    // that reach the reducers). The custom agent is one whose adapter
    // reported antigravity-acp at initialize.
    for (agent_type, card, (closing_status, closing_output), frames_expected) in [
        (
            AgentType::Antigravity,
            Some(&answered),
            ("completed", "Response received"),
            2,
        ),
        (
            AgentType::Antigravity,
            Some(&declined),
            ("failed", "Interaction cancelled"),
            2,
        ),
        (
            AgentType::Antigravity,
            None,
            ("failed", "Interaction cancelled"),
            2,
        ),
        (
            AgentType::Custom("antigravity-b"),
            Some(&answered),
            ("completed", "Response received"),
            2,
        ),
        (
            AgentType::Codex,
            Some(&answered),
            ("completed", "Response received"),
            3,
        ),
    ] {
        let mut session = SessionState::new(
            "conn-agy-frames".into(),
            agent_type,
            None,
            "win".into(),
            None,
        );
        if matches!(agent_type, AgentType::Custom(_)) {
            session.antigravity_interactions = true;
        }
        let state = Arc::new(RwLock::new(session));
        let mut cache = ToolCallOutputCache::default();
        let mut cb = CodeBuddyLiveState::default();
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            agent_type,
            opening(),
            None,
            &mut cache,
            &mut cb,
        )
        .await;
        if let Some(outcome) = card {
            record_antigravity_answer_card(
                &state,
                &EventEmitter::Noop,
                id.into(),
                &spec,
                outcome,
            )
            .await;
        }
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            agent_type,
            closing(closing_status, closing_output),
            None,
            &mut cache,
            &mut cb,
        )
        .await;

        let guard = state.read().await;
        let frames = guard
            .in_process_events_after(0)
            .unwrap_or_default()
            .into_iter()
            .filter(|event| {
                matches!(
                    &event.payload,
                    AcpEvent::ToolCall { tool_call_id, .. }
                        | AcpEvent::ToolCallUpdate { tool_call_id, .. }
                        if tool_call_id == id
                )
            })
            .count();
        let case = format!("{agent_type:?} card={}", card.is_some());
        assert_eq!(frames, frames_expected, "{case}");
        let call = guard
            .active_tool_calls
            .get(id)
            .expect("the row is tracked");
        let output = match call.output.as_ref() {
            Some(ToolCallOutput::Json { value }) => value.to_string(),
            Some(ToolCallOutput::Text { content }) => content.clone(),
            other => panic!("unexpected output {other:?} ({case})"),
        };
        match (agent_type, card) {
            (AgentType::Antigravity | AgentType::Custom(_), Some(outcome)) => {
                let expected = crate::acp::question::grok_result_card_output(outcome);
                assert_eq!(output, expected.to_string(), "{case}");
                assert_eq!(call.label, "ask_user_question", "{case}");
                assert!(matches!(call.status, ToolCallStatus::Completed), "{case}");
            }
            (AgentType::Antigravity, None) => {
                assert_eq!(call.label, "Which area first?", "{case}");
                assert!(matches!(call.status, ToolCallStatus::Failed), "{case}");
                assert!(output.contains("Interaction cancelled"), "{output}");
            }
            _ => assert!(output.contains("Response received"), "{output}"),
        }
        // Each record is consumed by the frame it was waiting for.
        if matches!(agent_type, AgentType::Antigravity | AgentType::Custom(_)) {
            assert!(guard.antigravity_answered_interactions.is_empty(), "{case}");
        }
    }
}

fn custom_binary_agent_def(registry_id: &str, name: &str, cmd_name: &str) -> crate::acp::custom_registry::CustomAgentDef {
    use std::collections::BTreeMap;
    use crate::acp::custom_registry::{
        BinaryPlatformSpec, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
    };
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
                archive: format!("https://example.invalid/{registry_id}/{platform}.tar.gz"),
                cmd: if platform.starts_with("windows") {
                    format!("./{cmd_name}.exe")
                } else {
                    format!("./{cmd_name}")
                },
                args: vec!["acp".into()],
                ..Default::default()
            },
        );
    }
    CustomAgentDef {
        registry_id: registry_id.into(),
        name: name.into(),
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
    }
}

#[test]
fn client_capabilities_advertise_elicitation_form_for_antigravity_family_only() {
    use crate::acp::custom_registry::{hydrate, hydrate_test_guard};

    let builtin = serde_json::to_value(build_client_capabilities(
        AgentType::Antigravity,
        HostToolsPolicy::Default,
    ))
    .unwrap();
    assert_eq!(
        builtin["elicitation"],
        serde_json::json!({"form": {}}),
        "built-in Antigravity must advertise elicitation.form without url"
    );

    let _guard = hydrate_test_guard();
    struct ResetRegistry;
    impl Drop for ResetRegistry {
        fn drop(&mut self) {
            hydrate(&[]);
        }
    }
    let _reset = ResetRegistry;
    assert!(hydrate(&[
        custom_binary_agent_def("test-custom-agy", "Custom AGY", "agy"),
        custom_binary_agent_def("test-custom-antigravity", "Custom Antigravity", "antigravity"),
        custom_binary_agent_def(
            "test-custom-agy-acp-server",
            "Retired AGY ACP Server",
            "agy_acp_server",
        ),
        custom_binary_agent_def("test-custom-unknown-ask", "Unknown Agent", "mystery-acp"),
    ])
    .is_empty());

    for id in ["test-custom-agy", "test-custom-antigravity"] {
        let caps = serde_json::to_value(build_client_capabilities(
            AgentType::Custom(id),
            HostToolsPolicy::Default,
        ))
        .unwrap();
        assert_eq!(
            caps["elicitation"],
            serde_json::json!({"form": {}}),
            "{id} must advertise elicitation.form without url"
        );
    }
    for id in ["test-custom-agy-acp-server", "test-custom-unknown-ask"] {
        let caps = serde_json::to_value(build_client_capabilities(
            AgentType::Custom(id),
            HostToolsPolicy::Default,
        ))
        .unwrap();
        assert!(
            caps.get("elicitation").is_none(),
            "{id} must NOT advertise elicitation: {caps}"
        );
    }
}

struct FixedOutcomeAnswer(crate::acp::question::QuestionOutcome);

#[async_trait::async_trait]
impl crate::acp::question::SessionQuestionAccess for FixedOutcomeAnswer {
    async fn register_question(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
    ) -> Option<crate::acp::question::RegisteredQuestion> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(self.0.clone());
        Some(crate::acp::question::RegisteredQuestion {
            question_id: "q-fixed".to_string(),
            answer_rx: rx,
        })
    }

    async fn ask(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
        _for_input: Option<String>,
        _within: Option<Duration>,
        _gone: CancellationToken,
    ) -> AskAnswer {
        AskAnswer::Waiting
    }

    async fn cancel_question(&self, _parent_connection_id: &str, _question_id: &str) {}

    async fn cancel_questions_by_parent(&self, _parent_connection_id: &str) {}
}

async fn run_form_elicitation_on_state(
    state: Arc<RwLock<SessionState>>,
    form: serde_json::Value,
    ask_enabled: bool,
    responder_impl: Arc<dyn crate::acp::question::SessionQuestionAccess>,
) -> (serde_json::Value, Vec<AcpEvent>) {
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let ask_config = crate::acp::question::QuestionRuntimeConfig::new();
    ask_config
        .set(crate::acp::question::QuestionConfig {
            enabled: ask_enabled,
        })
        .await;
    let access: Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )> = Some((responder_impl, ask_config));

    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async move |cx: ConnectionTo<Client>| {
            cx.send_request_to(Client, CodexElicitationRequest(form))
                .block_task()
                .await
        },
    ));
    let client = tokio::spawn({
        let state = Arc::clone(&state);
        let perms = PendingPermissions::default();
        Client
            .builder()
            .on_receive_request(
                async move |req: CodexElicitationRequest,
                            responder: Responder<serde_json::Value>,
                            cx: ConnectionTo<Agent>| {
                    handle_elicitation_request(
                        &cx,
                        &access,
                        &perms,
                        &state,
                        &EventEmitter::Noop,
                        "conn-test",
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                },
                on_receive_request!(),
            )
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
    });

    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the elicitation is replied to")
        .expect("agent task")
        .expect("a response, not an error");
    client.abort();
    let events = state
        .read()
        .await
        .in_process_events_after(0)
        .map(|events| events.iter().map(|e| e.payload.clone()).collect())
        .unwrap_or_default();
    (reply, events)
}

async fn run_form_elicitation_with(
    agent_type: AgentType,
    agent_info: Option<(String, String)>,
    form: serde_json::Value,
    ask_enabled: bool,
    responder_impl: Arc<dyn crate::acp::question::SessionQuestionAccess>,
) -> (serde_json::Value, Vec<AcpEvent>, Arc<RwLock<SessionState>>) {
    let mut st = SessionState::new(
        "conn-test".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    );
    st.agent_info = agent_info;
    let state = Arc::new(RwLock::new(st));
    let (reply, events) =
        run_form_elicitation_on_state(Arc::clone(&state), form, ask_enabled, responder_impl)
            .await;
    (reply, events, state)
}

fn antigravity_ask_form(tool_call_id: &str) -> serde_json::Value {
    serde_json::json!({
        "mode": "form",
        "sessionId": "ses-agy",
        "toolCallId": tool_call_id,
        "message": "The agent has 1 question.",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q1": {
                    "type": "string",
                    "title": "  Deploy now?  ",
                    "oneOf": [
                        {"const": "1", "title": "(Recommended) Yes"},
                        {"const": "2", "title": "No"}
                    ]
                },
                "q1_other": {
                    "type": "string",
                    "title": "Other"
                }
            }
        }
    })
}

#[tokio::test]
async fn antigravity_opened_ask_elicitation_settles_via_tool_call_update() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        AgentType::Antigravity,
        None,
        "win".to_string(),
        None,
    )));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    // 1. Opening tool_call(in_progress) + pre-elicitation tool_call_update(pending)
    for wire in [
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "tc-opened-1",
            "name": "ask_question",
            "title": "Run ask_question",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {"questions": [{"question": "  Deploy now?  "}]},
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-opened-1",
            "status": "pending",
        }),
    ] {
        let update: SessionUpdate = serde_json::from_value(wire).unwrap();
        emit_conversation_update(
            &state,
            &emitter,
            AgentType::Antigravity,
            update,
            None,
            &mut cache,
            &mut cb,
        )
        .await;
    }
    assert_eq!(
        state
            .read()
            .await
            .active_tool_calls
            .get("tc-opened-1")
            .unwrap()
            .status,
        crate::acp::session_state::ToolCallStatus::Pending
    );

    // 2. Answering the elicitation settles the already-opened call via ToolCallUpdate
    let (reply, events) = run_form_elicitation_on_state(
        Arc::clone(&state),
        antigravity_ask_form("tc-opened-1"),
        true,
        Arc::new(AnswersFirstOption),
    )
    .await;
    assert_eq!(reply, serde_json::json!({"action": "accept", "content": {"q1": "1"}}));
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-opened-1"));

    let tool_call_count = events
        .iter()
        .filter(|e| matches!(e, AcpEvent::ToolCall { tool_call_id, .. } if tool_call_id == "tc-opened-1"))
        .count();
    assert_eq!(tool_call_count, 1, "must not emit a second AcpEvent::ToolCall");

    let settled = events
        .iter()
        .rev()
        .find_map(|e| match e {
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                title,
                status,
                raw_input,
                raw_output,
                raw_output_append,
                ..
            } if tool_call_id == "tc-opened-1" && status.as_deref() == Some("completed") => {
                Some((title, raw_input, raw_output, raw_output_append))
            }
            _ => None,
        })
        .expect("synthesized completed ToolCallUpdate");
    assert_eq!(settled.0.as_deref(), Some("ask_question"));
    assert!(settled.3.is_none(), "raw_output_append must be None");
    let raw_input: serde_json::Value =
        serde_json::from_str(settled.1.as_deref().unwrap()).unwrap();
    let raw_output: serde_json::Value =
        serde_json::from_str(settled.2.as_deref().unwrap()).unwrap();
    assert_eq!(raw_input["questions"][0]["question"], "Deploy now?");
    assert_eq!(raw_output["answers"][0]["question"], "Deploy now?");
    assert_eq!(
        raw_output["answers"][0]["selected"],
        serde_json::json!(["(Recommended) Yes"])
    );
    assert_eq!(raw_output["declined"], false);

    {
        let s = state.read().await;
        let tc = s.active_tool_calls.get("tc-opened-1").unwrap();
        assert_eq!(tc.status, crate::acp::session_state::ToolCallStatus::Completed);
        assert_eq!(tc.kind, crate::acp::session_state::ToolKind::Other);
        assert_eq!(tc.label, "ask_question");
        assert_eq!(tc.input.as_ref().unwrap()["questions"][0]["question"], "Deploy now?");
        match &tc.output {
            Some(crate::acp::session_state::ToolCallOutput::Json { value }) => {
                assert_eq!(value, &raw_output);
            }
            other => panic!("expected Json tool call output, got {other:?}"),
        }
    }

    // 3. Trailing agy updates are still suppressed and must not overwrite result
    for wire in [
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-opened-1",
            "status": "in_progress",
        }),
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-opened-1",
            "status": "completed",
            "rawOutput": "clobber",
        }),
    ] {
        let update: SessionUpdate = serde_json::from_value(wire).unwrap();
        emit_conversation_update(
            &state,
            &emitter,
            AgentType::Antigravity,
            update,
            None,
            &mut cache,
            &mut cb,
        )
        .await;
    }
    let s = state.read().await;
    let tc = s.active_tool_calls.get("tc-opened-1").unwrap();
    assert_eq!(tc.status, crate::acp::session_state::ToolCallStatus::Completed);
    assert_eq!(tc.label, "ask_question");
    match &tc.output {
        Some(crate::acp::session_state::ToolCallOutput::Json { value }) => {
            assert_eq!(value, &raw_output);
        }
        other => panic!("expected Json tool call output, got {other:?}"),
    }
    assert!(!s.antigravity_answered_elicitations.contains("tc-opened-1"));
}

#[tokio::test]
async fn antigravity_elicitation_routing_and_builtin_isolation() {
    // Built-in Antigravity
    let (reply, events, state) = run_form_elicitation_with(
        AgentType::Antigravity,
        None,
        antigravity_ask_form("tc-agy-1"),
        true,
        Arc::new(AnswersFirstOption),
    )
    .await;
    assert_eq!(reply, serde_json::json!({"action": "accept", "content": {"q1": "1"}}));
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-agy-1"));
    let card = events
        .iter()
        .find_map(|e| match e {
            AcpEvent::ToolCall {
                tool_call_id,
                title,
                status,
                raw_input,
                raw_output,
                ..
            } if tool_call_id == "tc-agy-1" => Some((title, status, raw_input, raw_output)),
            _ => None,
        })
        .expect("synthesized ask_question card");
    assert_eq!(card.0, "ask_question");
    assert_eq!(card.1, "completed");
    let raw_input: serde_json::Value =
        serde_json::from_str(card.2.as_deref().unwrap()).unwrap();
    let raw_output: serde_json::Value =
        serde_json::from_str(card.3.as_deref().unwrap()).unwrap();
    assert_eq!(raw_input["questions"][0]["question"], "Deploy now?");
    assert_eq!(raw_output["answers"][0]["question"], "Deploy now?");
    assert_eq!(
        raw_output["answers"][0]["selected"],
        serde_json::json!(["(Recommended) Yes"])
    );
    assert_eq!(raw_output["declined"], false);

    // Custom wrapper reporting `agent_info.name == "Antigravity ACP Server"`
    let (reply_wrap, events_wrap, state_wrap) = run_form_elicitation_with(
        AgentType::Custom("test-agy-wrapper"),
        Some((ANTIGRAVITY_CLI_ACP_AGENT_NAME.to_string(), "1.6.1".to_string())),
        antigravity_ask_form("tc-wrap-1"),
        true,
        Arc::new(AnswersFirstOption),
    )
    .await;
    assert_eq!(
        reply_wrap,
        serde_json::json!({"action": "accept", "content": {"q1": "1"}})
    );
    assert!(state_wrap
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-wrap-1"));
    assert!(events_wrap.iter().any(|e| matches!(
        e,
        AcpEvent::ToolCall { tool_call_id, title, .. }
            if tool_call_id == "tc-wrap-1" && title == "ask_question"
    )));

    // Built-in isolation: a different built-in agent spoofing
    // `agent_info.name == "Antigravity ACP Server"` must NOT route to
    // ElicitationPeer::Antigravity.
    let (reply_spoof, events_spoof, state_spoof) = run_form_elicitation_with(
        AgentType::DeepSeek,
        Some((ANTIGRAVITY_CLI_ACP_AGENT_NAME.to_string(), "1.6.1".to_string())),
        antigravity_ask_form("tc-spoof-1"),
        true,
        Arc::new(AnswersFirstOption),
    )
    .await;
    assert_eq!(
        reply_spoof["action"], "accept",
        "spoofed built-in still answers generically: {reply_spoof}"
    );
    assert!(
        state_spoof
            .read()
            .await
            .antigravity_answered_elicitations
            .is_empty(),
        "spoofed built-in must not insert into antigravity_answered_elicitations"
    );
    assert!(
        events_spoof.iter().any(|e| matches!(
            e,
            AcpEvent::ToolCall { tool_call_id, title, .. }
                if tool_call_id == "tc-spoof-1" && title == "request_user_input"
        )),
        "spoofed built-in must keep generic title: {events_spoof:?}"
    );
}

#[test]
fn antigravity_elicitation_routes_custom_agy_via_builtin_family() {
    use crate::acp::custom_registry::{hydrate, hydrate_test_guard};

    struct ResetRegistry;
    impl Drop for ResetRegistry {
        fn drop(&mut self) {
            hydrate(&[]);
        }
    }

    // Custom `agy` binary via builtin_family (even without agent_info).
    // Sync test so `hydrate_test_guard()` is not held across `.await`.
    let _guard = hydrate_test_guard();
    let _reset = ResetRegistry;
    assert!(hydrate(&[custom_binary_agent_def(
        "test-custom-agy-elicit",
        "Custom AGY Elicit",
        "agy",
    )])
    .is_empty());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (reply_custom, events_custom, state_custom) = rt.block_on(run_form_elicitation_with(
        AgentType::Custom("test-custom-agy-elicit"),
        None,
        antigravity_ask_form("tc-cust-1"),
        true,
        Arc::new(AnswersFirstOption),
    ));
    assert_eq!(
        reply_custom,
        serde_json::json!({"action": "accept", "content": {"q1": "1"}})
    );
    assert!(rt.block_on(async {
        state_custom
            .read()
            .await
            .antigravity_answered_elicitations
            .contains("tc-cust-1")
    }));
    assert!(events_custom.iter().any(|e| matches!(
        e,
        AcpEvent::ToolCall { tool_call_id, title, .. }
            if tool_call_id == "tc-cust-1" && title == "ask_question"
    )));
}

#[tokio::test]
async fn antigravity_empty_non_declined_submission_records_declined_live_card() {
    let (reply, events, _) = run_form_elicitation_with(
        AgentType::Antigravity,
        None,
        antigravity_ask_form("tc-empty-1"),
        true,
        Arc::new(FixedOutcomeAnswer(crate::acp::question::QuestionOutcome {
            answers: Vec::new(),
            declined: false,
        })),
    )
    .await;
    assert_eq!(reply, serde_json::json!({"action": "decline"}));
    let raw_output = events
        .iter()
        .find_map(|e| match e {
            AcpEvent::ToolCall {
                tool_call_id,
                raw_output,
                ..
            } if tool_call_id == "tc-empty-1" => raw_output.clone(),
            _ => None,
        })
        .expect("synthesized card");
    let parsed: serde_json::Value = serde_json::from_str(&raw_output).unwrap();
    assert_eq!(parsed, serde_json::json!({"answers": [], "declined": true}));
}

#[tokio::test]
async fn antigravity_disabled_ask_does_not_suppress_updates() {
    let (reply, events, state) = run_form_elicitation_with(
        AgentType::Antigravity,
        None,
        antigravity_ask_form("tc-disabled-1"),
        false,
        Arc::new(AnswersFirstOption),
    )
    .await;
    assert_eq!(reply, serde_json::json!({"action": "decline"}));
    assert!(events
        .iter()
        .all(|e| !matches!(e, AcpEvent::ToolCall { .. })));
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .is_empty());
}

/// Records the questions an elicitation registers and cancels, and never
/// answers any — only a withdrawal can settle them.
#[derive(Default)]
struct UnansweredQuestions {
    pending: tokio::sync::Mutex<Vec<oneshot::Sender<crate::acp::question::QuestionOutcome>>>,
    canceled: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crate::acp::question::SessionQuestionAccess for UnansweredQuestions {
    async fn register_question(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
    ) -> Option<crate::acp::question::RegisteredQuestion> {
        let (tx, rx) = oneshot::channel();
        // Kept alive, so the answer channel stays open and unresolved.
        self.pending.lock().await.push(tx);
        Some(crate::acp::question::RegisteredQuestion {
            question_id: "q-1".to_string(),
            answer_rx: rx,
        })
    }

    async fn ask(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<crate::acp::question::QuestionSpec>,
        _for_input: Option<String>,
        _within: Option<Duration>,
        _gone: CancellationToken,
    ) -> AskAnswer {
        AskAnswer::Waiting
    }

    async fn cancel_question(&self, _parent_connection_id: &str, question_id: &str) {
        self.canceled.lock().unwrap().push(question_id.to_string());
    }

    async fn cancel_questions_by_parent(&self, _parent_connection_id: &str) {}
}

#[tokio::test]
async fn antigravity_withdrawn_elicitation_does_not_suppress_updates() {
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        AgentType::Antigravity,
        None,
        "win".to_string(),
        None,
    )));
    let questions = Arc::new(UnansweredQuestions::default());
    let ask_config = crate::acp::question::QuestionRuntimeConfig::new();
    ask_config
        .set(crate::acp::question::QuestionConfig { enabled: true })
        .await;
    let access: Option<(
        Arc<dyn crate::acp::question::SessionQuestionAccess>,
        crate::acp::question::QuestionRuntimeConfig,
    )> = Some((questions.clone(), ask_config));
    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async move |cx: ConnectionTo<Client>| {
            let req = cx.send_request_to(
                Client,
                CodexElicitationRequest(antigravity_ask_form("tc-withdraw-1")),
            );
            req.cancel()?;
            req.block_task().await
        },
    ));
    let client = tokio::spawn({
        let state = Arc::clone(&state);
        let perms = PendingPermissions::default();
        Client
            .builder()
            .on_receive_request(
                async move |req: CodexElicitationRequest,
                            responder: Responder<serde_json::Value>,
                            cx: ConnectionTo<Agent>| {
                    handle_elicitation_request(
                        &cx,
                        &access,
                        &perms,
                        &state,
                        &EventEmitter::Noop,
                        "conn-test",
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                },
                on_receive_request!(),
            )
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
    });
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("a withdrawn elicitation is answered without the user")
        .expect("agent task")
        .expect("a cancel response, not an error");
    client.abort();
    assert_eq!(response["action"], "cancel", "{response}");
    assert_eq!(
        questions.canceled.lock().unwrap().as_slice(),
        ["q-1"],
        "the withdrawn question card must be cancelled"
    );
    let events: Vec<AcpEvent> = state
        .read()
        .await
        .in_process_events_after(0)
        .map(|events| events.iter().map(|e| e.payload.clone()).collect())
        .unwrap_or_default();
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, AcpEvent::ToolCall { .. })),
        "withdrawn elicitation must not emit a synthesized card: {events:?}"
    );
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .is_empty());
    assert!(
        !suppress_antigravity_answered_elicitation_update(
            &state,
            "tc-withdraw-1",
            Some(&agent_client_protocol::schema::v1::ToolCallStatus::Completed),
        )
        .await,
        "withdrawn elicitation must not suppress trailing tool_call_update"
    );
}

#[tokio::test]
async fn antigravity_elicitation_update_suppression_reopen_and_turn_clear() {
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-agy".to_string(),
        AgentType::Antigravity,
        None,
        "win".to_string(),
        None,
    )));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    async fn send(
        state: &Arc<RwLock<SessionState>>,
        cache: &mut ToolCallOutputCache,
        cb: &mut CodeBuddyLiveState,
        wire: serde_json::Value,
    ) {
        let update: SessionUpdate = serde_json::from_value(wire).unwrap();
        emit_conversation_update(
            state,
            &EventEmitter::Noop,
            AgentType::Antigravity,
            update,
            None,
            cache,
            cb,
        )
        .await;
    }

    // 1. Opening tool_call(in_progress)
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "tc-1",
            "name": "ask_question",
            "title": "Run ask_question",
            "kind": "other",
            "status": "in_progress",
            "rawInput": {"questions": [{"question": "  Q?  "}]},
        }),
    )
    .await;
    // 2. Pre-elicitation tool_call_update(pending) passes through
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "status": "pending",
        }),
    )
    .await;
    assert_eq!(
        state
            .read()
            .await
            .active_tool_calls
            .get("tc-1")
            .unwrap()
            .status,
        crate::acp::session_state::ToolCallStatus::Pending
    );

    // 3. Simulated answered elicitation: insert id + emit synthesized completed card
    state
        .write()
        .await
        .antigravity_answered_elicitations
        .insert("tc-1".to_string());
    emit_with_state(
        &state,
        &emitter,
        AcpEvent::ToolCall {
            tool_call_id: "tc-1".to_string(),
            title: "ask_question".to_string(),
            kind: "other".to_string(),
            status: "completed".to_string(),
            content: None,
            raw_input: Some(r#"{"questions":[{"question":"Q?"}]}"#.to_string()),
            raw_output: Some(r#"{"answers":[],"declined":false}"#.to_string()),
            locations: None,
            meta: None,
            images: None,
        },
    )
    .await;

    // 4. Trailing non-terminal update is dropped, id retained
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "status": "in_progress",
            "rawInput": {"questions": [{"question": "  Q?  "}]},
        }),
    )
    .await;
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-1"));
    assert_eq!(
        state
            .read()
            .await
            .active_tool_calls
            .get("tc-1")
            .unwrap()
            .status,
        crate::acp::session_state::ToolCallStatus::Completed
    );

    // 5. Trailing terminal update (even with non-null rawOutput) is dropped, id removed
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "status": "completed",
            "rawOutput": "clobber",
        }),
    )
    .await;
    assert!(!state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-1"));
    {
        let guard = state.read().await;
        let tc = guard.active_tool_calls.get("tc-1").unwrap();
        assert_eq!(tc.status, crate::acp::session_state::ToolCallStatus::Completed);
        assert_eq!(tc.label, "ask_question");
        assert_eq!(
            tc.input,
            Some(serde_json::json!({"questions": [{"question": "Q?"}]}))
        );
        match &tc.output {
            Some(crate::acp::session_state::ToolCallOutput::Json { value }) => {
                assert_eq!(
                    value,
                    &serde_json::json!({"answers": [], "declined": false})
                );
            }
            other => panic!("expected synthesized json output, got {other:?}"),
        }
    }

    // 6. Variant: status `failed` drops and removes id
    state
        .write()
        .await
        .antigravity_answered_elicitations
        .insert("tc-1".to_string());
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "status": "failed",
        }),
    )
    .await;
    assert!(!state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-1"));
    assert_eq!(
        state
            .read()
            .await
            .active_tool_calls
            .get("tc-1")
            .unwrap()
            .status,
        crate::acp::session_state::ToolCallStatus::Completed
    );

    // 7. Fresh wire SessionUpdate::ToolCall reopens a suppressed id
    state
        .write()
        .await
        .antigravity_answered_elicitations
        .insert("tc-1".to_string());
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "tc-1",
            "name": "bash",
            "title": "Run bash",
            "kind": "execute",
            "status": "in_progress",
        }),
    )
    .await;
    assert!(!state
        .read()
        .await
        .antigravity_answered_elicitations
        .contains("tc-1"));
    send(
        &state,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "status": "failed",
            "rawOutput": "real failure",
        }),
    )
    .await;
    assert_eq!(
        state
            .read()
            .await
            .active_tool_calls
            .get("tc-1")
            .unwrap()
            .status,
        crate::acp::session_state::ToolCallStatus::Failed
    );

    // 8. TurnComplete clears any leftover suppressed ids
    state
        .write()
        .await
        .antigravity_answered_elicitations
        .insert("tc-leftover".to_string());
    state.write().await.apply_event(&AcpEvent::TurnComplete {
        origin: Default::default(),
        agents_at_work: false,
        failure: None,
        session_id: "s".to_string(),
        stop_reason: "end_turn".to_string(),
        agent_type: AgentType::Antigravity.to_string(),
    });
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .is_empty());

    // 9. begin_agent_initiated_turn also clears leftover suppressed ids
    state
        .write()
        .await
        .antigravity_answered_elicitations
        .insert("tc-leftover-agent-turn".to_string());
    assert!(state.write().await.begin_agent_initiated_turn());
    assert!(state
        .read()
        .await
        .antigravity_answered_elicitations
        .is_empty());
}
