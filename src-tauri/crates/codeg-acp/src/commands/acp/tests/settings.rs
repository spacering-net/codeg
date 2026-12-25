//! Tests of the `settings` area.

use super::*;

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

// Model providers are not offered for MiniMax Code, but the API accepts one
// for any agent type; binding it would persist OPENAI_MODEL.
#[tokio::test]
async fn minimax_code_refuses_a_model_provider_binding() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let provider = crate::db::service::model_provider_service::create_single(
        &db.conn,
        "p",
        crate::models::model_provider::ProviderProtocol::OpenaiChat,
        "https://example.test/v1",
        "k",
    )
    .await;
    let err = acp_update_agent_env_core(
        AgentType::MiniMaxCode,
        true,
        BTreeMap::new(),
        Some(ProviderBindingRequest {
            provider_id: provider.id,
            protocol: None,
            model: Some("unexpected-model".to_string()),
        }),
        &db,
        &EventEmitter::Noop,
    )
    .await
    .expect_err("the bind is refused");
    assert!(err.to_string().contains("cannot be bound"), "{err}");
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::MiniMaxCode)
        .await
        .unwrap()
        .expect("the defaults row exists");
    assert_eq!(setting.model_provider_id, None);
    assert!(
        !setting
            .env_json
            .as_deref()
            .unwrap_or_default()
            .contains("OPENAI_MODEL"),
        "{:?}",
        setting.env_json
    );
}

