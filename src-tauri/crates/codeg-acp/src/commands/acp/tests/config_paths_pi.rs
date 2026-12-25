//! Tests of the `config_paths_pi` area.

use super::*;

#[cfg(test)]
pub fn load_pi_config_core() -> PiConfigProjection {
    load_pi_config_at(&pi_agent_dir())
}

// --- pi models.json: the per-model reasoning declaration -----------------
//
// A custom model written without `reasoning` gets `reasoning: false` from pi,
// which collapses its thinking vocabulary to `["off"]` — every level the
// composer sends is clamped straight back and the picker looks broken. These
// pin the shape pi actually reads.

fn pi_reasoning_spec(
    reasoning: bool,
    map: &[(&str, Option<&str>)],
) -> PiModelReasoningSpec {
    PiModelReasoningSpec {
        reasoning,
        thinking_level_map: map
            .iter()
            .map(|(level, wire)| (level.to_string(), wire.map(str::to_string)))
            .collect(),
    }
}

fn pi_models_of(entry: &serde_json::Map<String, serde_json::Value>) -> Vec<serde_json::Value> {
    entry
        .get("models")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[test]
fn pi_custom_model_adds_a_missing_model_with_its_declaration() {
    let mut entry = serde_json::Map::new();

    apply_pi_custom_model(
        &mut entry,
        "gpt-5.6-sol",
        Some(&pi_reasoning_spec(
            true,
            &[("off", Some("none")), ("minimal", None), ("xhigh", Some("xhigh"))],
        )),
    );

    let models = pi_models_of(&entry);
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"], "gpt-5.6-sol");
    assert_eq!(models[0]["name"], "gpt-5.6-sol");
    assert_eq!(models[0]["reasoning"], true);
    assert_eq!(models[0]["thinkingLevelMap"]["off"], "none");
    assert!(models[0]["thinkingLevelMap"]["minimal"].is_null());
    assert_eq!(models[0]["thinkingLevelMap"]["xhigh"], "xhigh");
}

/// A model that advertises max must retain its map through the Rust write path;
/// unsupported names must still be discarded before pi reads models.json.
#[test]
fn pi_custom_model_persists_max_without_unknown_levels() {
    let mut entry = serde_json::Map::new();
    apply_pi_custom_model(
        &mut entry,
        "reasoning-model",
        Some(&pi_reasoning_spec(
            true,
            &[("minimal", Some("minimal")), ("max", Some("max")), ("ultra", Some("ultra"))],
        )),
    );

    let models = pi_models_of(&entry);
    let map = models[0]["thinkingLevelMap"].as_object().unwrap();
    assert_eq!(map["minimal"], "minimal");
    assert_eq!(map["max"], "max");
    assert!(!map.contains_key("ultra"));
}

#[test]
fn pi_rpc_projection_keeps_only_capabilities_and_rejects_wrong_responses() {
    let line = r#"{"id":"codeg-models","type":"response","command":"get_available_models","success":true,"data":{"models":[{"provider":"openai","id":"gpt-5.6-sol","reasoning":true,"thinkingLevelMap":{"max":"max"},"baseUrl":"https://secret.example","apiKey":"secret"}]}}"#;
    let models = parse_pi_model_capabilities(line).unwrap().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].thinking_level_map["max"], Some("max".into()));
    let projected = serde_json::to_string(&models).unwrap();
    assert!(!projected.contains("secret"));
    // Someone else's line: keep reading.
    assert!(parse_pi_model_capabilities(&line.replace("codeg-models", "other")).is_none());
    // Our answer, refusing or unreadable: stop, and say it failed.
    assert_eq!(
        parse_pi_model_capabilities(&line.replace(r#""success":true"#, r#""success":false"#)),
        Some(Err(()))
    );
    assert_eq!(
        parse_pi_model_capabilities(&line.replace(r#""models":["#, r#""other":["#)),
        Some(Err(()))
    );
}

#[tokio::test]
async fn pi_db_read_error_does_not_select_native_profile() {
    // No migrations: the Pi settings SELECT fails instead of returning None.
    // A failed lookup must not select the process-global Pi profile, where
    // native settings and API keys would otherwise be written.
    let db = AppDatabase {
        conn: sea_orm::Database::connect("sqlite::memory:").await.unwrap(),
    };
    let lookup_failed = |error: AcpError| {
        let message = error.to_string();
        assert!(
            message.contains("Cannot read Pi agent settings"),
            "failed for another reason: {message}"
        );
    };
    lookup_failed(pi_settings_dir_from_db(&db).await.unwrap_err());
    lookup_failed(load_pi_config_for_db(&db).await.unwrap_err());
    let update = PiConfigUpdate {
        provider: "test-provider".into(),
        model: "test-model".into(),
        thinking_level: None,
        api_key: Some("must-not-reach-native-auth".into()),
        custom_base_url: None,
        custom_api: None,
        model_reasoning: None,
        custom_models: None,
    };
    lookup_failed(
        acp_update_pi_config_core(update, &db, &EventEmitter::Noop)
            .await
            .unwrap_err(),
    );
}

#[test]
fn pi_settings_rejects_relative_agent_directory() {
    assert!(pi_settings_dir_checked(PathBuf::from("./agent")).is_err());
    assert!(pi_settings_dir_checked(home_dir_or_default().join("agent")).is_ok());
}

#[test]
fn pi_agent_dir_expands_tilde_override_like_the_pi_runtime() {
    // `~` is the child's home, which `pi_child_home` reads off codeg's own
    // home variable, and other tests point `HOME` at temp dirs through
    // `temp_env`. Pin it, so this test serializes against them on
    // temp_env's lock and the expansion has one home to land in.
    let home = tempfile::tempdir().expect("tempdir");
    temp_env::with_var(CHILD_HOME_KEY, Some(home.path()), || {
        let mut env = BTreeMap::new();
        env.insert("PI_CODING_AGENT_DIR".to_string(), "~/custom-pi".to_string());
        assert_eq!(pi_agent_dir_for_env(&env), home.path().join("custom-pi"));
        // pi's `normalizePath` takes the value verbatim: a padded value is a
        // different (here: relative) directory, not the trimmed one.
        env.insert(
            "PI_CODING_AGENT_DIR".to_string(),
            " ~/custom-pi".to_string(),
        );
        assert_eq!(pi_agent_dir_for_env(&env), PathBuf::from(" ~/custom-pi"));
    });
}

/// `~` is the CHILD's home — a launch that relocates `HOME` relocates pi's
/// profile with it. A key the launch leaves alone is inherited from codeg,
/// while a blank one is removed from the child, so pi falls back to its
/// default instead of inheriting anything.
#[cfg(unix)]
#[test]
fn pi_agent_dir_follows_the_child_env() {
    let home = tempfile::tempdir().unwrap();
    let inherited = || Some(std::ffi::OsString::from("/codeg/own/pi-agent"));
    let mut env = BTreeMap::new();
    env.insert(
        "HOME".to_string(),
        home.path().to_string_lossy().into_owned(),
    );
    assert_eq!(
        pi_agent_dir_for_child(&env, inherited()),
        PathBuf::from("/codeg/own/pi-agent")
    );

    env.insert("PI_CODING_AGENT_DIR".to_string(), "~/isolated".to_string());
    assert_eq!(
        pi_agent_dir_for_child(&env, inherited()),
        home.path().join("isolated")
    );

    env.insert("PI_CODING_AGENT_DIR".to_string(), String::new());
    assert_eq!(
        pi_agent_dir_for_child(&env, inherited()),
        home.path().join(".pi").join("agent")
    );

    // A relative HOME is taken verbatim too, so pi's default profile is
    // relative to its cwd, the workspace.
    env.insert("HOME".to_string(), "home-in-repo".to_string());
    assert_eq!(
        pi_agent_dir_for_child(&env, inherited()),
        PathBuf::from("home-in-repo").join(".pi").join("agent")
    );
    assert!(pi_settings_dir_checked(pi_agent_dir_for_env(&env)).is_err());
}

/// Node keeps whatever home variable the child has — inherited empty
/// included, from which pi derives a `.pi/agent` relative to its cwd — and
/// asks the OS only when the launch removed it or there never was one.
#[test]
fn pi_child_home_is_whatever_home_the_child_has() {
    use std::ffi::OsString;
    let untouched = BTreeMap::new();
    assert_eq!(
        pi_child_home_from(&untouched, Some(OsString::new())),
        PathBuf::new()
    );
    assert_eq!(
        pi_child_home_from(&untouched, Some(OsString::from("inherited-home"))),
        PathBuf::from("inherited-home")
    );
    let account = account_home_dir().unwrap_or_else(home_dir_or_default);
    assert_eq!(pi_child_home_from(&untouched, None), account);
    let removed = BTreeMap::from([(CHILD_HOME_KEY.to_string(), String::new())]);
    assert_eq!(
        pi_child_home_from(&removed, Some(OsString::from("codeg-home"))),
        account
    );
}

/// Env names are case-insensitive on Windows only: there a lowercase key is
/// the variable pi reads; elsewhere it is a different variable.
#[test]
fn launch_env_names_follow_the_platform_case_rules() {
    let env = BTreeMap::from([("pi_coding_agent_dir".to_string(), "somewhere".to_string())]);
    let found = launch_env_value(&env, "PI_CODING_AGENT_DIR");
    if cfg!(windows) {
        assert_eq!(found, Some("somewhere"));
    } else {
        assert_eq!(found, None);
    }
}

#[test]
fn pi_config_projection_reads_selected_agent_directory() {
    let default = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    fs::write(default.path().join("settings.json"), r#"{"defaultModel":"wrong"}"#).unwrap();
    fs::write(custom.path().join("settings.json"), r#"{"defaultModel":"right","defaultThinkingLevel":"max"}"#).unwrap();
    let loaded = load_pi_config_at(custom.path());
    assert_eq!(loaded.default_model.as_deref(), Some("right"));
    assert_eq!(loaded.default_thinking_level.as_deref(), Some("max"));
}

/// How long a test waits on a fake pi that is expected to answer. The query
/// returns the moment pi replies, so this only bounds a real hang — while a
/// fake that answers in milliseconds can still take seconds to start on a
/// loaded CI runner (Windows `cmd.exe` above all), and a tight bound turns
/// that stall into a spurious `TimedOut`.
const PI_ANSWER_DEADLINE: Duration = Duration::from_secs(30);

/// The copy of pi a launch runs, as detection answers it.
fn pi_at(program: &Path) -> Option<crate::readiness::UsedCopy> {
    Some(crate::readiness::UsedCopy {
        program: program.to_path_buf(),
        version: None,
        source: codeg_protocol::agent::BinarySource {
            origin: codeg_protocol::agent::BinaryOrigin::Mine,
            path: None,
        },
        extra_env: vec![("PI_TEST_EXTRA".to_string(), "1".to_string())],
    })
}

#[cfg(unix)]
fn fake_pi(dir: &Path, name: &str, body: &str) -> PathBuf {
    let script = dir.join(name);
    crate::process::write_test_script(&script, &format!("#!/bin/sh\n{body}"));
    script
}

#[cfg(unix)]
#[tokio::test]
async fn pi_rpc_runs_the_copy_it_is_given_with_the_agent_dir_offline() {
    let temp = tempfile::tempdir().unwrap();
    let command_dir = temp.path().join("Pi runtime with spaces");
    fs::create_dir(&command_dir).unwrap();
    let script = fake_pi(
        &command_dir,
        "pi",
        r#"read request
case "$request $*" in
  *codeg-models*--offline*--no-session*--no-extensions*)
    if [ -n "$PI_CODING_AGENT_DIR" ] && [ "$PI_TEST_EXTRA" = 1 ]; then
      printf '%s\n' '{"id":"codeg-models","type":"response","command":"get_available_models","success":true,"data":{"models":[{"provider":"openai","id":"via-override","reasoning":true,"thinkingLevelMap":{"max":"max"}}]}}'
    fi
    ;;
esac
"#,
    );
    let mut env = BTreeMap::new();
    env.insert("PI_CODING_AGENT_DIR".into(), temp.path().to_string_lossy().into_owned());
    let catalog = query_pi_model_catalog(pi_at(&script), &env, PI_ANSWER_DEADLINE).await;
    assert_eq!(catalog.status, PiCatalogStatus::Ok);
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].id, "via-override");
}

/// The panel words its hint from the status, so each way of not getting an
/// answer has to be told apart from "pi answered and does not list it".
#[cfg(unix)]
#[tokio::test]
async fn pi_catalog_says_why_pi_gave_no_answer() {
    let temp = tempfile::tempdir().unwrap();
    let agent_dir = temp.path().to_string_lossy().into_owned();
    let status_for = |pi: Option<crate::readiness::UsedCopy>, dir: &str, deadline: Duration| {
        let env = BTreeMap::from([("PI_CODING_AGENT_DIR".to_string(), dir.to_string())]);
        async move { query_pi_model_catalog(pi, &env, deadline).await.status }
    };

    assert_eq!(
        status_for(pi_at(Path::new("/opt/pi")), "./agent", PI_ANSWER_DEADLINE).await,
        PiCatalogStatus::RelativePath
    );
    assert_eq!(
        status_for(None, &agent_dir, PI_ANSWER_DEADLINE).await,
        PiCatalogStatus::NotFound
    );
    let refusing = fake_pi(
        temp.path(),
        "refusing-pi",
        r#"read request
printf '%s\n' '{"id":"codeg-models","type":"response","command":"get_available_models","success":false,"error":"boom"}'
"#,
    );
    assert_eq!(
        status_for(pi_at(&refusing), &agent_dir, PI_ANSWER_DEADLINE).await,
        PiCatalogStatus::Failed
    );
    let silent = fake_pi(temp.path(), "silent-pi", "read request\n");
    assert_eq!(
        status_for(pi_at(&silent), &agent_dir, PI_ANSWER_DEADLINE).await,
        PiCatalogStatus::Failed
    );
    let slow = fake_pi(temp.path(), "slow-pi", "sleep 30\n");
    assert_eq!(
        status_for(pi_at(&slow), &agent_dir, Duration::from_millis(500)).await,
        PiCatalogStatus::TimedOut
    );
}

#[cfg(windows)]
#[tokio::test]
async fn pi_rpc_launches_a_cmd_from_a_path_with_spaces() {
    let temp = tempfile::tempdir().unwrap();
    let command_dir = temp.path().join("Pi runtime with spaces");
    fs::create_dir(&command_dir).unwrap();
    let script = command_dir.join("pi.cmd");
    fs::write(
        &script,
        r#"@echo off
set /p request=
echo {"id":"codeg-models","type":"response","command":"get_available_models","success":true,"data":{"models":[{"provider":"openai","id":"windows","reasoning":true,"thinkingLevelMap":{"max":"max"}}]}}
"#.replace('\n', "\r\n"),
    ).unwrap();
    let env = BTreeMap::from([(
        "PI_CODING_AGENT_DIR".to_string(),
        temp.path().to_string_lossy().into_owned(),
    )]);
    let catalog = query_pi_model_catalog(pi_at(&script), &env, PI_ANSWER_DEADLINE).await;
    assert_eq!(catalog.status, PiCatalogStatus::Ok);
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].id, "windows");
}

