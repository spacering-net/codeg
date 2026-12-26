//! Tests of the `config_paths_cline` area.

use super::*;

// -----------------------------------------------------------------------
// Cline provider store + auth-gate launch env
// -----------------------------------------------------------------------

/// Everything cline's zod schema rejects, in one place: a rejected
/// `providers.json` does not degrade gracefully, it reads back EMPTY, so
/// each of these assertions is the difference between a working agent and a
/// user whose every provider silently vanished.
fn assert_valid_cline_provider_store(root: &serde_json::Value) {
    assert_eq!(root["version"], serde_json::json!(1), "version is a zod literal");
    assert!(root["modes"].is_object(), "`modes` must be an object");
    for (id, entry) in root["providers"].as_object().expect("providers object") {
        let token_source = entry["tokenSource"].as_str().unwrap_or_default();
        assert!(
            matches!(token_source, "manual" | "oauth" | "migration"),
            "{id}: tokenSource {token_source:?} is outside the schema enum"
        );
        let updated_at = entry["updatedAt"].as_str().expect("updatedAt string");
        assert!(
            updated_at.ends_with('Z'),
            "{id}: updatedAt {updated_at:?} must be a UTC instant for z.string().datetime()"
        );
        chrono::DateTime::parse_from_rfc3339(updated_at)
            .unwrap_or_else(|e| panic!("{id}: updatedAt {updated_at:?} is not RFC3339: {e}"));
        assert_eq!(
            entry["settings"]["provider"].as_str(),
            Some(id.as_str()),
            "{id}: settings.provider must match its key"
        );
    }
}

fn read_cline_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("parse")
}

struct ClineStore {
    _dir: tempfile::TempDir,
    providers: PathBuf,
    models: PathBuf,
}

impl ClineStore {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let settings = dir.path().join("settings");
        Self {
            providers: settings.join("providers.json"),
            models: settings.join("models.json"),
            _dir: dir,
        }
    }

    fn save(
        &self,
        provider: &str,
        api_key: Option<&str>,
        model: Option<&str>,
        base_url: Option<&str>,
    ) -> Result<(), AcpError> {
        persist_cline_provider_settings_at(
            &self.providers,
            &self.models,
            provider,
            api_key,
            model,
            base_url,
            None,
        )
    }

    /// A save from the panel, which sends its whole `models.json` table.
    fn save_table(&self, model: &str, table: &[&str]) -> Result<(), AcpError> {
        let table: Vec<String> = table.iter().map(|id| id.to_string()).collect();
        persist_cline_provider_settings_at(
            &self.providers,
            &self.models,
            "openai-compatible",
            Some("sk"),
            Some(model),
            Some("https://relay.example/v1"),
            Some(&table),
        )
    }
}

#[test]
fn cline_save_writes_a_store_cline_will_actually_parse() {
    let store = ClineStore::new();
    store
        .save(
            "openai-compatible",
            Some("sk-test"),
            Some("my-model"),
            Some("https://proxy.example/v1"),
        )
        .expect("save");

    let root = read_cline_json(&store.providers);
    assert_valid_cline_provider_store(&root);
    assert_eq!(root["lastUsedProvider"], "openai-compatible");
    let settings = &root["providers"]["openai-compatible"]["settings"];
    assert_eq!(settings["apiKey"], "sk-test");
    assert_eq!(settings["model"], "my-model");
    assert_eq!(settings["baseUrl"], "https://proxy.example/v1");

    // …and the panel reads its own write back verbatim.
    let loaded = load_cline_provider_settings_at(&store.providers).expect("reload");
    assert_eq!(loaded["apiProvider"], "openai-compatible");
    assert_eq!(loaded["apiKey"], "sk-test");
    assert_eq!(loaded["model"], "my-model");
    assert_eq!(loaded["apiBaseUrl"], "https://proxy.example/v1");
}

