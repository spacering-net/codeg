//! Tests of the `config_paths_kimi` area.

use super::*;
use crate::sources::mask::mask;

#[test]
fn kimi_managed_block_writes_provider_model_and_default() {
    let spec = KimiManagedSpec {
        interface_type: "anthropic".to_string(),
        base_url: Some("https://api.anthropic.com".to_string()),
        api_key: Some("sk-ant".to_string()),
        env: BTreeMap::new(),
        model: "claude-opus-4-7".to_string(),
        max_context_size: Some(200_000),
        capabilities: Vec::new(),
        support_efforts: Vec::new(),
        default_effort: None,
    };
    let mut doc = toml::Value::Table(toml::map::Map::new());
    // Pre-existing user content that must survive a managed-block write.
    doc.as_table_mut()
        .unwrap()
        .insert("telemetry".to_string(), toml::Value::Boolean(true));
    apply_kimi_managed_block(&mut doc, Some(&spec)).expect("write managed block");
    // Round-trip through the serializer the real writer uses.
    let serialized = toml::to_string_pretty(&doc).expect("serialize");
    let reparsed: toml::Value = serialized.parse().expect("valid toml");
    let t = reparsed.as_table().unwrap();
    assert_eq!(t.get("telemetry").and_then(toml::Value::as_bool), Some(true));
    assert_eq!(
        t.get("default_model").and_then(toml::Value::as_str),
        Some(KIMI_MANAGED_MODEL_ALIAS)
    );
    let provider = t
        .get("providers")
        .and_then(|p| p.get(KIMI_MANAGED_PROVIDER))
        .and_then(toml::Value::as_table)
        .expect("managed provider present");
    assert_eq!(
        provider.get("type").and_then(toml::Value::as_str),
        Some("anthropic")
    );
    assert_eq!(
        provider.get("api_key").and_then(toml::Value::as_str),
        Some("sk-ant")
    );
    let model = t
        .get("models")
        .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
        .and_then(toml::Value::as_table)
        .expect("managed model present");
    assert_eq!(
        model.get("provider").and_then(toml::Value::as_str),
        Some(KIMI_MANAGED_PROVIDER)
    );
    assert_eq!(
        model.get("model").and_then(toml::Value::as_str),
        Some("claude-opus-4-7")
    );
    assert_eq!(
        model.get("max_context_size").and_then(toml::Value::as_integer),
        Some(200_000)
    );
}

#[test]
fn kimi_managed_block_always_writes_positive_max_context_size() {
    // Regression: kimi's schema requires `max_context_size` to be a positive
    // integer and silently discards the whole `[models.*]` block when it is
    // missing — leaving `default_model` dangling so every prompt ends with no
    // reply. A blank field MUST therefore still serialize a positive default.
    for ctx in [None, Some(0), Some(-5)] {
        let spec = KimiManagedSpec {
            interface_type: "kimi".to_string(),
            base_url: Some("https://api.moonshot.cn/v1".to_string()),
            api_key: Some("sk-test".to_string()),
            env: BTreeMap::new(),
            model: "kimi-k2.7-code".to_string(),
            max_context_size: ctx,
            capabilities: Vec::new(),
            support_efforts: Vec::new(),
            default_effort: None,
        };
        let mut doc = toml::Value::Table(toml::map::Map::new());
        apply_kimi_managed_block(&mut doc, Some(&spec)).expect("write managed block");
        let serialized = toml::to_string_pretty(&doc).expect("serialize");
        let reparsed: toml::Value = serialized.parse().expect("valid toml");
        let written = reparsed
            .get("models")
            .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
            .and_then(|m| m.get("max_context_size"))
            .and_then(toml::Value::as_integer)
            .expect("max_context_size present for ctx input");
        assert!(
            written > 0,
            "expected a positive max_context_size for input {ctx:?}, got {written}"
        );
        assert_eq!(written, KIMI_DEFAULT_MAX_CONTEXT_SIZE);
    }
}

#[test]
fn kimi_managed_block_clear_preserves_user_sections() {
    let mut doc: toml::Value = r#"
default_model = "mine"
[providers.codeg]
type = "openai"
api_key = "sk"
[providers.mine]
type = "openai"
api_key = "sk-user"
[models.codeg-managed]
provider = "codeg"
model = "x"
[models.mine]
provider = "mine"
model = "gpt"
"#
    .parse()
    .expect("valid toml");
    apply_kimi_managed_block(&mut doc, None).expect("clear managed block");
    let t = doc.as_table().unwrap();
    // A user-owned default_model (not our alias) survives untouched.
    assert_eq!(
        t.get("default_model").and_then(toml::Value::as_str),
        Some("mine")
    );
    let providers = t.get("providers").and_then(toml::Value::as_table).unwrap();
    assert!(!providers.contains_key(KIMI_MANAGED_PROVIDER));
    assert!(providers.contains_key("mine"));
    let models = t.get("models").and_then(toml::Value::as_table).unwrap();
    assert!(!models.contains_key(KIMI_MANAGED_MODEL_ALIAS));
    assert!(models.contains_key("mine"));
}