/// The older writer skipped an already-listed model entirely, so a declaration
/// could never reach one. Upserting must still leave every field the form has
/// no opinion about — including a renamed `name` — exactly as the user left it.
#[test]
fn pi_custom_model_upserts_without_clobbering_hand_tuned_fields() {
    let mut entry = serde_json::Map::new();
    entry.insert(
        "models".to_string(),
        serde_json::json!([
            { "id": "other", "name": "Other" },
            {
                "id": "gpt-5.6-sol",
                "name": "My renamed model",
                "contextWindow": 400000,
                "cost": { "input": 5, "output": 30, "cacheRead": 0.5, "cacheWrite": 0 },
                "compat": { "some": "knob" },
            },
        ]),
    );

    apply_pi_custom_model(
        &mut entry,
        "gpt-5.6-sol",
        Some(&pi_reasoning_spec(true, &[("off", Some("none"))])),
    );

    let models = pi_models_of(&entry);
    assert_eq!(models.len(), 2, "no duplicate entry for the same id");
    let target = models
        .iter()
        .find(|m| m["id"] == "gpt-5.6-sol")
        .expect("model kept");
    assert_eq!(target["name"], "My renamed model");
    assert_eq!(target["contextWindow"], 400000);
    assert_eq!(target["cost"]["input"], 5);
    assert_eq!(target["compat"]["some"], "knob");
    assert_eq!(target["reasoning"], true);
    assert_eq!(models[0]["id"], "other", "untouched sibling stays put");
}

