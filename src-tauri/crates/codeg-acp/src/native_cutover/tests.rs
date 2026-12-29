//! Fixture rows are inserted the way main's schema has them, without the
//! columns the native drivers added: those take their defaults, as they do
//! when the migration adds them to an existing row.

use sea_orm::TransactionTrait;

use super::*;
use crate::db::service::onboarding_service::{self, InstallOrigin};
use crate::db::test_helpers::fresh_in_memory_db;
use crate::db::AppDatabase;
use crate::drivers::codex::options::Mode;
use crate::models::assistant::AssistantAgentConfig;

const AT: &str = "'2026-12-01 00:00:00'";

async fn exec(db: &AppDatabase, sql: String) {
    db.conn
        .execute_raw(Statement::from_string(DbBackend::Sqlite, sql.clone()))
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The first column of `query`'s one row.
async fn text(db: &AppDatabase, query: &str) -> Option<String> {
    db.conn
        .query_one_raw(Statement::from_string(DbBackend::Sqlite, query.to_owned()))
        .await
        .unwrap_or_else(|e| panic!("{query}: {e}"))
        .unwrap_or_else(|| panic!("{query}: no row"))
        .try_get_by_index(0)
        .expect("text")
}

async fn read(db: &AppDatabase, query: &str) -> Value {
    let raw = text(db, query).await.unwrap_or_else(|| panic!("{query}: null"));
    serde_json::from_str(&raw).expect("JSON")
}

async fn metadata(db: &AppDatabase, key: &str) -> Option<String> {
    app_metadata_service::get_value(&db.conn, key)
        .await
        .expect("metadata")
}

async fn set_metadata(db: &AppDatabase, key: &str, value: &Value) {
    app_metadata_service::upsert_value(&db.conn, key, &value.to_string())
        .await
        .expect("metadata");
}

async fn add_setting(db: &AppDatabase, agent: &str, env: Option<Value>) {
    let env = env.map_or("NULL".to_owned(), |env| format!("'{env}'"));
    exec(
        db,
        format!(
            "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, env_json, \
             created_at, updated_at) VALUES ('\"{agent}\"', '{agent}', 1, 0, {env}, {AT}, {AT})"
        ),
    )
    .await;
}

async fn env_of(db: &AppDatabase, agent: &str) -> Option<Value> {
    text(
        db,
        &format!("SELECT env_json FROM agent_setting WHERE agent_type = '\"{agent}\"'"),
    )
    .await
    .map(|raw| serde_json::from_str(&raw).expect("JSON"))
}

/// A program that is on this computer.
fn program_here() -> String {
    std::env::current_exe()
        .expect("this test")
        .to_string_lossy()
        .into_owned()
}

/// A project whose default agent is Codex.
async fn add_folder(db: &AppDatabase) {
    exec(
        db,
        format!(
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at, \
             default_agent_type) VALUES (1, 'repo', '/work/repo', {AT}, {AT}, {AT}, 'codex')"
        ),
    )
    .await;
}

async fn add_conversation(db: &AppDatabase, id: i32, agent: &str, selector: &str) {
    exec(
        db,
        format!(
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, created_at, updated_at, selector_state) VALUES \
             ({id}, 1, 0, '{agent}', 'completed', 'regular', 1, {AT}, {AT}, '{selector}')"
        ),
    )
    .await;
}

async fn selector(db: &AppDatabase, id: i32) -> String {
    text(
        db,
        &format!("SELECT selector_state FROM conversation WHERE id = {id}"),
    )
    .await
    .expect("a selection")
}

/// A Codex selection as an assistant's editor saved it through codex-acp.
fn old_codex() -> (Value, Value) {
    (
        json!({"config_values": {
            "mode": "agent", "model": "gpt-5.6", "reasoning_effort": "high"
        }}),
        json!({"agent": "Codex", "mode": null, "options": [
            {"id": "mode", "kind": "select", "name": "Mode", "value_label": "Agent"},
            {"id": "model", "kind": "select", "name": "Model", "value_label": "GPT-5.6"},
            {"id": "reasoning_effort", "kind": "select", "name": "Effort", "value_label": "High"}
        ]}),
    )
}

