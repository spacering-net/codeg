//! Saves that change a file codeg can't read: refused with the file and the
//! place named, and the file left as it was.

use super::*;
use crate::acp::types::CursorStructuredConfig;

/// In every broken file here, on the line that breaks it.
const KEY: &str = "sk-test-0000a1b2";

/// Fine for an agent that reads past comments, and no JSON.
fn commented_json() -> String {
    format!("{{\n  // {KEY}\n  \"kept\": 1\n}}\n")
}

fn broken_toml() -> String {
    format!("[providers.mine]\napi_key = \"{KEY}\" oops\n")
}

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn assert_refused(saved: Result<(), AcpError>, path: &Path, broken: &str) {
    let err = saved.expect_err("refused").to_string();
    assert!(err.contains(&path.display().to_string()), "{err}");
    assert!(err.contains("(line 2, column "), "{err}");
    assert!(!err.contains(KEY), "{err}");
    assert_eq!(fs::read_to_string(path).unwrap(), broken);
}

/// `save` leaves `broken` as it is at `path`, and writes there when the file
/// is blank or missing.
async fn assert_kept<F, Fut>(path: &Path, broken: &str, save: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), AcpError>>,
{
    put(path, broken);
    assert_refused(save().await, path, broken);

    put(path, "\n");
    save().await.expect("over a blank file");
    assert!(!fs::read_to_string(path).unwrap().trim().is_empty());

    fs::remove_file(path).unwrap();
    save().await.expect("without a file");
    assert!(path.is_file());
}

/// Launch `kind` with `env`, as its settings page has it.
async fn launch_with(db: &AppDatabase, kind: AgentType, env: &[(&str, &Path)]) {
    let env = env
        .iter()
        .map(|(name, value)| (name.to_string(), value.display().to_string()))
        .collect();
    acp_update_agent_env_core(kind, true, env, db, &EventEmitter::Noop)
        .await
        .unwrap();
}

/// What a settings page sends with a save.
#[derive(Clone, Default)]
struct Page {
    config_json: Option<String>,
    grok: Option<GrokStructuredConfig>,
    cursor: Option<CursorStructuredConfig>,
}

async fn save_page(db: &AppDatabase, kind: AgentType, page: Page) -> Result<(), AcpError> {
    acp_update_agent_config_core(
        kind,
        page.config_json,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        page.grok,
        None,
        page.cursor,
        db,
        &EventEmitter::Noop,
    )
    .await
}

#[tokio::test]
async fn a_json_settings_file() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let model = Page {
        config_json: Some(r#"{"model":"opus"}"#.to_string()),
        ..Page::default()
    };
    let sandbox = Page {
        cursor: Some(CursorStructuredConfig {
            sandbox_mode: Some("enabled".to_string()),
            ..CursorStructuredConfig::default()
        }),
        ..Page::default()
    };
    for (kind, home_var, file, page) in [
        (
            AgentType::ClaudeCode,
            "CLAUDE_CONFIG_DIR",
            &["settings.json"][..],
            &model,
        ),
        (
            AgentType::Gemini,
            "GEMINI_CLI_HOME",
            &[".gemini", "settings.json"][..],
            &model,
        ),
        (
            AgentType::Antigravity,
            "GEMINI_HOME",
            &["antigravity-cli", "settings.json"][..],
            &model,
        ),
        (
            AgentType::Qoder,
            "QODER_CONFIG_DIR",
            &["settings.json"][..],
            &model,
        ),
        (
            AgentType::Cursor,
            "CURSOR_CONFIG_DIR",
            &["cli-config.json"][..],
            &sandbox,
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        launch_with(&db, kind, &[(home_var, home.path())]).await;
        let path = file
            .iter()
            .fold(home.path().to_path_buf(), |dir, part| dir.join(part));
        assert_kept(&path, &commented_json(), || {
            save_page(&db, kind, page.clone())
        })
        .await;
    }
}

/// A root that is no object holds something too, and a byte-order mark is no
/// reason to lose what follows it.
#[test]
fn json_that_is_no_object_or_starts_with_a_mark() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    put(&path, "[1]\n");
    let err = json_to_change(&path).expect_err("a list").to_string();
    assert!(err.contains("not a JSON object"), "{err}");

    put(&path, "\u{feff}{\"kept\":1}");
    assert_eq!(json_to_change(&path).unwrap()["kept"], 1);
    put(&path, "\u{feff}");
    assert!(json_to_change(&path).unwrap().is_empty());
}

#[tokio::test]
async fn either_of_clines_files() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let home = tempfile::tempdir().unwrap();
    let providers = home.path().join("settings").join("providers.json");
    let models = home.path().join("settings").join("models.json");
    let env = [
        ("CLINE_DATA_DIR", home.path()),
        ("CLINE_PROVIDER_SETTINGS_PATH", Path::new("")),
    ];
    launch_with(&db, AgentType::Cline, &env).await;
    let page = Page {
        config_json: Some(
            r#"{"apiProvider":"openai-compatible","apiKey":"sk-new","model":"m",
                "apiBaseUrl":"https://gw.example/v1"}"#
                .to_string(),
        ),
        ..Page::default()
    };
    let save = || save_page(&db, AgentType::Cline, page.clone());
    let broken = commented_json();

    put(&providers, &broken);
    assert_refused(save().await, &providers, &broken);
    assert!(!models.exists());

    put(&providers, "{}\n");
    put(&models, &broken);
    assert_refused(save().await, &models, &broken);
    assert_eq!(fs::read_to_string(&providers).unwrap(), "{}\n");

    put(&providers, "\n");
    fs::remove_file(&models).unwrap();
    save().await.expect("one blank, the other missing");
    assert_eq!(json_to_change(&providers).unwrap()["version"], 1);
    assert_eq!(json_to_change(&models).unwrap()["version"], 1);
}

