//! Native config home tests: every reader and writer follows the agent's env.

use super::*;

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn json(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap()
}

/// What the tests put in the default home's `~/.codex/config.toml`.
const DEFAULT_TOML: &str = "model = \"default\"\n";

/// A launch env over `home`, a home of the test's own, with `pairs` on
/// top. Every home variable these tests read is named (an empty value
/// removes it), so nothing comes from the machine running them.
fn env_over(home: &Path, pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([(CHILD_HOME_KEY.to_string(), text(home))]);
    for key in [
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "PI_CODING_AGENT_DIR",
        "GROK_HOME",
    ] {
        env.insert(key.to_string(), String::new());
    }
    for (key, value) in pairs {
        env.insert(key.to_string(), value.to_string());
    }
    env
}

/// No home variable set: exactly the paths the settings page always used.
#[test]
fn unset_homes_give_todays_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let env = env_over(&home, &[]);

    assert_eq!(
        agent_native_home(AgentType::ClaudeCode, &env),
        Some(home.join(".claude"))
    );
    assert_eq!(
        agent_local_config_path(AgentType::ClaudeCode, &env),
        Some(home.join(".claude").join("settings.json"))
    );
    assert_eq!(
        claude_global_config_path(&env),
        Some(home.join(".claude.json"))
    );
    assert_eq!(
        agent_native_home(AgentType::Codex, &env),
        Some(home.join(".codex"))
    );
    assert_eq!(
        agent_native_home(AgentType::Pi, &env),
        Some(home.join(".pi").join("agent"))
    );
    assert_eq!(
        grok_config_toml_path(&env),
        Some(home.join(".grok").join("config.toml"))
    );

    write(&home.join(".codex").join("config.toml"), DEFAULT_TOML);
    let read = load_codex_config_toml_raw(&env);
    assert_eq!(read.as_deref(), Some(DEFAULT_TOML));
}

/// Each home variable moves the native files under it, and the default
/// home is neither read nor written.
#[test]
fn set_homes_move_the_native_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let claude = tmp.path().join("claude-b");
    let codex = tmp.path().join("codex-b");
    let pi = tmp.path().join("pi-b");
    let (claude_text, codex_text, pi_text) = (text(&claude), text(&codex), text(&pi));
    let env = env_over(
        &home,
        &[
            ("CLAUDE_CONFIG_DIR", claude_text.as_str()),
            ("CODEX_HOME", codex_text.as_str()),
            ("PI_CODING_AGENT_DIR", pi_text.as_str()),
        ],
    );

    // Claude: settings.json, CLAUDE.md and .claude.json are the config dir's.
    assert_eq!(
        agent_local_config_path(AgentType::ClaudeCode, &env),
        Some(claude.join("settings.json"))
    );
    assert_eq!(
        agent_system_instructions_path(AgentType::ClaudeCode, &env),
        Some(claude.join("CLAUDE.md"))
    );
    assert_eq!(
        claude_global_config_path(&env),
        Some(claude.join(".claude.json"))
    );

    // Codex: config.toml and auth.json come from CODEX_HOME, not ~/.codex.
    write(&home.join(".codex").join("config.toml"), DEFAULT_TOML);
    write(&codex.join("config.toml"), "model = \"account-b\"\n");
    write(&codex.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-b"}"#);
    let read = load_codex_config_toml_raw(&env);
    assert_eq!(read.as_deref(), Some("model = \"account-b\"\n"));
    let projected = load_agent_local_config_json(AgentType::Codex, &env);
    let projected = json(&projected.expect("codex config"));
    assert_eq!(projected["model"], "account-b");
    assert_eq!(projected["apiKey"], "sk-b");

    // Pi: settings.json and auth.json live in PI_CODING_AGENT_DIR.
    assert_eq!(agent_native_home(AgentType::Pi, &env), Some(pi.clone()));
    write(&pi.join("settings.json"), r#"{"defaultModel":"model-b"}"#);
    write(
        &pi.join("auth.json"),
        r#"{"openai":{"type":"api_key","key":"sk-pi"}}"#,
    );
    let pi_dir = agent_native_home(AgentType::Pi, &env).unwrap();
    let pi_config = load_pi_config_at(&pi_dir);
    assert_eq!(pi_config.default_model.as_deref(), Some("model-b"));
    assert_eq!(pi_config.auth_providers, ["openai"]);
    let pi_key = pi_stored_api_key_at(&pi_dir, "openai");
    assert_eq!(pi_key.as_deref(), Some("sk-pi"));

    // Pi expands a leading `~` against the child's home, as pi itself does.
    let tilde = env_over(&home, &[("PI_CODING_AGENT_DIR", "~/pi-c")]);
    assert_eq!(
        agent_native_home(AgentType::Pi, &tilde),
        Some(home.join("pi-c"))
    );
}

/// A settings save lands in the agent's own home and reads back from it;
/// the default home is left alone.
#[test]
fn a_save_writes_the_agents_own_settings_file() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let claude = tmp.path().join("claude-b");
    let claude_text = text(&claude);
    let env = env_over(&home, &[("CLAUDE_CONFIG_DIR", claude_text.as_str())]);

    let patch = Some(r#"{"model":"opus"}"#);
    persist_agent_local_config_json(AgentType::ClaudeCode, &env, patch).expect("persist");
    let written = fs::read_to_string(claude.join("settings.json")).unwrap();
    assert_eq!(json(&written)["model"], "opus");
    let loaded = load_agent_local_config_json(AgentType::ClaudeCode, &env);
    assert_eq!(json(&loaded.expect("read back"))["model"], "opus");
    assert!(!home.exists());
}

/// Claude Code keeps `.claude.json` beside the default config dir, inside
/// a configured one, and a legacy `.config.json` there wins either way.
#[test]
fn claude_global_config_moves_with_the_config_dir_and_a_legacy_file_wins() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let dir = tmp.path().join("claude-b");
    let dir_text = text(&dir);
    let unset = env_over(&home, &[]);
    let set = env_over(&home, &[("CLAUDE_CONFIG_DIR", dir_text.as_str())]);

    assert_eq!(
        claude_global_config_path(&unset),
        Some(home.join(".claude.json"))
    );
    assert_eq!(
        claude_global_config_path(&set),
        Some(dir.join(".claude.json"))
    );

    write(&dir.join(".config.json"), "{}");
    assert_eq!(
        claude_global_config_path(&set),
        Some(dir.join(".config.json"))
    );
    write(&home.join(".claude").join(".config.json"), "{}");
    assert_eq!(
        claude_global_config_path(&unset),
        Some(home.join(".claude").join(".config.json"))
    );
}