fn native_codex() -> (Value, Value) {
    (
        json!({"config_values": {
            "mode": "auto-review", "model": "gpt-5.6", "effort": "high"
        }}),
        json!({"agent": "Codex", "mode": null, "options": [
            {"id": "mode", "kind": "select", "name": "Mode", "value_label": "Auto-review"},
            {"id": "model", "kind": "select", "name": "Model", "value_label": "GPT-5.6"},
            {"id": "effort", "kind": "select", "name": "Effort", "value_label": "High"}
        ]}),
    )
}

/// The same through pi-acp, whose modes were the thinking levels.
fn old_pi() -> (Value, Value) {
    (
        json!({"mode_id": "high", "config_values": {"model": "openai/gpt-5.6"}}),
        json!({"agent": "Pi", "mode": "Thinking: high", "options": [
            {"id": "model", "kind": "select", "name": "Model", "value_label": "GPT-5.6"}
        ]}),
    )
}

fn native_pi() -> (Value, Value) {
    (
        json!({"mode_id": null, "config_values": {
            "model": "openai/gpt-5.6", "thought_level": "high"
        }}),
        json!({"agent": "Pi", "mode": null, "options": [
            {"id": "model", "kind": "select", "name": "Model", "value_label": "GPT-5.6"},
            {"id": "thought_level", "kind": "select", "name": "Thinking", "value_label": "high"}
        ]}),
    )
}

fn agent_config(agent: &str, (options, labels): (Value, Value)) -> Value {
    json!({"agent_type": agent, "agent_options": options, "label_snapshot": labels})
}