/// The panel's list is the provider's list: a kept model stays as the user
/// tuned it, a new one gets exactly what pi's schema asks for, a dropped
/// one goes, and the chosen model is always there.
#[test]
fn pi_custom_models_take_the_panels_whole_list() {
    let mut entry = serde_json::Map::new();
    entry.insert(
        "models".to_string(),
        serde_json::json!([
            { "id": "kept", "name": "Kept", "contextWindow": 400000 },
            { "id": "dropped", "name": "Dropped" },
            { "name": "no id: pi would reject the whole file" },
        ]),
    );
    set_pi_custom_models(
        &mut entry,
        &[" kept ".to_string(), "fresh".to_string(), "kept".to_string()],
        "chosen",
    );
    assert_eq!(
        pi_models_of(&entry),
        vec![
            serde_json::json!({ "id": "kept", "name": "Kept", "contextWindow": 400000 }),
            serde_json::json!({ "id": "fresh", "name": "fresh" }),
            serde_json::json!({ "id": "chosen", "name": "chosen" }),
        ]
    );
}

#[test]
fn pi_stored_api_key_reads_only_an_api_key_entry() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("auth.json"),
        serde_json::json!({
            "relay": { "type": "api_key", "key": " sk-relay " },
            "oauthed": { "type": "oauth", "access": "token" },
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        pi_stored_api_key_at(dir.path(), "relay").as_deref(),
        Some("sk-relay")
    );
    assert_eq!(pi_stored_api_key_at(dir.path(), "oauthed"), None);
    assert_eq!(pi_stored_api_key_at(dir.path(), "missing"), None);
}