#[test]
fn kimi_managed_block_clear_resets_our_default_and_empties() {
    let mut doc: toml::Value = r#"
default_model = "codeg-managed"
[providers.codeg]
type = "kimi"
[models.codeg-managed]
provider = "codeg"
model = "kimi-for-coding"
"#
    .parse()
    .expect("valid toml");
    apply_kimi_managed_block(&mut doc, None).expect("clear");
    let t = doc.as_table().unwrap();
    assert!(t.get("default_model").is_none());
    // Emptied tables are dropped entirely.
    assert!(t.get("providers").is_none());
    assert!(t.get("models").is_none());
}

#[test]
fn kimi_build_spec_env_auth_writes_provider_key_var() {
    let update = KimiCodeConfigUpdate {
        mode: "apikey".to_string(),
        interface_type: Some("openai".to_string()),
        auth_type: Some("env".to_string()),
        base_url: Some("https://api.deepseek.com/v1".to_string()),
        api_key: Some("sk-deep".to_string()),
        model: Some("deepseek-chat".to_string()),
        max_context_size: None,
        vertex_project: None,
        vertex_location: None,
        raw_config_toml: None,
        reasoning_enabled: None,
        always_thinking: None,
        support_efforts: None,
        default_effort: None,
    };
    let spec = build_kimi_managed_spec(&update).expect("valid spec");
    // env auth → key lands in the provider env sub-table, NOT the inline field.
    assert!(spec.api_key.is_none());
    assert_eq!(spec.env.get("OPENAI_API_KEY"), Some(&"sk-deep".to_string()));
}

#[test]
fn kimi_build_spec_vertex_uses_adc_not_api_key() {
    let update = KimiCodeConfigUpdate {
        mode: "apikey".to_string(),
        interface_type: Some("vertexai".to_string()),
        auth_type: None,
        base_url: None,
        api_key: Some("ignored".to_string()),
        model: Some("gemini-2.5-pro".to_string()),
        max_context_size: None,
        vertex_project: Some("my-proj".to_string()),
        vertex_location: Some("us-central1".to_string()),
        raw_config_toml: None,
        reasoning_enabled: None,
        always_thinking: None,
        support_efforts: None,
        default_effort: None,
    };
    let spec = build_kimi_managed_spec(&update).expect("valid vertex spec");
    assert!(spec.api_key.is_none());
    assert_eq!(
        spec.env.get("GOOGLE_CLOUD_PROJECT"),
        Some(&"my-proj".to_string())
    );
    assert_eq!(
        spec.env.get("GOOGLE_CLOUD_LOCATION"),
        Some(&"us-central1".to_string())
    );
}

#[test]
fn kimi_build_spec_rejects_unknown_type_and_missing_model() {
    let base = KimiCodeConfigUpdate {
        mode: "apikey".to_string(),
        interface_type: Some("nope".to_string()),
        auth_type: None,
        base_url: None,
        api_key: None,
        model: Some("m".to_string()),
        max_context_size: None,
        vertex_project: None,
        vertex_location: None,
        raw_config_toml: None,
        reasoning_enabled: None,
        always_thinking: None,
        support_efforts: None,
        default_effort: None,
    };
    assert!(build_kimi_managed_spec(&base).is_err());
    let no_model = KimiCodeConfigUpdate {
        interface_type: Some("kimi".to_string()),
        model: None,
        ..base.clone()
    };
    assert!(build_kimi_managed_spec(&no_model).is_err());
}

/// A minimal valid api-key update; reasoning fields are filled per test.
fn kimi_reasoning_update(
    reasoning_enabled: Option<bool>,
    always_thinking: Option<bool>,
    support_efforts: Option<Vec<String>>,
    default_effort: Option<&str>,
) -> KimiCodeConfigUpdate {
    KimiCodeConfigUpdate {
        mode: "apikey".to_string(),
        interface_type: Some("kimi".to_string()),
        auth_type: None,
        base_url: None,
        api_key: Some("sk-x".to_string()),
        model: Some("kimi-k2".to_string()),
        max_context_size: None,
        vertex_project: None,
        vertex_location: None,
        raw_config_toml: None,
        reasoning_enabled,
        always_thinking,
        support_efforts,
        default_effort: default_effort.map(str::to_string),
    }
}