/// A database from before the cut-over with old values in every store.
async fn old_database() -> AppDatabase {
    let db = fresh_in_memory_db().await;
    add_setting(
        &db,
        "codex",
        Some(json!({"CODEX_PATH": program_here(), "CODEX_HOME": "/codex-home"})),
    )
    .await;
    add_setting(
        &db,
        "pi",
        Some(json!({"PI_ACP_PI_COMMAND": format!(" {} ", program_here())})),
    )
    .await;
    add_setting(
        &db,
        "claude_code",
        Some(json!({"CLAUDE_CODE_EXECUTABLE": "claude"})),
    )
    .await;

    add_folder(&db).await;
    add_conversation(
        &db,
        1,
        "codex",
        r#"{"modeId":"workspace-write","composerModeId":"agent-full-access","configValues":{"reasoning_effort":"low"}}"#,
    )
    .await;
    add_conversation(
        &db,
        2,
        "pi",
        r#"{"modeId":"high","composerModeId":null,"configValues":{"model":"openai/gpt-5.6"}}"#,
    )
    .await;
    let (codex, codex_labels) = old_codex();
    let (pi, pi_labels) = old_pi();
    let run = json!({"name": "Reviewer", "agent_options": codex, "instructions": "Be strict."});
    exec(
        &db,
        format!("UPDATE conversation SET assistant_snapshot = '{run}' WHERE id = 1"),
    )
    .await;

    exec(
        &db,
        format!(
            "INSERT INTO assistant (id, uid, name, description, avatar, agent_type, \
             agent_options, label_snapshot, instructions, enabled, sort_order, revision, \
             created_at, updated_at) VALUES (1, 'u-1', 'Reviewer', '', '{{}}', 'codex', \
             '{codex}', '{codex_labels}', '', 1, 0, 4, {AT}, {AT})"
        ),
    )
    .await;
    exec(
        &db,
        format!(
            "INSERT INTO personal_agent (id, name, avatar, agent_type, agent_options, \
             label_snapshot, revision, created_at, updated_at, work_agent_type, \
             work_agent_options, work_label_snapshot) VALUES (1, '', '{{}}', 'pi', '{pi}', \
             '{pi_labels}', 1, {AT}, {AT}, 'codex', '{codex}', '{codex_labels}')"
        ),
    )
    .await;
    let brain = agent_config("pi", old_pi());
    exec(
        &db,
        format!(
            "INSERT INTO personal_agent_segment (id, seq, agent_type, agent_options, \
             start_reason, started_at, ended_at, bot_id) VALUES \
             (1, 1, 'pi', '{brain}', 'first', {AT}, {AT}, 1), \
             (2, 2, 'pi', '{brain}', 'manual', {AT}, NULL, 1)"
        ),
    )
    .await;

    let config = |agent: Option<(&str, &str)>, selection: Value, labels: Value| {
        let mut config = selection;
        if let Some((field, agent)) = agent {
            config[field] = json!(agent);
        }
        config["display_text"] = json!("fix it");
        config["label_snapshot"] = labels;
        config
    };
    let pi_names = json!({"agent_label": "Pi", "mode_label": "Thinking: high",
                          "config_labels": {"model": "GPT-5.6"}});
    let codex_names = json!({"agent_label": "Codex", "config_labels": {
        "mode": "Agent", "model": "GPT-5.6", "reasoning_effort": "High"
    }});
    let automation = config(None, pi.clone(), pi_names);
    let task = config(
        Some(("agent_type", "codex")),
        codex.clone(),
        codex_names.clone(),
    );
    let settings = config(None, codex.clone(), codex_names);
    exec(
        &db,
        format!(
            "INSERT INTO automation (id, name, agent_type, config, created_at, updated_at) \
             VALUES (1, 'Nightly', 'pi', '{automation}', {AT}, {AT})"
        ),
    )
    .await;
    exec(
        &db,
        format!(
            "INSERT INTO work_task (id, folder_id, title, config, status, run_seq, sort_order, \
             created_at, updated_at) VALUES (1, 1, 'Login', '{task}', 'todo', 0, 0, {AT}, {AT})"
        ),
    )
    .await;
    exec(
        &db,
        format!(
            "INSERT INTO work_task_template (id, name, title, config, created_at, updated_at) \
             VALUES (1, 'Fix', '', '{task}', {AT}, {AT})"
        ),
    )
    .await;
    exec(
        &db,
        format!(
            "INSERT INTO work_task_settings (folder_id, config, created_at, updated_at) \
             VALUES (1, '{settings}', {AT}, {AT})"
        ),
    )
    .await;

    set_metadata(
        &db,
        DELEGATION_DEFAULTS_KEY,
        &json!({"codex": codex, "pi": pi, "gemini": {"mode_id": "high"}}),
    )
    .await;
    let generator = json!({"agent": agent_config("codex", old_codex()), "language": "en"});
    set_metadata(&db, "commit_message_generation", &generator).await;
    set_metadata(&db, "commit_message_generation:folder:1", &generator).await;
    set_metadata(&db, "pr_text_generation", &generator).await;
    let voice = json!({
        "polish": {
            "enabled": true,
            "agent": agent_config("codex", old_codex()),
            "consentedAgent": "codex",
        },
    });
    set_metadata(&db, "voice_input", &voice).await;
    db
}