/// Turning the switch off only flips the flag: the level selection stays on
/// disk so re-enabling restores it instead of making the user re-pick.
#[test]
fn pi_custom_model_disabling_reasoning_keeps_the_level_map() {
    let mut entry = serde_json::Map::new();
    apply_pi_custom_model(
        &mut entry,
        "m",
        Some(&pi_reasoning_spec(true, &[("minimal", None)])),
    );

    apply_pi_custom_model(
        &mut entry,
        "m",
        Some(&pi_reasoning_spec(false, &[("minimal", None)])),
    );

    let models = pi_models_of(&entry);
    assert_eq!(models[0]["reasoning"], false);
    assert!(models[0]["thinkingLevelMap"]["minimal"].is_null());
}

/// `{}` would read as a declaration that constrains nothing; drop the key so
/// pi falls back to its own defaults.
#[test]
fn pi_custom_model_drops_an_empty_level_map() {
    let mut entry = serde_json::Map::new();
    apply_pi_custom_model(
        &mut entry,
        "m",
        Some(&pi_reasoning_spec(true, &[("low", Some("LOW"))])),
    );

    apply_pi_custom_model(&mut entry, "m", Some(&pi_reasoning_spec(true, &[])));

    let models = pi_models_of(&entry);
    assert!(models[0].get("thinkingLevelMap").is_none());
}