#[test]
fn cline_save_keeps_other_providers_and_their_oauth_credentials() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "lastUsedProvider": "cline",
            "modes": {},
            "providers": {
                "cline": {
                    "settings": {
                        "provider": "cline",
                        "auth": { "accessToken": "oauth-token", "accountId": "acct" },
                    },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "oauth",
                },
                "deepseek": {
                    "settings": { "provider": "deepseek", "apiKey": "sk-deep", "reasoning": { "effort": "high" } },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "manual",
                },
            },
        })
        .to_string(),
    )
    .expect("seed");

    store
        .save("deepseek", Some("sk-rotated"), Some("deepseek-chat"), None)
        .expect("save");

    let root = read_cline_json(&store.providers);
    assert_valid_cline_provider_store(&root);
    // A `cline auth` login on ANOTHER provider survives a panel save…
    assert_eq!(
        root["providers"]["cline"]["settings"]["auth"]["accessToken"],
        "oauth-token"
    );
    assert_eq!(root["providers"]["cline"]["tokenSource"], "oauth");
    // …as do fields on the edited provider that codeg does not own.
    assert_eq!(
        root["providers"]["deepseek"]["settings"]["reasoning"]["effort"],
        "high"
    );
    assert_eq!(root["providers"]["deepseek"]["settings"]["apiKey"], "sk-rotated");
    assert_eq!(root["lastUsedProvider"], "deepseek");
}

#[test]
fn cline_save_clears_a_field_the_panel_emptied() {
    let store = ClineStore::new();
    store
        .save("openai-native", Some("sk-a"), Some("gpt-5.4"), Some("https://a.example/v1"))
        .expect("save");
    store.save("openai-native", Some("sk-a"), None, None).expect("save 2");

    let settings = read_cline_json(&store.providers)["providers"]["openai-native"]["settings"].clone();
    assert!(settings.get("model").is_none(), "cleared model must be removed");
    assert!(settings.get("baseUrl").is_none(), "cleared base URL must be removed");
}

#[test]
fn cline_save_preserves_an_oauth_token_source_on_the_edited_provider() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "modes": {},
            "providers": {
                "openai-codex": {
                    "settings": { "provider": "openai-codex" },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "oauth",
                },
            },
        })
        .to_string(),
    )
    .expect("seed");

    store.save("openai-codex", Some("sk-x"), None, None).expect("save");
    assert_eq!(
        read_cline_json(&store.providers)["providers"]["openai-codex"]["tokenSource"],
        "oauth",
        "an OAuth entry must not be demoted to `manual`"
    );
}

#[test]
fn cline_save_repairs_a_token_source_cline_would_reject() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "modes": {},
            "providers": {
                "deepseek": {
                    "settings": { "provider": "deepseek" },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "codeg",
                },
            },
        })
        .to_string(),
    )
    .expect("seed");

    store.save("deepseek", Some("sk-x"), None, None).expect("save");
    // Round-tripping the out-of-enum value would hand cline a file it reads
    // as empty — every provider gone, endpoint and key with it.
    assert_valid_cline_provider_store(&read_cline_json(&store.providers));
}

#[test]
fn cline_custom_model_is_registered_in_the_models_catalog() {
    let store = ClineStore::new();
    store
        .save(
            "openai-compatible",
            Some("sk-test"),
            Some("my-model"),
            Some("https://proxy.example/v1"),
        )
        .expect("save");

    // Without this entry `session/new` silently falls back to the
    // provider's built-in default model instead of the configured one.
    let entry = read_cline_json(&store.models)["providers"]["openai-compatible"].clone();
    assert_eq!(entry["provider"]["baseUrl"], "https://proxy.example/v1");
    assert_eq!(entry["provider"]["defaultModelId"], "my-model");
    assert_eq!(entry["models"]["my-model"]["id"], "my-model");
}

#[test]
fn cline_models_catalog_is_left_alone_for_catalogued_providers() {
    let store = ClineStore::new();
    store
        .save("anthropic", Some("sk-test"), Some("claude-opus-5"), None)
        .expect("save");
    assert!(
        !store.models.exists(),
        "providers with a built-in catalogue need no models.json entry"
    );
}