/// Everything the step may change.
async fn dump(db: &AppDatabase) -> Vec<String> {
    let mut out = Vec::new();
    for query in [
        "SELECT agent_type || COALESCE(env_json, '-') FROM agent_setting ORDER BY id",
        "SELECT COALESCE(selector_state, '-') || COALESCE(assistant_snapshot, '-') || updated_at \
         FROM conversation ORDER BY id",
        "SELECT agent_options || label_snapshot || revision FROM assistant ORDER BY id",
        "SELECT COALESCE(agent_options, '-') || COALESCE(label_snapshot, '-') \
         || work_agent_options || work_label_snapshot || revision FROM personal_agent ORDER BY id",
        "SELECT agent_options FROM personal_agent_segment ORDER BY id",
        "SELECT config FROM automation ORDER BY id",
        "SELECT config FROM work_task ORDER BY id",
        "SELECT config FROM work_task_template ORDER BY id",
        "SELECT config FROM work_task_settings ORDER BY id",
        "SELECT key || value FROM app_metadata ORDER BY key",
    ] {
        let rows = db
            .conn
            .query_all_raw(Statement::from_string(DbBackend::Sqlite, query.to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"));
        out.extend(
            rows.iter()
                .map(|row| row.try_get_by_index::<String>(0).expect("text")),
        );
    }
    out
}

fn assert_valid(agent: &str, options: Value, labels: Value) {
    let config: AssistantAgentConfig =
        serde_json::from_value(agent_config(agent, (options, labels))).expect("a config");
    config.validate().expect("complete against its names");
}

#[test]
fn codex_modes_become_ones_the_driver_reads() {
    for (old, native) in [
        ("read-only", "read-only"),
        ("workspace-write", "auto"),
        ("agent", "auto-review"),
        ("agent-full-access", "full-access"),
        ("permission-profile:ci", "profile:ci"),
    ] {
        let sel = ConversationSelection {
            mode_id: Some(old.into()),
            composer_mode_id: Some(old.into()),
            picked_mode: None,
            config_values: [("mode".to_string(), old.to_string())].into(),
            ..Default::default()
        };
        let got = to_native(AgentType::Codex, sel);
        assert_eq!(got.mode_id.as_deref(), Some(native));
        assert_eq!(got.composer_mode_id.as_deref(), Some(native));
        assert_eq!(got.config_values["mode"], native);
        assert!(Mode::parse(native).is_some(), "{native}");
        assert_eq!(to_native(AgentType::Codex, got.clone()), got);
    }
}

#[test]
fn what_is_not_an_old_value_stays() {
    let sel = |mode: &str| ConversationSelection {
        mode_id: Some(mode.into()),
        composer_mode_id: Some(mode.into()),
        picked_mode: None,
        config_values: [("mode".to_string(), mode.to_string())].into(),
        ..Default::default()
    };
    for (kind, mode) in [
        (AgentType::Codex, "auto"),
        (AgentType::Codex, "something-new"),
        (AgentType::Codex, "permission-profile:"),
        (AgentType::Codex, "permission-profile::workspace"),
        (AgentType::Pi, "ultra"),
        // Another agent's ids mean what that agent says.
        (AgentType::ClaudeCode, "agent"),
        (AgentType::Gemini, "high"),
    ] {
        assert_eq!(to_native(kind, sel(mode)), sel(mode), "{kind} {mode}");
    }
}

#[test]
fn the_newer_choice_wins() {
    let codex = to_native(
        AgentType::Codex,
        ConversationSelection {
            config_values: [("reasoning_effort", "low"), ("effort", "high")]
                .map(|(id, value)| (id.to_string(), value.to_string()))
                .into(),
            ..Default::default()
        },
    );
    assert_eq!(codex.config_values.len(), 1);
    assert_eq!(codex.config_values["effort"], "high");

    let pi = |mode: Option<&str>, composer: Option<&str>| {
        to_native(
            AgentType::Pi,
            ConversationSelection {
                mode_id: mode.map(str::to_string),
                composer_mode_id: composer.map(str::to_string),
                picked_mode: None,
                config_values: [("thought_level".to_string(), "medium".to_string())].into(),
                ..Default::default()
            },
        )
    };
    let option_kept = pi(Some("high"), None);
    assert_eq!(option_kept.mode_id, None);
    assert_eq!(option_kept.config_values["thought_level"], "medium");
    // A pick waiting in the composer is newer than what ran.
    let picked = pi(Some("high"), Some("off"));
    assert_eq!(picked.composer_mode_id, None);
    assert_eq!(picked.config_values["thought_level"], "off");
}

#[test]
fn codexs_speed_switches_become_one_choice() {
    let speed = |values: &[(&str, &str)]| {
        let sel = ConversationSelection {
            config_values: values
                .iter()
                .map(|(id, value)| (id.to_string(), value.to_string()))
                .collect(),
            ..Default::default()
        };
        to_native(AgentType::Codex, sel).config_values
    };
    for (old, native) in [
        ("on", "fast"),
        ("off", "off"),
        ("fast", "fast"),
        ("ultrafast", "ultrafast"),
    ] {
        assert_eq!(speed(&[("fast-mode", old)])["fast-mode"], native);
    }
    // The older switch never picks the most expensive speed by itself.
    let both = speed(&[("fast-mode", "off"), ("ultrafast-mode", "on")]);
    assert_eq!(both.len(), 1);
    assert_eq!(both["fast-mode"], "off");
    assert!(speed(&[("ultrafast-mode", "on")]).is_empty());

    let mut options = json!({"config_values": {"fast-mode": "on", "ultrafast-mode": "on"}});
    let mut labels = json!({"agent": "Codex", "mode": null, "options": [
        {"id": "fast-mode", "kind": "select", "name": "Fast mode", "value_label": "On"},
        {"id": "ultrafast-mode", "kind": "select", "name": "Ultrafast", "value_label": "On"}
    ]});
    assert!(convert_document(
        Shape::Selection,
        AgentType::Codex,
        &mut options,
        Some(&mut labels)
    ));
    assert_eq!(options, json!({"config_values": {"fast-mode": "fast"}}));
    assert_eq!(
        labels["options"],
        json!([{"id": "fast-mode", "kind": "select", "name": "Fast mode", "value_label": "Fast"}])
    );
    assert_valid("codex", options, labels);
}

#[tokio::test]
async fn programs_move_to_the_program_setting() {
    let db = old_database().await;
    run(&db.conn).await;
    assert_eq!(
        env_of(&db, "codex").await,
        Some(json!({"CODEX_HOME": "/codex-home"}))
    );
    assert_eq!(env_of(&db, "pi").await, None);
    // The bare name is what a launch finds anyway: no setting for it.
    assert_eq!(env_of(&db, "claude_code").await, None);
    let stored = metadata(&db, BINARY_SETTINGS_KEY).await.expect("settings");
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap(),
        json!({"instances": {
            "codex": {"source": "auto", "explicit_path": program_here()},
            "pi": {"source": "auto", "explicit_path": program_here()}
        }})
    );
}

/// A path from another computer's backup is dropped, not made the one
/// program a launch tries; one that is here is kept.
#[tokio::test]
async fn a_program_that_is_not_here_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("codex");
    let here = dir.path().join("my-pi");
    std::fs::write(&here, "").unwrap();
    let here = here.to_string_lossy();

    let db = fresh_in_memory_db().await;
    add_setting(
        &db,
        "codex",
        Some(json!({"CODEX_PATH": missing.to_string_lossy(), "CODEX_HOME": "/codex-home"})),
    )
    .await;
    add_setting(&db, "pi", Some(json!({"PI_ACP_PI_COMMAND": here}))).await;
    add_setting(
        &db,
        "claude_code",
        Some(json!({"CLAUDE_CODE_EXECUTABLE": "codeg-test-no-such-program"})),
    )
    .await;
    run(&db.conn).await;

    assert_eq!(
        env_of(&db, "codex").await,
        Some(json!({"CODEX_HOME": "/codex-home"}))
    );
    assert_eq!(env_of(&db, "pi").await, None);
    assert_eq!(env_of(&db, "claude_code").await, None);
    let stored = metadata(&db, BINARY_SETTINGS_KEY).await.expect("settings");
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap(),
        json!({"instances": {"pi": {"source": "auto", "explicit_path": here}}})
    );
    assert!(metadata(&db, DONE_KEY).await.is_some());
}