/// The `capabilities` array of a managed model block, as strings.
fn kimi_model_capabilities(model: &toml::map::Map<String, toml::Value>) -> Vec<&str> {
    model["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect()
}

#[test]
fn kimi_reasoning_off_declares_only_the_input_modalities() {
    // From 2.10.1 an image reaches only a model that declares `image_in`;
    // without `thinking` no Thinking picker appears.
    let spec = build_kimi_managed_spec(&kimi_reasoning_update(None, None, None, None))
        .expect("valid spec");
    assert_eq!(spec.capabilities, vec!["image_in", "video_in", "tool_use"]);
    assert!(spec.support_efforts.is_empty());
    assert!(spec.default_effort.is_none());

    let mut doc = toml::Value::Table(toml::map::Map::new());
    apply_kimi_managed_block(&mut doc, Some(&spec)).expect("applied");
    let model = doc
        .get("models")
        .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
        .and_then(toml::Value::as_table)
        .expect("model block");
    assert_eq!(
        kimi_model_capabilities(model),
        vec!["image_in", "video_in", "tool_use"]
    );
    assert!(model.get("support_efforts").is_none());
    assert!(model.get("default_effort").is_none());
}

#[test]
fn kimi_reasoning_on_declares_thinking_plus_the_permissive_modalities() {
    // The input modalities are declared after `thinking`, as with
    // reasoning off.
    let spec = build_kimi_managed_spec(&kimi_reasoning_update(
        Some(true),
        None,
        Some(vec!["low".into(), "high".into()]),
        Some("high"),
    ))
    .expect("valid spec");
    assert_eq!(
        spec.capabilities,
        vec!["thinking", "image_in", "video_in", "tool_use"]
    );
    assert_eq!(spec.support_efforts, vec!["low", "high"]);
    assert_eq!(spec.default_effort.as_deref(), Some("high"));

    let mut doc = toml::Value::Table(toml::map::Map::new());
    apply_kimi_managed_block(&mut doc, Some(&spec)).expect("applied");
    let model = doc
        .get("models")
        .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
        .and_then(toml::Value::as_table)
        .expect("model block");
    let caps: Vec<&str> = model["capabilities"]
        .as_array()
        .expect("array")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert!(caps.contains(&"thinking") && caps.contains(&"image_in"));
    assert_eq!(
        model["default_effort"].as_str(),
        Some("high"),
        "default_effort must reach config.toml"
    );
}

#[test]
fn kimi_reasoning_off_clears_keys_a_previous_save_wrote() {
    // Turning reasoning back off must remove the thinking capability and
    // the effort keys, not just stop refreshing them: a lingering
    // `thinking` would keep kimi advertising a Thinking picker forever.
    let mut doc = toml::Value::Table(toml::map::Map::new());
    let on = build_kimi_managed_spec(&kimi_reasoning_update(
        Some(true),
        Some(true),
        Some(vec!["low".into(), "high".into()]),
        Some("high"),
    ))
    .expect("valid spec");
    apply_kimi_managed_block(&mut doc, Some(&on)).expect("write reasoning on");
    assert!(doc["models"][KIMI_MANAGED_MODEL_ALIAS]
        .get("capabilities")
        .is_some());

    let off = build_kimi_managed_spec(&kimi_reasoning_update(Some(false), None, None, None))
        .expect("valid spec");
    apply_kimi_managed_block(&mut doc, Some(&off)).expect("write reasoning off");
    let model = doc["models"][KIMI_MANAGED_MODEL_ALIAS]
        .as_table()
        .expect("model block");
    assert_eq!(
        kimi_model_capabilities(model),
        vec!["image_in", "video_in", "tool_use"],
        "thinking must go"
    );
    assert!(model.get("support_efforts").is_none());
    assert!(model.get("default_effort").is_none());
    // The keys that are NOT part of reasoning must survive the rewrite.
    assert_eq!(model["model"].as_str(), Some("kimi-k2"));
    assert!(model.get("max_context_size").is_some());
}

#[test]
fn kimi_reasoning_always_thinking_swaps_the_capability() {
    let spec = build_kimi_managed_spec(&kimi_reasoning_update(
        Some(true),
        Some(true),
        Some(vec!["high".into()]),
        None,
    ))
    .expect("valid spec");
    assert!(spec.capabilities.contains(&"always_thinking".to_string()));
    assert!(!spec.capabilities.contains(&"thinking".to_string()));
}

#[test]
fn kimi_reasoning_normalizes_efforts_and_drops_an_unlisted_default() {
    let spec = build_kimi_managed_spec(&kimi_reasoning_update(
        Some(true),
        None,
        Some(vec![
            "  low  ".into(),
            "".into(),
            "low".into(),
            "high".into(),
        ]),
        // kimi clamps an unlisted default to the middle entry anyway, so
        // writing it would only misreport what the composer will show.
        Some("max"),
    ))
    .expect("valid spec");
    assert_eq!(spec.support_efforts, vec!["low", "high"]);
    assert!(spec.default_effort.is_none());
}

#[test]
fn kimi_reasoning_rejects_a_newline_in_an_effort() {
    let err = build_kimi_managed_spec(&kimi_reasoning_update(
        Some(true),
        None,
        Some(vec!["hi\ngh".into()]),
        None,
    ));
    assert!(err.is_err());
}

#[test]
fn kimi_project_managed_config_round_trips_reasoning_metadata() {
    let value: toml::Value = r#"
default_model = "codeg-managed"
[providers.codeg]
type = "openai_responses"
[models.codeg-managed]
provider = "codeg"
model = "gpt-5.6-sol"
max_context_size = 1000000
capabilities = ["thinking", "image_in", "video_in", "tool_use"]
support_efforts = ["low", "medium", "high"]
default_effort = "high"
"#
    .parse()
    .expect("valid toml");
    let proj = project_kimi_managed_config(&value);
    let caps: Vec<&str> = proj["capabilities"]
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(caps.contains(&"thinking"));
    let efforts: Vec<&str> = proj["supportEfforts"]
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(efforts, vec!["low", "medium", "high"]);
    assert_eq!(proj.get("defaultEffort").and_then(|v| v.as_str()), Some("high"));
}

#[test]
fn kimi_project_managed_config_omits_reasoning_keys_when_absent() {
    // The shape the panel wrote before this feature — the projection must
    // not invent empty arrays, or the panel would read reasoning as "on".
    let value: toml::Value = r#"
[providers.codeg]
type = "kimi"
[models.codeg-managed]
provider = "codeg"
model = "kimi-k2"
max_context_size = 262144
"#
    .parse()
    .expect("valid toml");
    let proj = project_kimi_managed_config(&value);
    assert!(proj.get("capabilities").is_none());
    assert!(proj.get("supportEfforts").is_none());
    assert!(proj.get("defaultEffort").is_none());
}

#[test]
fn kimi_project_managed_config_uses_non_colliding_keys() {
    // The projection MUST avoid AgentRuntimeConfig keys (apiKey / apiBaseUrl /
    // model / env); otherwise `build_runtime_env_from_setting` would mirror the
    // config.toml values back into the KIMI_MODEL_* runtime env, defeating the
    // single-source-of-truth between env override and config.toml.
    let value: toml::Value = r#"
default_model = "codeg-managed"
[providers.codeg]
type = "anthropic"
base_url = "https://api.anthropic.com"
api_key = "sk-ant"
[models.codeg-managed]
provider = "codeg"
model = "claude-opus-4-7"
max_context_size = 200000
"#
    .parse()
    .expect("valid toml");
    let proj = project_kimi_managed_config(&value);
    assert_eq!(
        proj.get("interfaceType").and_then(|v| v.as_str()),
        Some("anthropic")
    );
    assert_eq!(
        proj.get("baseUrl").and_then(|v| v.as_str()),
        Some("https://api.anthropic.com")
    );
    assert_eq!(proj.get("key").and_then(|v| v.as_str()), Some("sk-ant"));
    assert_eq!(proj.get("authType").and_then(|v| v.as_str()), Some("api_key"));
    assert_eq!(
        proj.get("modelId").and_then(|v| v.as_str()),
        Some("claude-opus-4-7")
    );
    assert_eq!(
        proj.get("maxContextSize").and_then(|v| v.as_i64()),
        Some(200000)
    );
    assert_eq!(proj.get("hasManagedBlock"), Some(&serde_json::Value::Bool(true)));
    for forbidden in [
        "apiKey",
        "apiBaseUrl",
        "api_key",
        "api_base_url",
        "model",
        "env",
    ] {
        assert!(
            !proj.contains_key(forbidden),
            "projection must not contain colliding key {forbidden}"
        );
    }
}

#[test]
fn kimi_project_managed_config_env_subtable_surfaces_as_env_auth() {
    let value: toml::Value = r#"
[providers.codeg]
type = "openai"
[providers.codeg.env]
OPENAI_API_KEY = "sk-x"
[models.codeg-managed]
provider = "codeg"
model = "gpt"
"#
    .parse()
    .expect("valid toml");
    let proj = project_kimi_managed_config(&value);
    assert_eq!(proj.get("key").and_then(|v| v.as_str()), Some("sk-x"));
    assert_eq!(proj.get("authType").and_then(|v| v.as_str()), Some("env"));
}

#[test]
fn kimi_seed_synthetic_credential_opens_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("credentials").join("kimi-code.json");
    seed_kimi_synthetic_credential_at(&path).expect("seed");
    let token = read_kimi_token_at(&path).expect("token written");
    // A non-empty access_token is exactly what `kimi acp`'s session gate
    // (`harnessIsAuthed`) checks — and it must be flagged as ours.
    assert!(kimi_token_has_access(&token));
    assert!(kimi_token_is_synthetic(&token));
    assert_eq!(
        token.get("access_token").and_then(|v| v.as_str()),
        Some(KIMI_SYNTHETIC_TOKEN_ACCESS)
    );
}