/// The configured dir is used as written: Claude Code names its keychain
/// item after the literal path, so a link to it is not resolved.
#[cfg(unix)]
#[test]
fn a_configured_home_is_used_as_written() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    fs::create_dir_all(&real).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let link_text = text(&link);
    let env = env_over(
        &tmp.path().join("home"),
        &[("CLAUDE_CONFIG_DIR", link_text.as_str())],
    );
    assert_eq!(
        agent_native_home(AgentType::ClaudeCode, &env),
        Some(link.clone())
    );
    assert_eq!(
        agent_local_config_path(AgentType::ClaudeCode, &env),
        Some(link.join("settings.json"))
    );
}

/// A home that cannot be located is never swapped for the default one: a
/// read finds nothing, and a write is refused with the default untouched.
#[test]
fn an_unlocatable_home_is_refused_not_defaulted() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write(&home.join(".codex").join("config.toml"), DEFAULT_TOML);
    let mut relative = env_over(&home, &[("CLAUDE_CONFIG_DIR", "claude-b")]);
    relative.insert("CODEX_HOME".to_string(), "codex-b".to_string());
    assert_eq!(agent_native_home(AgentType::ClaudeCode, &relative), None);
    let settings = agent_local_config_path(AgentType::ClaudeCode, &relative);
    assert_eq!(settings, None);
    assert_eq!(claude_global_config_path(&relative), None);
    assert_eq!(agent_native_home(AgentType::Codex, &relative), None);
    assert_eq!(load_codex_config_toml_raw(&relative), None);

    let err = persist_agent_local_config_json(
        AgentType::ClaudeCode,
        &relative,
        Some(r#"{"model":"opus"}"#),
    )
    .expect_err("no home to write");
    assert!(err.to_string().contains("cannot locate"), "{err}");
    assert!(!home.join(".claude").exists());

    // With the home itself removed, the default cannot be named either.
    let mut removed = env_over(&home, &[]);
    removed.insert(CHILD_HOME_KEY.to_string(), String::new());
    assert_eq!(agent_native_home(AgentType::ClaudeCode, &removed), None);
    assert_eq!(claude_global_config_path(&removed), None);
}