/// pi-acp rejects a level name outside pi's fixed seven with `invalidParams`, so
/// one must never reach disk.
#[test]
fn pi_custom_model_filters_levels_pi_does_not_know() {
    let mut entry = serde_json::Map::new();

    apply_pi_custom_model(
        &mut entry,
        "m",
        Some(&pi_reasoning_spec(
            true,
            &[("ultra", Some("ultra")), ("high", Some("high"))],
        )),
    );

    let models = pi_models_of(&entry);
    let map = models[0]["thinkingLevelMap"].as_object().unwrap();
    assert!(!map.contains_key("ultra"));
    assert_eq!(map["high"], "high");
}

/// Built-in providers (and any client that predates the control) send no spec.
/// That must not erase a declaration already on disk.
#[test]
fn pi_custom_model_without_a_spec_leaves_the_declaration_alone() {
    let mut entry = serde_json::Map::new();
    entry.insert(
        "models".to_string(),
        serde_json::json!([
            { "id": "m", "name": "m", "reasoning": true,
              "thinkingLevelMap": { "off": "none" } },
        ]),
    );

    apply_pi_custom_model(&mut entry, "m", None);

    let models = pi_models_of(&entry);
    assert_eq!(models[0]["reasoning"], true);
    assert_eq!(models[0]["thinkingLevelMap"]["off"], "none");
}