#[test]
fn a_bare_command_is_looked_up_on_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir
        .path()
        .join(if cfg!(windows) { "my-pi.exe" } else { "my-pi" });
    std::fs::write(&file, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let on_path = || Some(dir.path().as_os_str().to_owned());
    assert!(is_program_here("my-pi", on_path()));
    assert!(!is_program_here("other-pi", on_path()));
    assert!(!is_program_here("my-pi", None));
    assert!(!is_program_here("./my-pi", on_path()));
}

#[tokio::test]
async fn a_program_set_since_is_kept() {
    let db = fresh_in_memory_db().await;
    add_setting(&db, "codex", Some(json!({"CODEX_PATH": "/old/codex"}))).await;
    add_setting(
        &db,
        "pi",
        Some(json!({"PI_ACP_PI_COMMAND": "/old/pi", "CODEG_PI_PATH": "/new/pi"})),
    )
    .await;
    let chosen = json!({"instances": {"codex": {"source": "codeg"}}});
    set_metadata(&db, BINARY_SETTINGS_KEY, &chosen).await;
    run(&db.conn).await;
    assert_eq!(env_of(&db, "codex").await, None);
    assert_eq!(
        env_of(&db, "pi").await,
        Some(json!({"CODEG_PI_PATH": "/new/pi"}))
    );
    assert_eq!(
        metadata(&db, BINARY_SETTINGS_KEY).await,
        Some(chosen.to_string())
    );
}