/// Antigravity binds a provider's OpenAI Chat endpoint first, its Gemini
/// one when asked: the launch points `agy acp`'s model gateway at it in
/// that format, the binding's default model is the CLI's, and declared
/// reasoning levels become the gateway's model list.
#[tokio::test]
async fn antigravity_binds_a_provider_as_its_model_gateway() {
    use crate::models::model_provider::{ProviderEndpoint, ProviderProtocol};
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let gw = crate::db::service::model_provider_service::create(
        &db.conn,
        crate::db::service::model_provider_service::ProviderFields {
            name: "GW".into(),
            api_key: "sk-gw".into(),
            endpoints: vec![
                ProviderEndpoint {
                    protocol: ProviderProtocol::Gemini,
                    base_url: "https://gw/gemini".into(),
                },
                ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiChat,
                    base_url: "https://gw/v1".into(),
                },
                ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiResponses,
                    base_url: "https://gw/responses".into(),
                },
            ],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let bind = |protocol: Option<ProviderProtocol>, model: &str| {
        let db = &db;
        let model = model.to_string();
        async move {
            acp_update_agent_env_core(
                AgentType::Antigravity,
                true,
                BTreeMap::from([("AGY_AUTH_METHOD".to_string(), "gemini-api-key".to_string())]),
                Some(ProviderBindingRequest {
                    provider_id: gw.id,
                    protocol,
                    model: Some(model),
                }),
                db,
                &EventEmitter::Noop,
            )
            .await
        }
    };
    let launch_of = |setting: crate::db::entities::agent_setting::Model| {
        let db = &db;
        async move {
            let mut launch: BTreeMap<String, String> =
                serde_json::from_str(setting.env_json.as_deref().unwrap()).unwrap();
            apply_model_provider_env(
                AgentType::Antigravity,
                Some(&setting),
                &mut launch,
                &db.conn,
            )
            .await;
            launch
        }
    };
    let stored = || async {
        agent_setting_service::get_by_agent_type(&db.conn, AgentType::Antigravity)
            .await
            .unwrap()
            .unwrap()
    };

    let err = bind(Some(ProviderProtocol::OpenaiResponses), "")
        .await
        .expect_err("antigravity does not talk Responses");
    assert!(err.to_string().contains("cannot talk"), "{err}");
    let err = bind(None, r#"{"models":[{"id":"a","levels":["minimal"]}]}"#)
        .await
        .expect_err("agy groups no such level");
    assert!(err.to_string().contains("reasoning level"), "{err}");

    // OpenAI Chat when none is named, with the declared levels.
    bind(
        None,
        r#"{"default":"gemini-3.8-flash","models":[
                {"id":"gemini-4-hydrogen","levels":["low","high"],"defaultLevel":"high"},
                {"id":"gemini-3.8-flash"}
            ]}"#,
    )
    .await
    .unwrap();
    let setting = stored().await;
    assert_eq!(
        setting.model_provider_protocol.as_deref(),
        Some("openai_chat")
    );
    let env: BTreeMap<String, String> =
        serde_json::from_str(setting.env_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        env.get("AGY_ACP_DEFAULT_MODEL").map(String::as_str),
        Some("gemini-3.8-flash")
    );
    assert!(!env.contains_key("OPENAI_MODEL"), "{env:?}");
    let launch = launch_of(setting).await;
    for (key, value) in [
        ("AGY_LLM_GATEWAY_URL", "https://gw/v1"),
        ("AGY_LLM_GATEWAY_API_KEY", "sk-gw"),
        ("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "openai"),
        (
            "AGY_LLM_GATEWAY_MODELS",
            "gemini-3.8-flash,gemini-4-hydrogen-high,gemini-4-hydrogen-low",
        ),
    ] {
        assert_eq!(launch.get(key).map(String::as_str), Some(value), "{key}");
    }
    // The Google key slot is the panel's, never the provider's.
    assert!(!launch.contains_key("GEMINI_API_KEY"), "{launch:?}");

    // The Gemini endpoint when asked; no level declared leaves the
    // gateway's list alone, and the binding's format beats the raw env's.
    bind(Some(ProviderProtocol::Gemini), "gemini-4-hydrogen")
        .await
        .unwrap();
    let mut setting = stored().await;
    let mut env: BTreeMap<String, String> =
        serde_json::from_str(setting.env_json.as_deref().unwrap()).unwrap();
    env.insert("AGY_LLM_GATEWAY_WIRE_PROTOCOL".into(), "openai".into());
    setting.env_json = Some(serde_json::to_string(&env).unwrap());
    let launch = launch_of(setting).await;
    assert_eq!(
        launch.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://gw/gemini")
    );
    assert_eq!(
        launch
            .get("AGY_LLM_GATEWAY_WIRE_PROTOCOL")
            .map(String::as_str),
        Some("genai")
    );
    assert!(!launch.contains_key("AGY_LLM_GATEWAY_MODELS"), "{launch:?}");
    assert_eq!(
        launch.get("AGY_ACP_DEFAULT_MODEL").map(String::as_str),
        Some("gemini-4-hydrogen")
    );

    // A moved endpoint reaches the saved env the same way.
    crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(vec![ProviderEndpoint {
                protocol: ProviderProtocol::Gemini,
                base_url: "https://gw2/gemini".into(),
            }]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .unwrap();
    let env: BTreeMap<String, String> =
        serde_json::from_str(stored().await.env_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://gw2/gemini")
    );
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_API_KEY").map(String::as_str),
        Some("sk-gw")
    );
    assert_eq!(
        env.get("AGY_AUTH_METHOD").map(String::as_str),
        Some("gemini-api-key")
    );

    // Moving the endpoint and clearing the key in one edit: the old key
    // must not follow the binding to the new endpoint.
    crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            api_key: Some(String::new()),
            endpoints: Some(vec![ProviderEndpoint {
                protocol: ProviderProtocol::Gemini,
                base_url: "https://gw3/gemini".into(),
            }]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .unwrap();
    let setting = stored().await;
    let env: BTreeMap<String, String> =
        serde_json::from_str(setting.env_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        env.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("https://gw3/gemini")
    );
    assert!(!env.contains_key("AGY_LLM_GATEWAY_API_KEY"), "{env:?}");
    // The launch strips an inherited key rather than letting it through.
    let launch = launch_of(setting).await;
    assert_eq!(
        launch.get("AGY_LLM_GATEWAY_API_KEY").map(String::as_str),
        Some("")
    );

    // Turning the Gemini endpoint into an OpenAI Chat one at the same URL
    // leaves Antigravity a format it talks: the edit goes through, and
    // the binding moves to that format (and its declared levels stay).
    bind(
        Some(ProviderProtocol::Gemini),
        r#"{"models":[{"id":"gemini-4-hydrogen","levels":["high"]}]}"#,
    )
    .await
    .unwrap();
    crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(vec![ProviderEndpoint {
                protocol: ProviderProtocol::OpenaiChat,
                base_url: "https://gw3/gemini".into(),
            }]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .expect("antigravity still talks the provider");
    let setting = stored().await;
    assert_eq!(
        setting.model_provider_protocol.as_deref(),
        Some("openai_chat")
    );
    assert_eq!(
        setting.model_provider_model.as_deref(),
        Some(r#"{"models":[{"id":"gemini-4-hydrogen","levels":["high"]}]}"#)
    );
    let launch = launch_of(setting).await;
    assert_eq!(
        launch
            .get("AGY_LLM_GATEWAY_WIRE_PROTOCOL")
            .map(String::as_str),
        Some("openai")
    );
    assert_eq!(
        launch.get("AGY_LLM_GATEWAY_MODELS").map(String::as_str),
        Some("gemini-4-hydrogen-high")
    );

    // Leaving it no format it talks is still refused.
    let err = crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(vec![ProviderEndpoint {
                protocol: ProviderProtocol::OpenaiResponses,
                base_url: "https://gw3/responses".into(),
            }]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .expect_err("no format antigravity talks is left");
    assert_eq!(err.message, "PROVIDER_ENDPOINT_IN_USE:Google Antigravity");
}

/// A binding talks a format both sides have: the agent talks it and the
/// provider serves it. The agent's own model value is stored on the
/// binding and reaches its env; the provider's URL and key reach the
/// launch env for that format.
#[tokio::test]
async fn a_binding_talks_a_format_the_agent_and_the_provider_share() {
    use crate::models::model_provider::{ProviderEndpoint, ProviderProtocol};
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let gw = crate::db::service::model_provider_service::create(
        &db.conn,
        crate::db::service::model_provider_service::ProviderFields {
            name: "GW".into(),
            api_key: "sk-gw".into(),
            endpoints: vec![
                ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiChat,
                    base_url: "https://gw/v1".into(),
                },
                ProviderEndpoint {
                    protocol: ProviderProtocol::AnthropicMessages,
                    base_url: "https://gw/anthropic".into(),
                },
            ],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let bind = |agent: AgentType, protocol: Option<ProviderProtocol>| {
        let db = &db;
        async move {
            acp_update_agent_env_core(
                agent,
                true,
                BTreeMap::new(),
                Some(ProviderBindingRequest {
                    provider_id: gw.id,
                    protocol,
                    model: Some(" deepseek-v4 ".to_string()),
                }),
                db,
                &EventEmitter::Noop,
            )
            .await
        }
    };

    // Gemini talks only Gemini, which this provider does not serve.
    let err = bind(AgentType::Gemini, None).await.expect_err("no shared format");
    assert!(err.to_string().contains("serves no API format"), "{err}");
    let err = bind(AgentType::DeepSeek, Some(ProviderProtocol::OpenaiChat))
        .await
        .expect_err("deepseek does not talk chat");
    assert!(err.to_string().contains("cannot talk"), "{err}");

    // DeepSeek talks Anthropic Messages, picked when none is named.
    bind(AgentType::DeepSeek, None).await.unwrap();
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::DeepSeek)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(setting.model_provider_id, Some(gw.id));
    assert_eq!(
        setting.model_provider_protocol.as_deref(),
        Some("anthropic_messages")
    );
    assert_eq!(setting.model_provider_model.as_deref(), Some("deepseek-v4"));
    let env: BTreeMap<String, String> =
        serde_json::from_str(setting.env_json.as_deref().unwrap()).unwrap();
    assert_eq!(env.get("DEEPSEEK_ACP_MODEL").map(String::as_str), Some("deepseek-v4"));

    let mut launch = BTreeMap::new();
    apply_model_provider_env(AgentType::DeepSeek, Some(&setting), &mut launch, &db.conn).await;
    assert_eq!(
        launch.get("DEEPSEEK_BASE_URL").map(String::as_str),
        Some("https://gw/anthropic")
    );
    assert_eq!(launch.get("DEEPSEEK_API_KEY").map(String::as_str), Some("sk-gw"));

    // The endpoint a binding talks cannot be removed from the provider.
    let err = crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(vec![ProviderEndpoint {
                protocol: ProviderProtocol::OpenaiChat,
                base_url: "https://gw/v1".into(),
            }]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .expect_err("the bound endpoint stays");
    assert!(
        err.message.starts_with("PROVIDER_ENDPOINT_IN_USE:"),
        "{}",
        err.message
    );

    // Moving the endpoint reaches the binding's saved env too.
    crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(vec![ProviderEndpoint {
                protocol: ProviderProtocol::AnthropicMessages,
                base_url: "https://gw2/anthropic".into(),
            }]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .unwrap();
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::DeepSeek)
        .await
        .unwrap()
        .unwrap();
    let env: BTreeMap<String, String> =
        serde_json::from_str(setting.env_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        env.get("DEEPSEEK_BASE_URL").map(String::as_str),
        Some("https://gw2/anthropic")
    );
    assert_eq!(env.get("DEEPSEEK_ACP_MODEL").map(String::as_str), Some("deepseek-v4"));

    // An edit to another format leaves an agent bound through this one
    // alone: its saved env is not rewritten.
    agent_setting_service::update(
        &db.conn,
        AgentType::DeepSeek,
        agent_setting_service::AgentSettingsUpdate {
            enabled: true,
            env_json: Some(r#"{"DEEPSEEK_BASE_URL":"untouched"}"#.to_string()),
            binding: agent_setting_service::ProviderBindingColumns::of(&setting),
        },
    )
    .await
    .unwrap();
    crate::commands::model_provider::update_model_provider_core(
        &db,
        crate::commands::model_provider::ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(vec![
                ProviderEndpoint {
                    protocol: ProviderProtocol::AnthropicMessages,
                    base_url: "https://gw2/anthropic".into(),
                },
                ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiChat,
                    base_url: "https://gw2/v1".into(),
                },
            ]),
            ..Default::default()
        },
        &EventEmitter::Noop,
    )
    .await
    .unwrap();
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::DeepSeek)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        setting.env_json.as_deref(),
        Some(r#"{"DEEPSEEK_BASE_URL":"untouched"}"#)
    );
}