#[test]
fn kimi_seed_preserves_a_real_login_token() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("credentials").join("kimi-code.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A real OAuth login: non-empty access_token, no synthetic marker.
    std::fs::write(
        &path,
        r#"{"access_token":"real-oauth-abc","token_type":"Bearer"}"#,
    )
    .unwrap();
    seed_kimi_synthetic_credential_at(&path).expect("seed");
    let token = read_kimi_token_at(&path).expect("token");
    assert_eq!(
        token.get("access_token").and_then(|v| v.as_str()),
        Some("real-oauth-abc"),
        "a real login must never be clobbered by the synthetic seed"
    );
    assert!(!kimi_token_is_synthetic(&token));
}

#[test]
fn kimi_remove_if_ours_deletes_synthetic_but_keeps_real() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("credentials").join("kimi-code.json");
    // Synthetic → removed.
    seed_kimi_synthetic_credential_at(&path).expect("seed");
    assert!(path.exists());
    remove_kimi_synthetic_credential_if_ours_at(&path).expect("remove");
    assert!(!path.exists());
    // Real login → preserved.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, r#"{"access_token":"real-oauth-abc"}"#).unwrap();
    remove_kimi_synthetic_credential_if_ours_at(&path).expect("remove");
    assert!(path.exists(), "a real login token must not be removed");
}