/// Settings nobody can read are not replaced, and the variable is not lost.
#[tokio::test]
async fn a_program_stays_in_the_environment_when_it_has_nowhere_to_go() {
    let db = fresh_in_memory_db().await;
    let env = json!({"CODEX_PATH": program_here()});
    add_setting(&db, "codex", Some(env.clone())).await;
    app_metadata_service::upsert_value(&db.conn, BINARY_SETTINGS_KEY, "not json")
        .await
        .unwrap();
    run(&db.conn).await;
    assert_eq!(env_of(&db, "codex").await, Some(env));
    assert_eq!(
        metadata(&db, BINARY_SETTINGS_KEY).await.as_deref(),
        Some("not json")
    );
}

#[tokio::test]
async fn every_stored_selection_becomes_native() {
    let db = old_database().await;
    run(&db.conn).await;

    assert_eq!(
        serde_json::from_str::<Value>(&selector(&db, 1).await).unwrap(),
        json!({"modeId": "auto", "composerModeId": "full-access",
               "configValues": {"effort": "low"}})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&selector(&db, 2).await).unwrap(),
        json!({"modeId": null, "composerModeId": null,
               "configValues": {"model": "openai/gpt-5.6", "thought_level": "high"}})
    );

    let (codex, codex_labels) = native_codex();
    let (pi, pi_labels) = native_pi();
    assert_eq!(
        read(&db, "SELECT assistant_snapshot FROM conversation WHERE id = 1").await,
        json!({"name": "Reviewer", "agent_options": codex, "instructions": "Be strict."})
    );
    for (agent, table, options, labels, want) in [
        ("codex", "assistant", "agent_options", "label_snapshot", native_codex()),
        ("pi", "personal_agent", "agent_options", "label_snapshot", native_pi()),
        (
            "codex",
            "personal_agent",
            "work_agent_options",
            "work_label_snapshot",
            native_codex(),
        ),
    ] {
        let got_options = read(&db, &format!("SELECT {options} FROM {table}")).await;
        let got_labels = read(&db, &format!("SELECT {labels} FROM {table}")).await;
        assert_eq!((&got_options, &got_labels), (&want.0, &want.1), "{table}.{options}");
        assert_valid(agent, got_options, got_labels);
    }
    // One write each, which clients see as a newer row.
    let revision = "SELECT CAST(revision AS TEXT) FROM";
    assert_eq!(
        text(&db, &format!("{revision} assistant")).await.as_deref(),
        Some("5")
    );
    assert_eq!(
        text(&db, &format!("{revision} personal_agent")).await.as_deref(),
        Some("3")
    );
    // The session that goes on; one that ended is a record.
    let segment = "SELECT agent_options FROM personal_agent_segment WHERE id =";
    assert_eq!(
        read(&db, &format!("{segment} 1")).await,
        agent_config("pi", old_pi())
    );
    assert_eq!(
        read(&db, &format!("{segment} 2")).await,
        agent_config("pi", native_pi())
    );

    let automation = read(&db, "SELECT config FROM automation").await;
    assert_eq!(automation["mode_id"], Value::Null);
    assert_eq!(automation["config_values"], pi["config_values"]);
    assert_eq!(
        automation["label_snapshot"],
        json!({"agent_label": "Pi",
               "config_labels": {"model": "GPT-5.6", "thought_level": "high"}})
    );
    assert_eq!(automation["display_text"], "fix it");
    // The folder's task settings name no agent: they are for its default one.
    for table in ["work_task", "work_task_template", "work_task_settings"] {
        let config = read(&db, &format!("SELECT config FROM {table}")).await;
        assert_eq!(config["config_values"], codex["config_values"], "{table}");
        assert_eq!(
            config["label_snapshot"],
            json!({"agent_label": "Codex", "config_labels": {
                "mode": "Auto-review", "model": "GPT-5.6", "effort": "High"
            }}),
            "{table}"
        );
        assert_eq!(config["display_text"], "fix it", "{table}");
    }

    let value = |raw: Option<String>| -> Value {
        serde_json::from_str(&raw.expect("a value")).expect("JSON")
    };
    assert_eq!(
        value(metadata(&db, DELEGATION_DEFAULTS_KEY).await),
        json!({"codex": codex, "pi": pi, "gemini": {"mode_id": "high"}})
    );
    for key in [
        "commit_message_generation",
        "commit_message_generation:folder:1",
        "pr_text_generation",
    ] {
        assert_eq!(
            value(metadata(&db, key).await),
            json!({"agent": agent_config("codex", (codex.clone(), codex_labels.clone())),
                   "language": "en"}),
            "{key}"
        );
    }
    assert_eq!(
        value(metadata(&db, "voice_input").await),
        json!({
            "polish": {
                "enabled": true,
                "agent": agent_config("codex", (codex.clone(), codex_labels.clone())),
                "consentedAgent": "codex",
            },
        })
    );
    assert_valid("pi", pi, pi_labels);
}