#[test]
fn cline_models_catalog_keeps_models_registered_elsewhere() {
    let store = ClineStore::new();
    store
        .save("openai-compatible", Some("sk"), Some("first"), Some("https://a.example/v1"))
        .expect("save");
    store
        .save("openai-compatible", Some("sk"), Some("second"), Some("https://b.example/v1"))
        .expect("save 2");

    let entry = read_cline_json(&store.models)["providers"]["openai-compatible"].clone();
    assert_eq!(entry["provider"]["defaultModelId"], "second");
    assert_eq!(entry["provider"]["baseUrl"], "https://b.example/v1");
    assert!(entry["models"]["first"].is_object(), "earlier model stays selectable");
    assert!(entry["models"]["second"].is_object());
}

/// The panel's table is the table: picked ids stay with what they had,
/// new ones are registered, unpicked ones go — the chosen model always
/// stays selectable.
#[test]
fn cline_models_catalog_takes_the_panels_whole_table() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.models.parent().unwrap()).expect("settings dir");
    std::fs::write(
        &store.models,
        serde_json::json!({
            "version": 1,
            "providers": {"openai-compatible": {
                "provider": {"name": "My relay", "baseUrl": "https://old/v1",
                             "protocol": "openai-chat", "modelsSourceUrl": "https://old/v1/models"},
                "models": {
                    "glm-5.2": {"id": "glm-5.2", "name": "GLM", "contextWindow": 200000},
                    "stale": {"id": "stale"}
                },
                "discoveredModelIds": ["stale", "glm-5.2"],
                "extra": true
            }}
        })
        .to_string(),
    )
    .expect("seed");

    store
        .save_table("kimi-k3", &["glm-5.2", "qwen-4"])
        .expect("save");
    let entry = read_cline_json(&store.models)["providers"]["openai-compatible"].clone();
    let ids: Vec<&String> = entry["models"].as_object().unwrap().keys().collect();
    assert_eq!(ids, ["glm-5.2", "qwen-4", "kimi-k3"]);
    assert_eq!(entry["models"]["glm-5.2"]["contextWindow"], 200000, "kept as it was");
    assert_eq!(entry["models"]["qwen-4"]["name"], "qwen-4");
    // What cline itself owns stays; discovery keeps only the ids still there.
    assert_eq!(entry["provider"]["name"], "My relay");
    assert_eq!(entry["provider"]["protocol"], "openai-chat");
    assert_eq!(entry["provider"]["modelsSourceUrl"], "https://old/v1/models");
    assert_eq!(entry["provider"]["baseUrl"], "https://relay.example/v1");
    assert_eq!(entry["provider"]["defaultModelId"], "kimi-k3");
    assert_eq!(entry["discoveredModelIds"], serde_json::json!(["glm-5.2"]));
    assert_eq!(entry["extra"], true);

    // The projection hands the table back to the panel.
    let projected = load_cline_provider_settings_at(&store.providers).expect("projection");
    assert_eq!(
        projected["models"],
        serde_json::json!(["glm-5.2", "qwen-4", "kimi-k3"])
    );
}

#[test]
fn cline_rejects_a_base_url_that_would_blank_the_whole_store() {
    let store = ClineStore::new();
    for bad in ["proxy.example/v1", "https://", "   ", "/v1"] {
        let err = store
            .save("openai-compatible", Some("sk"), Some("m"), Some(bad))
            .expect_err(&format!("{bad:?} must be rejected"));
        assert!(
            err.to_string().contains("invalid Cline base URL"),
            "unexpected error for {bad:?}: {err}"
        );
    }
    assert!(
        !store.providers.exists(),
        "a rejected save must not have written a store cline reads as empty"
    );

    store
        .save("openai-compatible", Some("sk"), Some("m"), Some("http://127.0.0.1:11434/v1"))
        .expect("a plain-http loopback endpoint is legitimate");
}

#[test]
fn cline_reader_picks_the_last_used_provider() {
    let store = ClineStore::new();
    store.save("deepseek", Some("sk-deep"), Some("deepseek-chat"), None).expect("save");
    store
        .save("openai-compatible", Some("sk-compat"), Some("m"), Some("https://a.example/v1"))
        .expect("save 2");

    let loaded = load_cline_provider_settings_at(&store.providers).expect("load");
    assert_eq!(loaded["apiProvider"], "openai-compatible");
    assert_eq!(loaded["apiKey"], "sk-compat");
}