/// What the writer emits has to survive the read the panel rehydrates from,
/// or reopening the settings would show the wrong chips.
#[test]
fn pi_custom_models_projection_reads_back_what_was_written() {
    let mut entry = serde_json::Map::new();
    apply_pi_custom_model(
        &mut entry,
        "gpt-5.6-sol",
        Some(&pi_reasoning_spec(
            true,
            &[("off", Some("none")), ("minimal", None), ("low", Some("LOW"))],
        )),
    );

    let models = pi_custom_models_from_entry(&serde_json::Value::Object(entry));

    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-5.6-sol");
    assert_eq!(models[0].reasoning, Some(true));
    assert_eq!(models[0].thinking_level_map["off"], Some("none".to_string()));
    assert_eq!(models[0].thinking_level_map["minimal"], None);
    assert_eq!(models[0].thinking_level_map["low"], Some("LOW".to_string()));
}

/// A model with no `reasoning` key must project as `None`, not `Some(false)` —
/// the panel distinguishes "never declared" from "declared off".
#[test]
fn pi_custom_models_projection_keeps_an_undeclared_model_undeclared() {
    let entry = serde_json::json!({
        "models": [
            { "id": "b", "name": "b" },
            { "id": "a", "name": "a", "thinkingLevelMap": { "low": 7 } },
            { "name": "no id at all" },
        ]
    });

    let models = pi_custom_models_from_entry(&entry);

    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["a", "b"],
        "sorted by id, entries without one skipped"
    );
    assert_eq!(models[0].reasoning, None);
    assert!(
        models[0].thinking_level_map.is_empty(),
        "a non-string, non-null wire value is dropped rather than guessed at"
    );
}

/// End to end through the files pi actually reads: the panel's rehydrate path
/// must find the declaration under the provider it was saved to.
#[test]
fn load_pi_config_projects_custom_provider_models() {
    let tmp = tempfile::tempdir().expect("tempdir");
    temp_env::with_var("PI_CODING_AGENT_DIR", Some(tmp.path()), || {
        fs::write(
            tmp.path().join("settings.json"),
            r#"{"defaultProvider":"gs","defaultModel":"gpt-5.6-sol","defaultThinkingLevel":"high"}"#,
        )
        .unwrap();
        fs::write(
            tmp.path().join("models.json"),
            r#"{"providers":{"gs":{"api":"openai-responses","baseUrl":"https://example.test/v1",
                   "models":[{"id":"gpt-5.6-sol","name":"gpt-5.6-sol","reasoning":true,
                   "thinkingLevelMap":{"off":"none","minimal":null,"xhigh":"xhigh"}}]}}}"#,
        )
        .unwrap();

        let cfg = load_pi_config_core();

        assert_eq!(cfg.default_provider.as_deref(), Some("gs"));
        assert_eq!(cfg.default_thinking_level.as_deref(), Some("high"));
        let provider = &cfg.custom_providers[0];
        assert_eq!(provider.id, "gs");
        assert_eq!(provider.api, "openai-responses");
        assert_eq!(provider.models[0].id, "gpt-5.6-sol");
        assert_eq!(provider.models[0].reasoning, Some(true));
        assert_eq!(
            provider.models[0].thinking_level_map["xhigh"],
            Some("xhigh".to_string())
        );
    });
}

#[test]
fn pi_files_are_read_past_a_byte_order_mark() {
    // pi strips a UTF-8 byte-order mark before parsing its files. Read as
    // corrupt instead, the settings merge-write would replace every key
    // the user had with codeg's three.
    let tmp = tempfile::tempdir().expect("tempdir");
    let settings = tmp.path().join("settings.json");
    fs::write(
        &settings,
        "\u{feff}{\"enabledModels\":[\"openai/*\"],\"sessionDir\":\"/s\"}",
    )
    .unwrap();

    let map = read_json_object_or_empty(&settings);
    assert_eq!(map.get("sessionDir"), Some(&serde_json::json!("/s")));
}