#[tokio::test]
async fn running_again_changes_nothing() {
    let db = old_database().await;
    run(&db.conn).await;
    let once = dump(&db).await;
    run(&db.conn).await;
    assert_eq!(dump(&db).await, once);

    // Nor does converting it all again, as after an import.
    carry_imported(&db.conn).await.unwrap();
    assert_eq!(dump(&db).await, once);
}

/// Stopped after any number of stores, the next start does the rest and
/// arrives where an uninterrupted run does.
#[tokio::test]
async fn an_interrupted_run_is_finished_by_the_next() {
    let whole = old_database().await;
    run(&whole.conn).await;
    let whole = dump(&whole).await;
    for done in 0..=stores().count() {
        let db = old_database().await;
        for store in stores().take(done) {
            carry_store(&db.conn, store).await.unwrap();
        }
        assert_eq!(metadata(&db, DONE_KEY).await, None);
        run(&db.conn).await;
        assert_eq!(dump(&db).await, whole, "after {done} stores");
    }
}

/// A store that fails leaves the others converted and the marker unset.
#[tokio::test]
async fn a_failed_store_is_tried_again_at_the_next_start() {
    let db = old_database().await;
    exec(&db, "ALTER TABLE automation RENAME TO automation_away".into()).await;
    run(&db.conn).await;
    assert_eq!(metadata(&db, DONE_KEY).await, None);
    assert_eq!(
        read(&db, "SELECT config FROM work_task").await["config_values"],
        native_codex().0["config_values"]
    );
    exec(&db, "ALTER TABLE automation_away RENAME TO automation".into()).await;
    run(&db.conn).await;
    assert!(metadata(&db, DONE_KEY).await.is_some());
    assert_eq!(
        read(&db, "SELECT config FROM automation").await["config_values"],
        native_pi().0["config_values"]
    );
}