#[tokio::test]
async fn any_of_pis_files() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let home = tempfile::tempdir().unwrap();
    let env = [("PI_CODING_AGENT_DIR", home.path())];
    launch_with(&db, AgentType::Pi, &env).await;
    let emitter = EventEmitter::Noop;
    let save = || {
        let update = PiConfigUpdate {
            provider: "gs".to_string(),
            model: "m".to_string(),
            thinking_level: None,
            api_key: Some("sk-new".to_string()),
            custom_base_url: Some("https://gw.example/v1".to_string()),
            custom_api: None,
            model_reasoning: None,
            custom_models: None,
        };
        acp_update_pi_config_core(update, &db, &emitter)
    };
    let files = ["settings.json", "auth.json", "models.json"].map(|name| home.path().join(name));
    let broken = commented_json();
    for path in &files {
        for other in &files {
            put(other, "{}\n");
        }
        put(path, &broken);
        assert_refused(save().await, path, &broken);
        for other in files.iter().filter(|other| *other != path) {
            assert_eq!(fs::read_to_string(other).unwrap(), "{}\n");
        }
    }

    put(&files[0], "\n");
    fs::remove_file(&files[1]).unwrap();
    fs::remove_file(&files[2]).unwrap();
    save().await.expect("one blank, the others missing");
    for path in &files {
        assert!(!json_to_change(path).unwrap().is_empty());
    }
}

#[tokio::test]
async fn kimis_and_groks_toml() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let emitter = EventEmitter::Noop;
    let home = tempfile::tempdir().unwrap();
    let env = [("KIMI_CODE_HOME", home.path())];
    launch_with(&db, AgentType::KimiCode, &env).await;
    let update = KimiCodeConfigUpdate {
        mode: "apikey".to_string(),
        interface_type: Some("kimi".to_string()),
        auth_type: None,
        base_url: None,
        api_key: Some("sk-new".to_string()),
        model: Some("kimi-k2".to_string()),
        max_context_size: None,
        vertex_project: None,
        vertex_location: None,
        raw_config_toml: None,
        reasoning_enabled: None,
        always_thinking: None,
        support_efforts: None,
        default_effort: None,
    };
    let config = home.path().join("config.toml");
    assert_kept(&config, &broken_toml(), || {
        acp_update_kimi_code_config_core(update.clone(), &db, &emitter)
    })
    .await;

    let home = tempfile::tempdir().unwrap();
    let env = [("GROK_HOME", home.path())];
    launch_with(&db, AgentType::Grok, &env).await;
    let page = Page {
        grok: Some(GrokStructuredConfig {
            permission_mode: Some("ask".to_string()),
            ..GrokStructuredConfig::default()
        }),
        ..Page::default()
    };
    let config = home.path().join("config.toml");
    assert_kept(&config, &broken_toml(), || {
        save_page(&db, AgentType::Grok, page.clone())
    })
    .await;
}

/// A text from an editor has the user's keys back in it by the time it is
/// parsed, and the parser's own error quotes the line it stops on.
#[test]
fn toml_from_an_editor_is_refused_without_quoting_it() {
    let broken = broken_toml();
    let grok = persist_grok_native_config_files(&BTreeMap::new(), Some(&broken));
    let codex = apply_codex_sandbox_config(&broken, &CodexSandboxStructuredConfig::default());
    for err in [grok.unwrap_err(), codex.unwrap_err()] {
        let err = err.to_string();
        assert!(err.contains("line 2, column "), "{err}");
        assert!(!err.contains(KEY), "{err}");
    }
}

#[tokio::test]
async fn hermes_yaml_and_env() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.yaml");
    let env = home.path().join(".env");
    let save = |provider: &str, raw: Option<&str>| {
        temp_env::with_var("HERMES_HOME", Some(home.path()), || {
            acp_update_hermes_config_core(
                HermesConfigUpdate {
                    provider: provider.to_string(),
                    api_key: Some("sk-new".to_string()),
                    model: Some("m".to_string()),
                    base_url: Some("https://gw.example/v1".to_string()),
                    raw_config_yaml: raw.map(str::to_string),
                },
                &EventEmitter::Noop,
            )
        })
    };

    let broken = format!("mcp_servers:\n  key: @{KEY}\n");
    assert_kept(&config, &broken, || async { save("custom", None) }).await;

    put(&config, "- kept\n");
    let err = save("custom", None).expect_err("a list").to_string();
    assert!(err.contains("not a YAML mapping"), "{err}");
    assert_eq!(fs::read_to_string(&config).unwrap(), "- kept\n");
    put(&config, "# nothing set yet\n");
    save("custom", None).expect("only a comment");

    // The whole document from the editor is how a broken one is mended.
    put(&config, &broken);
    let mended = "model:\n  provider: openrouter\n";
    save("custom", Some(mended)).expect("mends it");
    assert_eq!(fs::read_to_string(&config).unwrap(), mended);

    // Keys that can't be read are not started over, nor the config changed.
    fs::write(&env, b"OPENROUTER_API_KEY=\xff\n").unwrap();
    let err = save("openrouter", None).expect_err("not text").to_string();
    assert!(err.contains(&env.display().to_string()), "{err}");
    assert_eq!(fs::read(&env).unwrap(), b"OPENROUTER_API_KEY=\xff\n");
    assert_eq!(fs::read_to_string(&config).unwrap(), mended);
}