#[test]
fn cline_reader_normalizes_a_legacy_openai_entry() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "modes": {},
            "providers": {
                "openai": {
                    "settings": { "provider": "openai", "apiKey": "sk-legacy" },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "manual",
                },
            },
        })
        .to_string(),
    )
    .expect("seed");

    // Single entry → no `lastUsedProvider` needed, and the id the panel sees
    // is the one the ACP path understands.
    let loaded = load_cline_provider_settings_at(&store.providers).expect("load");
    assert_eq!(loaded["apiProvider"], "openai-compatible");
}

#[test]
fn cline_reader_declines_to_guess_between_providers() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "modes": {},
            "providers": {
                "deepseek": { "settings": { "provider": "deepseek" }, "updatedAt": "2026-01-01T00:00:00.000Z", "tokenSource": "manual" },
                "anthropic": { "settings": { "provider": "anthropic" }, "updatedAt": "2026-01-01T00:00:00.000Z", "tokenSource": "manual" },
            },
        })
        .to_string(),
    )
    .expect("seed");

    // Guessing here would show one provider's row and overwrite it on the
    // next save; the legacy reader is the better fallback.
    assert!(load_cline_provider_settings_at(&store.providers).is_none());
}

#[test]
fn a_cline_auth_sign_in_is_left_for_the_agent_to_restore() {
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "lastUsedProvider": "cline",
            "modes": {},
            "providers": {
                "cline": {
                    // An OAuth login keeps its credential under `auth`, not
                    // `apiKey` — the shape `cline auth` writes.
                    "settings": { "provider": "cline", "auth": { "accessToken": "oauth-token" } },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "oauth",
                },
            },
        })
        .to_string(),
    )
    .expect("seed");

    let loaded = load_cline_provider_settings_at(&store.providers).expect("load");
    // The panel shows the signed-in provider rather than a blank row…
    assert_eq!(loaded["apiProvider"], "cline");
    assert!(loaded.get("apiKey").is_none());

    // …and the launch carries no credential of its own, so `tryRestoreAuth`
    // finds the login instead of codeg forcing a half-filled BYO provider
    // over it. Both keys are blanked rather than merely omitted: the spawn
    // layer reads an empty value as `env_remove`, which is the only way to
    // strip one the child would otherwise inherit.
    let env = cline_launch_env(serde_json::Value::Object(loaded));
    assert_eq!(env.get("CLINE_API_KEY").map(String::as_str), Some(""));
    assert_eq!(env.get("CLINE_PROVIDER").map(String::as_str), Some(""));
}

#[test]
fn saving_a_sign_in_provider_leaves_its_credential_alone() {
    // The panel shows no key or endpoint field for these, so an empty draft
    // is the absence of an opinion — not an instruction to log the user out.
    let store = ClineStore::new();
    std::fs::create_dir_all(store.providers.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &store.providers,
        serde_json::json!({
            "version": 1,
            "lastUsedProvider": "openai-compatible",
            "modes": {},
            "providers": {
                "cline": {
                    "settings": {
                        "provider": "cline",
                        "apiKey": "account-key",
                        "auth": { "accessToken": "oauth-token" },
                    },
                    "updatedAt": "2026-01-01T00:00:00.000Z",
                    "tokenSource": "oauth",
                },
            },
        })
        .to_string(),
    )
    .expect("seed");

    persist_cline_provider_settings_at(
        &store.providers,
        &store.models,
        "cline",
        None,
        Some("claude-sonnet-5"),
        None,
        None,
    )
    .expect("save");

    let root = read_json_object(&store.providers).expect("read back");
    assert_valid_cline_provider_store(&root);
    let entry = &root["providers"]["cline"];
    assert_eq!(entry["tokenSource"], "oauth");
    assert_eq!(
        entry["settings"]["apiKey"], "account-key",
        "clearing a field the panel never showed would end the session"
    );
    assert_eq!(entry["settings"]["auth"]["accessToken"], "oauth-token");
    // The model IS the panel's to set, and switching providers is the point
    // of the save.
    assert_eq!(entry["settings"]["model"], "claude-sonnet-5");
    assert_eq!(root["lastUsedProvider"], "cline");
}
