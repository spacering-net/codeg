//! Tests of the `settings` area.

use super::*;
use crate::sources::mask::{mask, mask_env, mask_text};

#[test]
fn parse_provider_model_emits_claude_custom_model_option_trio() {
    // A Claude provider that defines the custom model option must surface all
    // three ANTHROPIC_CUSTOM_MODEL_OPTION* env vars (Some => set) alongside
    // the standard model fields.
    let raw = r#"{
            "main": "gw/opus",
            "customOption": "gw/opus-preview",
            "customOptionName": "Gateway Opus",
            "customOptionDescription": "via gateway"
        }"#;
    let out = parse_provider_model(AgentType::ClaudeCode, Some(raw));
    assert_eq!(
        out.get("ANTHROPIC_CUSTOM_MODEL_OPTION"),
        Some(&Some("gw/opus-preview".to_string()))
    );
    assert_eq!(
        out.get("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
        Some(&Some("Gateway Opus".to_string()))
    );
    assert_eq!(
        out.get("ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION"),
        Some(&Some("via gateway".to_string()))
    );
    assert_eq!(out.get("ANTHROPIC_MODEL"), Some(&Some("gw/opus".to_string())));

    // Omitted custom keys are authoritative clears (None => remove from env),
    // matching the five model fields' overwrite semantics.
    let bare = parse_provider_model(AgentType::ClaudeCode, Some(r#"{"main":"x"}"#));
    assert_eq!(bare.get("ANTHROPIC_CUSTOM_MODEL_OPTION"), Some(&None));
    assert_eq!(bare.get("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"), Some(&None));
    assert_eq!(
        bare.get("ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION"),
        Some(&None)
    );
}

#[test]
fn parse_provider_model_emits_claude_default_fable_model() {
    // `fable` is a provider-owned pin like the other model fields: a value
    // sets ANTHROPIC_DEFAULT_FABLE_MODEL (trimmed), and an omitted one is an
    // authoritative clear, so the previous provider's Fable pin cannot
    // survive a bind or a provider edit.
    let out = parse_provider_model(
        AgentType::ClaudeCode,
        Some(r#"{"opus":"gw/opus","fable":" gw/fable "}"#),
    );
    assert_eq!(
        out.get("ANTHROPIC_DEFAULT_FABLE_MODEL"),
        Some(&Some("gw/fable".to_string()))
    );
    assert_eq!(
        out.get("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        Some(&Some("gw/opus".to_string()))
    );

    let bare = parse_provider_model(AgentType::ClaudeCode, Some(r#"{"main":"x"}"#));
    assert_eq!(bare.get("ANTHROPIC_DEFAULT_FABLE_MODEL"), Some(&None));
}

#[test]
fn parse_provider_model_codex_uses_default_slug() {
    // A structured codex catalog resolves OPENAI_MODEL to its default slug,
    // not the whole JSON blob.
    let raw = r#"{"models":[{"slug":"gw/a","base":"gpt-5.4"},{"slug":"gw/b","base":"gpt-5.4"}],"default":"gw/b"}"#;
    let out = parse_provider_model(AgentType::Codex, Some(raw));
    assert_eq!(out.get("OPENAI_MODEL"), Some(&Some("gw/b".to_string())));

    // A legacy plain slug passes through as the model.
    let legacy = parse_provider_model(AgentType::Codex, Some("gpt-5.5"));
    assert_eq!(legacy.get("OPENAI_MODEL"), Some(&Some("gpt-5.5".to_string())));

    // No models → OPENAI_MODEL cleared (None).
    let empty = parse_provider_model(AgentType::Codex, Some(r#"{"models":[]}"#));
    assert_eq!(empty.get("OPENAI_MODEL"), Some(&None));
}

#[test]
fn fingerprint_config_is_deterministic_and_excludes_volatile_keys() {
    let agent = AgentType::Codex;
    let mut env = BTreeMap::new();
    env.insert("OPENAI_BASE_URL".to_string(), "https://a".to_string());
    env.insert("OPENAI_API_KEY".to_string(), "k1".to_string());

    // `fingerprint_config` folds in the on-disk native config, so this test
    // must pin CODEX_HOME the way the Grok/Cursor fingerprint tests below
    // pin theirs. Reading the developer's real ~/.codex would make the
    // "same inputs → same fingerprint" assertions depend on whether another
    // test happened to be inside its own `temp_env` CODEX_HOME scope at the
    // time — temp_env mutates the process environment, and only tests that
    // take its lock are serialized against each other.
    let dir = tempfile::tempdir().expect("tempdir");
    temp_env::with_var("CODEX_HOME", Some(dir.path()), || {
        // Same inputs → same fingerprint (the native-config read is
        // identical across all calls in this test, so only the env varies).
        let fp1 = fingerprint_config(agent, &env);
        assert_eq!(fp1, fingerprint_config(agent, &env));

        // Changing a real config value changes the fingerprint.
        let mut env_changed = env.clone();
        env_changed.insert("OPENAI_API_KEY".to_string(), "k2".to_string());
        assert_ne!(fp1, fingerprint_config(agent, &env_changed));

        // The per-launch volatile key is excluded — adding it must NOT
        // change the fingerprint (otherwise OpenClaw would look stale once a
        // real session id is assigned and the reset flag drops).
        let mut env_volatile = env.clone();
        env_volatile.insert("OPENCLAW_RESET_SESSION".to_string(), "1".to_string());
        assert_eq!(fp1, fingerprint_config(agent, &env_volatile));

        // Nor the connection's own id, which every spawn adds and no
        // settings save recomputes.
        let mut env_caller = env.clone();
        env_caller.insert(
            crate::cli_run::CLI_CALLER_ENV.to_string(),
            "6f1c0e1e-connection".to_string(),
        );
        assert_eq!(fp1, fingerprint_config(agent, &env_caller));
    });
}

#[test]
fn grok_fingerprint_tracks_config_toml_changes() {
    // Grok's ~/.grok/config.toml is edited via the Grok settings panel but
    // is NOT in `agent_local_config_path`, so `fingerprint_config` must fold
    // it in explicitly — otherwise `refresh_config_staleness` never marks a
    // running Grok session restart-required after a config.toml change.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    temp_env::with_var("GROK_HOME", Some(dir.path()), || {
        let env: BTreeMap<String, String> = BTreeMap::new();
        let empty_fp = fingerprint_config(AgentType::Grok, &env);

        std::fs::write(&path, "[models]\ndefault_reasoning_effort = \"low\"\n")
            .expect("write low");
        let low_fp = fingerprint_config(AgentType::Grok, &env);
        assert_ne!(
            empty_fp, low_fp,
            "adding ~/.grok/config.toml must change the fingerprint"
        );

        std::fs::write(&path, "[models]\ndefault_reasoning_effort = \"high\"\n")
            .expect("write high");
        let high_fp = fingerprint_config(AgentType::Grok, &env);
        assert_ne!(
            low_fp, high_fp,
            "changing default_reasoning_effort must change the fingerprint"
        );
    });
}

#[test]
fn cursor_fingerprint_tracks_cli_config_changes() {
    // Cursor's ~/.cursor/cli-config.json (permission rules / sandbox) is
    // edited via the Cursor settings panel but is NOT in
    // `agent_local_config_path`, so `fingerprint_config` must fold it in
    // explicitly — otherwise a permission-rule change never marks a running
    // Cursor session restart-required.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cli-config.json");
    temp_env::with_var("CURSOR_CONFIG_DIR", Some(dir.path()), || {
        let env: BTreeMap<String, String> = BTreeMap::new();
        let empty_fp = fingerprint_config(AgentType::Cursor, &env);

        std::fs::write(&path, "{\"permissions\":{\"allow\":[\"Shell(ls)\"]}}")
            .expect("write allow");
        let allow_fp = fingerprint_config(AgentType::Cursor, &env);
        assert_ne!(
            empty_fp, allow_fp,
            "adding cli-config.json must change the fingerprint"
        );

        std::fs::write(&path, "{\"permissions\":{\"deny\":[\"Shell(rm)\"]}}")
            .expect("write deny");
        let deny_fp = fingerprint_config(AgentType::Cursor, &env);
        assert_ne!(
            allow_fp, deny_fp,
            "changing permission rules must change the fingerprint"
        );
    });
}

#[test]
fn kimi_parse_provider_model_uses_kimi_model_name() {
    let out = parse_provider_model(AgentType::KimiCode, Some("kimi-for-coding"));
    assert_eq!(
        out.get("KIMI_MODEL_NAME"),
        Some(&Some("kimi-for-coding".to_string()))
    );
    assert!(!out.contains_key("OPENAI_MODEL"));
}

/// An agent as the backend has read it, its files and env full of keys.
fn agent_with_keys(kind: AgentType, config_json: serde_json::Value) -> AcpAgentInfo {
    AcpAgentInfo {
        agent_type: kind,
        skills_capable: false,
        registry_id: "agent".to_string(),
        registry_version: None,
        supports_custom_version: false,
        name: "Agent".to_string(),
        description: String::new(),
        available: true,
        distribution_type: "npx".to_string(),
        is_acp_adapter: false,
        install_url: None,
        supports_self_update: false,
        custom_source: None,
        enabled: true,
        sort_order: 0,
        installed_version: None,
        env: BTreeMap::from([
            ("MY_API_KEY".to_string(), "sk-test-0000a1b2".to_string()),
            ("HTTPS_PROXY".to_string(), "http://proxy".to_string()),
        ]),
        host_tools_agent_mode: false,
        config_json: Some(config_json.to_string()),
        config_file_path: None,
        system_instructions_file_path: None,
        system_instructions_content: None,
        codex_auth_json: Some(
            r#"{"OPENAI_API_KEY":null,"tokens":{"id_token":"sk-test-1","access_token":"sk-test-2","refresh_token":"sk-test-3"}}"#
                .to_string(),
        ),
        codex_config_toml: Some("experimental_bearer_token = \"sk-test-0000a1b2\"".to_string()),
        codex_model_catalog: None,
        codex_sandbox_settings: None,
        hermes_config_yaml: Some("model:\n  api_key: sk-test-0000a1b2\n".to_string()),
        grok_config_toml: Some("[model.glm]\napi_key = \"sk-test-0000a1b2\"\n".to_string()),
        grok_settings: Some(GrokSettings {
            custom_api_key: Some("sk-test-0000a1b2".to_string()),
            ..Default::default()
        }),
        cursor_cli_config_json: Some(r#"{"token":"sk-test-0000a1b2"}"#.to_string()),
        cursor_settings: None,
        claude_model_picker: None,
        icon_url: None,
        extension: None,
    }
}

#[test]
fn an_agent_leaves_the_backend_without_a_key() {
    let file = serde_json::json!({"env": {"ANTHROPIC_AUTH_TOKEN": "sk-test-0000a1b2"}});
    // Kimi's is a projection: its key is named `key`, and the whole file is
    // one string in it.
    let projection = serde_json::json!({
        "key": "sk-test-0000a1b2",
        "rawConfigToml": "api_key = \"sk-test-0000a1b2\"\n",
    });
    for (kind, config_json) in [
        (AgentType::ClaudeCode, file),
        (AgentType::KimiCode, projection),
    ] {
        let agent = without_keys(agent_with_keys(kind, config_json));
        let shown = serde_json::to_string(&agent).unwrap();
        assert!(!shown.contains("sk-test"), "{shown}");
        assert!(agent.env["MY_API_KEY"].ends_with("a1b2"));
        assert_eq!(agent.env["HTTPS_PROXY"], "http://proxy");
    }
}

/// What the page sends back untouched keeps the stored key.
#[tokio::test]
async fn a_masked_key_saves_as_the_stored_one() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let home = tempfile::tempdir().unwrap();
    let settings_path = home.path().join("settings.json");
    fs::write(
        &settings_path,
        r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-test-file-a1b2","HTTPS_PROXY":"http://proxy"}}"#,
    )
    .unwrap();
    let env = BTreeMap::from([
        (
            "CLAUDE_CONFIG_DIR".to_string(),
            home.path().display().to_string(),
        ),
        ("MY_API_KEY".to_string(), "sk-test-env-c3d4".to_string()),
    ]);
    for (enabled, sent) in [(true, env.clone()), (false, mask_env(&env))] {
        acp_update_agent_env_core(
            AgentType::ClaudeCode,
            enabled,
            sent,
            &db,
            &EventEmitter::Noop,
        )
        .await
        .unwrap();
    }
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::ClaudeCode)
        .await
        .unwrap()
        .unwrap();
    assert!(!setting.enabled);
    assert_eq!(setting_env_overlay(Some(&setting)), env);

    // Of a key replaced since, or under another name: nothing is stored.
    for (name, key) in [("MY_API_KEY", "sk-test-old-ffff"), ("MY_TOKEN", "sk-test-env-c3d4")] {
        let sent = BTreeMap::from([(name.to_string(), mask(key))]);
        let err =
            acp_update_agent_env_core(AgentType::ClaudeCode, true, sent, &db, &EventEmitter::Noop)
                .await
                .unwrap_err();
        assert!(err.to_string().contains("Enter the value again"), "{err}");
        let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::ClaudeCode)
            .await
            .unwrap();
        assert_eq!(setting_env_overlay(setting.as_ref()), env);
    }

    let shown = mask_text(&load_agent_local_config_json(AgentType::ClaudeCode, &env).unwrap());
    assert!(!shown.contains("sk-test"), "{shown}");
    let edited = shown.replace("http://proxy", "http://other");
    save_config(&db, AgentType::ClaudeCode, Some(edited), None)
        .await
        .unwrap();
    let file: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(file["env"]["ANTHROPIC_AUTH_TOKEN"], "sk-test-file-a1b2");
    assert_eq!(file["env"]["HTTPS_PROXY"], "http://other");

    // The key of the file changed since: the page's mask is of another one.
    fs::write(
        &settings_path,
        r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-test-file-ffff"}}"#,
    )
    .unwrap();
    let err = save_config(&db, AgentType::ClaudeCode, Some(shown), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("changed since"), "{err}");
}

async fn save_config(
    db: &AppDatabase,
    kind: AgentType,
    config_json: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
) -> Result<(), AcpError> {
    acp_update_agent_config_core(
        kind,
        config_json,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        grok_structured,
        None,
        None,
        db,
        &EventEmitter::Noop,
    )
    .await
}

/// Grok's custom model keeps its key when its form is saved with the mask.
#[tokio::test]
async fn a_masked_key_of_groks_custom_model_is_the_stored_one() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    fs::write(
        &path,
        "[models]\ndefault = \"glm\"\n\n[model.glm]\nmodel = \"glm\"\n\
         base_url = \"https://gw/v1\"\napi_key = \"sk-test-0000a1b2\"\n",
    )
    .unwrap();
    acp_update_agent_env_core(
        AgentType::Grok,
        true,
        BTreeMap::from([("GROK_HOME".to_string(), home.path().display().to_string())]),
        &db,
        &EventEmitter::Noop,
    )
    .await
    .unwrap();
    let structured = GrokStructuredConfig {
        custom_model_id: Some("glm".to_string()),
        custom_base_url: Some("https://gw2/v1".to_string()),
        custom_api_key: Some(mask("sk-test-0000a1b2")),
        ..Default::default()
    };
    save_config(&db, AgentType::Grok, None, Some(structured.clone()))
        .await
        .unwrap();
    let written = fs::read_to_string(&path).unwrap();
    let saved = parse_grok_settings(&written);
    assert_eq!(saved.custom_base_url.as_deref(), Some("https://gw2/v1"));
    assert_eq!(saved.custom_api_key.as_deref(), Some("sk-test-0000a1b2"));

    // The mask of a key that is there no longer.
    let structured = GrokStructuredConfig {
        custom_api_key: Some(mask("sk-test-0000ffff")),
        ..structured
    };
    save_config(&db, AgentType::Grok, None, Some(structured))
        .await
        .unwrap_err();
    assert_eq!(fs::read_to_string(&path).unwrap(), written);
}