#[test]
fn kimi_keys_are_shown_masked_and_come_back_whole() {
    let home = tempfile::tempdir().expect("tempdir");
    let env = BTreeMap::from([(
        "KIMI_CODE_HOME".to_string(),
        home.path().to_string_lossy().into_owned(),
    )]);
    let file = r#"
default_model = "codeg-managed"
[providers.codeg]
type = "openai"
base_url = "https://gw.example/v1"
api_key = "sk-test-0000a1b2"
[providers.mine]
type = "openai"
api_key = "sk-test-0000c3d4"
[models.codeg-managed]
provider = "codeg"
model = "deepseek-chat"
"#;
    fs::write(home.path().join("config.toml"), file).expect("write config.toml");

    let shown = mask_kimi_projection(&load_kimi_code_config_json(&env).expect("projected"));
    assert!(!shown.contains("sk-test"), "{shown}");
    let shown: serde_json::Value = serde_json::from_str(&shown).expect("json");
    assert_eq!(shown["baseUrl"], "https://gw.example/v1");
    assert_eq!(shown["key"], mask("sk-test-0000a1b2"));

    let field = |name: &str| shown[name].as_str().map(str::to_string);
    let mut update = KimiCodeConfigUpdate {
        mode: "apikey".to_string(),
        interface_type: field("interfaceType"),
        auth_type: field("authType"),
        base_url: field("baseUrl"),
        api_key: field("key"),
        model: field("model"),
        max_context_size: None,
        vertex_project: None,
        vertex_location: None,
        raw_config_toml: field("rawConfigToml"),
        reasoning_enabled: None,
        always_thinking: None,
        support_efforts: None,
        default_effort: None,
    };
    unmask_kimi_update(&mut update, &env).expect("the file is as it was shown");
    assert_eq!(update.api_key.as_deref(), Some("sk-test-0000a1b2"));
    assert_eq!(update.raw_config_toml.as_deref(), Some(file));

    // The mask of a key that is there no longer.
    update.api_key = Some(mask("sk-test-0000ffff"));
    assert!(unmask_kimi_update(&mut update, &env).is_err());

    // A key typed anew is the one that is written.
    update.api_key = Some("sk-new".to_string());
    unmask_kimi_update(&mut update, &env).expect("nothing is masked");
    assert_eq!(update.api_key.as_deref(), Some("sk-new"));
}