/// A Codex save whose home cannot be located is refused before anything
/// is written, rather than committed into `~/.codex`.
#[tokio::test]
async fn a_codex_save_with_no_locatable_home_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let env = env_over(&home, &[("CODEX_HOME", "codex-b")]);
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let change = crate::commands::codex_catalog::CodexUserChange::reapply(
        crate::acp::codex_catalog_commit::FetchPolicy::Never,
    );
    let err = commit_codex_change(&db, &env, &change)
        .await
        .expect_err("no home to write");
    assert!(err.to_string().contains("cannot locate"), "{err}");
    assert!(!home.exists());
}

/// The other agents' native files follow their own home variables too.
#[test]
fn other_agents_native_files_follow_their_home_variables() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = |name: &str| tmp.path().join(name);
    let mut env = env_over(&dir("home"), &[]);
    for (key, name) in [
        ("GROK_HOME", "grok"),
        ("KIMI_CODE_HOME", "kimi"),
        ("QODER_CONFIG_DIR", "qoder"),
        ("CURSOR_CONFIG_DIR", "cursor"),
        ("CLINE_DATA_DIR", "cline"),
        ("GEMINI_CLI_HOME", "gemini"),
        ("GEMINI_HOME", "agy"),
    ] {
        env.insert(key.to_string(), text(&dir(name)));
    }
    env.insert("CLINE_PROVIDER_SETTINGS_PATH".to_string(), String::new());

    assert_eq!(
        grok_config_toml_path(&env),
        Some(dir("grok").join("config.toml"))
    );
    assert_eq!(
        agent_local_config_path(AgentType::KimiCode, &env),
        Some(dir("kimi").join("config.toml"))
    );
    assert_eq!(
        agent_local_config_path(AgentType::Qoder, &env),
        Some(dir("qoder").join("settings.json"))
    );
    assert_eq!(
        cursor_cli_config_path(&env),
        Some(dir("cursor").join("cli-config.json"))
    );
    assert_eq!(
        agent_local_config_path(AgentType::Cline, &env),
        Some(dir("cline").join("settings").join("providers.json"))
    );
    assert_eq!(
        agent_local_config_path(AgentType::Gemini, &env),
        Some(dir("gemini").join(".gemini").join("settings.json"))
    );
    assert_eq!(
        agent_local_config_path(AgentType::Antigravity, &env),
        Some(dir("agy").join("antigravity-cli").join("settings.json"))
    );

    let grok_toml = "[ui]\npermission_mode = \"dontAsk\"\n";
    persist_grok_native_config_files(&env, Some(grok_toml)).expect("grok");
    let mode = grok_launch_permission_mode_for_env(&env);
    assert_eq!(mode.as_deref(), Some("dontAsk"));
    persist_qoder_settings(&env, "{\"a\": 1}").expect("qoder");
    assert!(dir("qoder").join("settings.json").is_file());
    persist_cursor_cli_config(&env, "{}").expect("cursor");
    assert!(dir("cursor").join("cli-config.json").is_file());
    seed_kimi_synthetic_credential(&env).expect("kimi");
    assert!(kimi_credential_present(&env));
    assert!(dir("kimi").join("credentials").join("kimi-code.json").is_file());
    assert!(!dir("home").exists());
}

/// The staleness fingerprint reads the native file of the env it is
/// given, so an edit to an account's own settings marks its sessions stale.
#[test]
fn the_fingerprint_reads_the_launch_envs_native_file() {
    let tmp = tempfile::tempdir().unwrap();
    let claude = tmp.path().join("claude-b");
    let claude_text = text(&claude);
    let env = env_over(
        &tmp.path().join("home"),
        &[("CLAUDE_CONFIG_DIR", claude_text.as_str())],
    );
    let before = fingerprint_config(AgentType::ClaudeCode, &env);
    write(&claude.join("settings.json"), r#"{"model":"opus"}"#);
    assert_ne!(before, fingerprint_config(AgentType::ClaudeCode, &env));
}

/// The Codex model catalog's page and refresh work in the home the default
/// account's settings name, and nowhere when that is no usable folder.
#[tokio::test]
async fn the_default_codex_home_follows_the_settings_row() {
    let tmp = tempfile::tempdir().unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[agent_setting_service::AgentDefaultInput {
            agent_type: AgentType::Codex,
            registry_id: AgentType::Codex.as_wire().into_owned(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    let home = text(&tmp.path().join("codex-b"));
    for (set, expected) in [
        (home.as_str(), Some(tmp.path().join("codex-b"))),
        ("codex-b", None),
    ] {
        let env = serde_json::json!({ "CODEX_HOME": set }).to_string();
        agent_setting_service::update_preferences(&db.conn, AgentType::Codex, true, Some(env))
            .await
            .unwrap();
        assert_eq!(default_codex_home(&db).await.ok(), expected, "{set}");
    }
}