/// Unknown values and unreadable documents are left byte for byte, and don't
/// keep the step from completing.
#[tokio::test]
async fn what_is_not_understood_is_left_alone() {
    let db = fresh_in_memory_db().await;
    add_folder(&db).await;
    let rows = [
        ("codex", r#"{ "modeId": "something-new", "configValues": {} }"#),
        ("codex", r#"{"modeId":"agent","configValues":{"mode":7}}"#),
        ("codex", r#"{"modeId":["agent"]}"#),
        ("codex", "not json"),
        ("pi", r#"{"modeId":"ultra","configValues":{}}"#),
        ("claude_code", r#"{"modeId":"plan","configValues":{"effort":"high"}}"#),
        ("gemini", r#"{"modeId":"agent","configValues":{"reasoning_effort":"x"}}"#),
    ];
    for (id, (agent, raw)) in (1..).zip(rows) {
        add_conversation(&db, id, agent, raw).await;
    }
    exec(
        &db,
        format!(
            "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, env_json, \
             created_at, updated_at) VALUES ('\"pi\"', 'pi', 1, 0, 'not json', {AT}, {AT})"
        ),
    )
    .await;
    app_metadata_service::upsert_value(&db.conn, DELEGATION_DEFAULTS_KEY, "[]")
        .await
        .unwrap();
    run(&db.conn).await;
    for (id, (_, raw)) in (1..).zip(rows) {
        assert_eq!(selector(&db, id).await, raw);
    }
    assert_eq!(
        text(&db, "SELECT env_json FROM agent_setting").await.as_deref(),
        Some("not json")
    );
    assert_eq!(
        metadata(&db, DELEGATION_DEFAULTS_KEY).await.as_deref(),
        Some("[]")
    );
    assert!(metadata(&db, DONE_KEY).await.is_some());
}

#[tokio::test]
async fn a_new_database_only_gets_the_marker() {
    let db = fresh_in_memory_db().await;
    let mut before = dump(&db).await;
    run(&db.conn).await;
    before.push(format!("{DONE_KEY}done"));
    before.sort();
    let mut after = dump(&db).await;
    after.sort();
    assert_eq!(after, before);
    let record = onboarding_service::load_or_init(&db.conn).await.unwrap();
    assert_eq!(record.origin, InstallOrigin::Fresh);
}

/// Opening an existing database marks its onboarding done; the step has
/// nothing to add, and doesn't make a new one look existing.
#[tokio::test]
async fn an_existing_database_is_never_shown_onboarding() {
    let db = old_database().await;
    run(&db.conn).await;
    let record = onboarding_service::load_or_init(&db.conn).await.unwrap();
    assert_eq!(record.origin, InstallOrigin::Upgraded);
    assert!(record.state.done);
}

/// A backup from before the cut-over replaces the database, marker included:
/// the next start converts it. This computer's own Program setting, which a
/// restore keeps, wins over the backup's.
#[tokio::test]
async fn a_restored_older_database_is_converted() {
    let db = old_database().await;
    let mine = json!({"instances": {"codex": {"source": "mine"}}});
    set_metadata(&db, BINARY_SETTINGS_KEY, &mine).await;
    run(&db.conn).await;
    let stored = metadata(&db, BINARY_SETTINGS_KEY).await.unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored["instances"]["codex"], json!({"source": "mine"}));
    assert_eq!(
        stored["instances"]["pi"]["explicit_path"],
        json!(program_here())
    );
    assert_eq!(
        read(&db, "SELECT agent_options FROM assistant").await,
        native_codex().0
    );
}

/// An import lands in a database the step is done with.
#[tokio::test]
async fn an_import_is_converted_in_its_transaction() {
    let db = fresh_in_memory_db().await;
    run(&db.conn).await;
    add_setting(&db, "pi", Some(json!({"PI_ACP_PI_COMMAND": program_here()}))).await;
    set_metadata(
        &db,
        DELEGATION_DEFAULTS_KEY,
        &json!({"codex": {"mode_id": "agent"}}),
    )
    .await;

    let tx = db.conn.begin().await.unwrap();
    carry_imported(&tx).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(env_of(&db, "pi").await, None);
    let stored = metadata(&db, BINARY_SETTINGS_KEY).await.unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        stored,
        json!({"instances": {"pi": {"source": "auto", "explicit_path": program_here()}}})
    );
    let defaults = metadata(&db, DELEGATION_DEFAULTS_KEY).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&defaults).unwrap(),
        json!({"codex": {"mode_id": "auto-review"}})
    );
}
