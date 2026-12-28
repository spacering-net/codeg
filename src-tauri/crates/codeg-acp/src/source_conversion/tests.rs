//! Databases as v0.60.0 left them, the files of the CLIs beside them, and what
//! the agents go on with.

use std::fs;

use super::*;
use crate::acp::codex_catalog_commit::{txn::JOURNAL_FILE, write_own_provider};
use crate::agents::resolver::managed_home_dir;
use crate::db::test_helpers::{db_before, fresh_in_memory_db, migrate};

const AT: &str = "'2026-12-01 00:00:00'";
/// The first migration v0.60.0 didn't have.
const AFTER_0_60: &str = "m20261222_000001_agent_instances";
/// The one that makes sources of the accounts the versions between had.
const SOURCES: &str = "m20261226_000001_sources";

const RELAY: &str = "https://relay.example/anthropic";
const RELAY_V1: &str = "https://relay.example/v1";
const KEY: &str = "sk-relay-0001";
const PROXY: &str = "http://127.0.0.1:7890";

/// A computer: a database, a home directory and the environment Codeg was
/// started with.
struct Computer {
    dir: tempfile::TempDir,
    db: AppDatabase,
    vars: Env,
}

impl Computer {
    /// One v0.60.0 ran on.
    async fn before() -> Self {
        Self::before_migration(AFTER_0_60).await
    }

    async fn before_migration(name: &str) -> Self {
        Self {
            dir: tempfile::tempdir().expect("a directory"),
            db: db_before(name).await,
            vars: Env::new(),
        }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn host(&self) -> Host {
        Host {
            home: self.home(),
            vars: self.vars.clone(),
        }
    }

    fn write(&self, file: &str, text: impl AsRef<str>) {
        let path = self.home().join(file);
        fs::create_dir_all(path.parent().expect("a directory")).expect("make it");
        fs::write(path, text.as_ref()).expect("write");
    }

    fn file(&self, file: &str) -> String {
        fs::read_to_string(self.home().join(file)).unwrap_or_default()
    }

    /// Everything kept from before, by run and name.
    fn backups(&self) -> BTreeMap<PathBuf, String> {
        let Ok(runs) = fs::read_dir(self.data().join(BACKUPS_DIR)) else {
            return BTreeMap::new();
        };
        runs.map(|run| run.expect("a run").path())
            .flat_map(|run| fs::read_dir(run).expect("its files"))
            .map(|file| file.expect("a file").path())
            .map(|path| {
                let text = fs::read_to_string(&path).expect("read");
                (path, text)
            })
            .collect()
    }

    async fn exec(&self, sql: impl Into<String>) {
        let sql = sql.into();
        self.db
            .conn
            .execute_raw(Statement::from_string(DbBackend::Sqlite, sql.clone()))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// The first column of `query`'s rows; null as an empty text.
    async fn texts(&self, query: &str) -> Vec<String> {
        self.db
            .conn
            .query_all_raw(Statement::from_string(DbBackend::Sqlite, query.to_owned()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"))
            .into_iter()
            .map(|row| {
                let text: Option<String> = row.try_get_by_index(0).expect("text");
                text.unwrap_or_default()
            })
            .collect()
    }

    /// An agent's row with the variables saved for it.
    async fn agent(&self, kind: &str, env: Value) {
        let env = match env {
            Value::Null => "NULL".to_owned(),
            env => format!("'{env}'"),
        };
        self.exec(format!(
            "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, env_json, \
             created_at, updated_at) VALUES ('\"{kind}\"', '{kind}', 1, 0, {env}, {AT}, {AT})"
        ))
        .await;
    }

    async fn provider(&self, id: i32, name: &str, protocol: &str, url: &str, key: &str) {
        let endpoints = json!([{"protocol": protocol, "baseUrl": url}]);
        self.exec(format!(
            "INSERT INTO model_provider (id, name, api_url, api_key, agent_types_json, \
             agent_type, endpoints_json, created_at, updated_at) VALUES \
             ({id}, '{name}', '{url}', '{key}', '[]', '', '{endpoints}', {AT}, {AT})"
        ))
        .await;
    }

    /// Pick a provider for an agent.
    async fn bind(&self, kind: &str, provider: i32, protocol: &str, model: Option<&str>) {
        let model = model.map_or("NULL".to_owned(), |model| format!("'{model}'"));
        self.exec(format!(
            "UPDATE agent_setting SET model_provider_id = {provider}, \
             model_provider_protocol = '{protocol}', model_provider_model = {model} \
             WHERE agent_type = '\"{kind}\"'"
        ))
        .await;
    }

    async fn conversation(&self, id: i32, kind: &str, session: &str) {
        self.exec(format!(
            "INSERT OR IGNORE INTO folder (id, name, path, last_opened_at, created_at, \
             updated_at) VALUES (1, 'repo', '/work/repo', {AT}, {AT}, {AT})"
        ))
        .await;
        self.exec(format!(
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, external_id, created_at, updated_at) VALUES \
             ({id}, 1, 0, '{kind}', 'completed', 'regular', 1, '{session}', {AT}, {AT})"
        ))
        .await;
    }

    async fn convert(&self) -> bool {
        convert(&self.db.conn, &self.data(), &self.host()).await
    }

    /// The first start of this version, and one more.
    async fn upgrade(&self) {
        migrate(&self.db).await;
        assert!(self.convert().await, "something was left");
        let (state, backups) = (self.state().await, self.backups());
        assert!(self.convert().await, "something was left the second time");
        assert_eq!(self.state().await, state, "the second time changed something");
        assert_eq!(self.backups(), backups);
    }

    /// Everything the conversion writes.
    async fn state(&self) -> Vec<String> {
        let mut out = Vec::new();
        for query in [
            "SELECT json_array(agent_type, env_json, model_provider_id, \
             model_provider_protocol, model_provider_model) FROM agent_setting ORDER BY id",
            "SELECT json_array(id, source_type, sort_order, auto_use, enabled, account_mode, \
             env_json, model_provider_id, model_provider_protocol, model_provider_model) \
             FROM agent_instance ORDER BY agent_type, sort_order, id",
            "SELECT json_array(id, name, api_key, endpoints_json, no_key, preset_id) \
             FROM model_provider ORDER BY id",
            "SELECT json_array(id, agent_instance) FROM conversation ORDER BY id",
            "SELECT json_array(key, value) FROM app_metadata WHERE key LIKE 'sources.%' \
             ORDER BY key",
        ] {
            out.extend(self.texts(query).await);
        }
        for file in [".codex/config.toml", ".codex/auth.json"] {
            out.push(self.file(file));
        }
        out
    }

    /// An agent's list, with "by hand" behind what isn't used by itself.
    async fn list(&self, kind: &str) -> Vec<String> {
        self.texts(&format!(
            "SELECT id || CASE WHEN auto_use THEN '' ELSE ' by hand' END FROM agent_instance \
             WHERE agent_type = '{kind}' AND removed_at IS NULL ORDER BY sort_order, id"
        ))
        .await
    }

    async fn source(&self, id: &str) -> agent_instance::Model {
        agent_instance::Entity::find_by_id(id.to_owned())
            .one(&self.db.conn)
            .await
            .expect("sources")
            .unwrap_or_else(|| panic!("no source {id}"))
    }

    async fn provider_of(&self, id: &str) -> model_provider::Model {
        let provider = self.source(id).await.model_provider_id.expect("a provider's");
        model_provider::Entity::find_by_id(provider)
            .one(&self.db.conn)
            .await
            .expect("providers")
            .expect("there")
    }

    /// What is saved for the agent now; it must be bound to nothing.
    async fn env(&self, kind: &str) -> Value {
        let row = self
            .texts(&format!(
                "SELECT json_array(json(env_json), model_provider_id, model_provider_protocol, \
                 model_provider_model) FROM agent_setting WHERE agent_type = '\"{kind}\"'"
            ))
            .await;
        let row: Value = serde_json::from_str(&row[0]).expect("JSON");
        for column in 1..4 {
            assert_eq!(row[column], Value::Null, "{kind} is still bound: {row}");
        }
        row[0].clone()
    }

    async fn on(&self, conversation: i32) -> String {
        let query = format!("SELECT agent_instance FROM conversation WHERE id = {conversation}");
        self.texts(&query).await.remove(0)
    }

    /// What the agent's page says once: from, to.
    async fn note(&self, kind: AgentType) -> Option<(String, String)> {
        source_upgrade_notes(&self.db)
            .await
            .expect("notes")
            .into_iter()
            .find(|note| note.kind == kind)
            .map(|note| (note.from, note.to))
    }
}

fn pair(from: &str, to: &str) -> Option<(String, String)> {
    Some((from.to_owned(), to.to_owned()))
}

fn source_env(source: &agent_instance::Model) -> Value {
    json!(env_of(source))
}

// ── a provider was picked ───────────────────────────────────────────────────

#[tokio::test]
async fn a_provider_an_agent_ran_on_is_its_first_source() {
    let gemini = "https://relay.example/gemini";
    for (kind, protocol, url, (url_var, key_var), model) in [
        (
            "claude_code",
            "anthropic_messages",
            RELAY,
            ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"),
            r#"{"main":"glm-5","haiku":"glm-5-air"}"#,
        ),
        (
            "gemini",
            "gemini",
            gemini,
            ("GOOGLE_GEMINI_BASE_URL", "GEMINI_API_KEY"),
            "gemini-3-pro",
        ),
        (
            "antigravity",
            "openai_chat",
            RELAY_V1,
            ("AGY_LLM_GATEWAY_URL", "AGY_LLM_GATEWAY_API_KEY"),
            "glm-5",
        ),
        (
            "deepseek",
            "anthropic_messages",
            RELAY,
            ("DEEPSEEK_BASE_URL", "DEEPSEEK_API_KEY"),
            "deepseek-v4",
        ),
    ] {
        let computer = Computer::before().await;
        computer.provider(1, "Relay", protocol, url, KEY).await;
        // v0.60.0 saved copies of what it passed on.
        let env = json!({url_var: url, key_var: KEY, "HTTPS_PROXY": PROXY});
        computer.agent(kind, env).await;
        computer.bind(kind, 1, protocol, Some(model)).await;
        computer.conversation(1, kind, "s1").await;
        computer.upgrade().await;

        let id = format!("{kind}@relay");
        assert_eq!(computer.list(kind).await, std::slice::from_ref(&id));
        let source = computer.source(&id).await;
        assert_eq!(source.source_type, "provider");
        assert_eq!(source.model_provider_id, Some(1));
        assert_eq!(source.model_provider_protocol.as_deref(), Some(protocol));
        assert_eq!(source.model_provider_model.as_deref(), Some(model), "{kind}");
        assert_eq!(source.env_json, None, "{kind}");
        assert_eq!(computer.env(kind).await, json!({"HTTPS_PROXY": PROXY}));
        assert_eq!(computer.on(1).await, id);
        let kind = AgentType::from_wire(kind).expect("a kind");
        assert_eq!(computer.note(kind).await, pair("Relay", "Relay"));
    }
}

/// Gemini CLI signed in with Google doesn't look at the key it is given.
#[tokio::test]
async fn a_picked_provider_that_was_not_used_waits_behind_the_own_settings() {
    let computer = Computer::before().await;
    let url = "https://relay.example/gemini";
    computer.provider(1, "Relay", "gemini", url, KEY).await;
    let env = json!({"GOOGLE_GEMINI_BASE_URL": url, "GEMINI_API_KEY": KEY, "HTTPS_PROXY": PROXY});
    computer.agent("gemini", env).await;
    computer.bind("gemini", 1, "gemini", None).await;
    computer.conversation(1, "gemini", "s1").await;
    computer.write(
        ".gemini/settings.json",
        r#"{"security": {"auth": {"selectedType": "oauth-personal"}}}"#,
    );
    computer.upgrade().await;

    assert_eq!(
        computer.list("gemini").await,
        ["gemini", "gemini@relay by hand"]
    );
    assert_eq!(computer.env("gemini").await, json!({"HTTPS_PROXY": PROXY}));
    assert_eq!(computer.on(1).await, "");
    assert_eq!(computer.note(AgentType::Gemini).await, None);
}

/// Claude Code sent its login to a provider without a key, and still does.
#[tokio::test]
async fn a_claude_login_goes_on_to_a_provider_without_a_key() {
    let computer = Computer::before().await;
    let url = "http://127.0.0.1:4000";
    computer
        .provider(1, "Local", "anthropic_messages", url, "")
        .await;
    computer.agent("claude_code", Value::Null).await;
    computer
        .bind("claude_code", 1, "anthropic_messages", None)
        .await;
    computer.upgrade().await;

    assert_eq!(
        computer.list("claude_code").await,
        ["claude_code", "claude_code@local by hand"]
    );
    assert_eq!(
        computer.env("claude_code").await,
        json!({"ANTHROPIC_BASE_URL": url})
    );
}

/// The provider was deleted after it was picked.
#[tokio::test]
async fn a_pick_that_leads_nowhere_is_only_cleared() {
    let computer = Computer::before().await;
    computer.agent("claude_code", Value::Null).await;
    computer
        .bind("claude_code", 9, "anthropic_messages", None)
        .await;
    computer.upgrade().await;
    assert!(computer.list("claude_code").await.is_empty());
    assert_eq!(computer.env("claude_code").await, Value::Null);
}

/// An agent started with none of its variables when one of them wasn't text.
#[tokio::test]
async fn variables_that_were_never_read_stay_as_they_are() {
    let computer = Computer::before().await;
    computer
        .provider(1, "Relay", "anthropic_messages", RELAY, KEY)
        .await;
    let env = json!({"ANTHROPIC_BASE_URL": "https://other.example", "TIMEOUT": 5});
    computer.agent("claude_code", env.clone()).await;
    computer
        .bind("claude_code", 1, "anthropic_messages", None)
        .await;
    computer.upgrade().await;
    assert_eq!(computer.list("claude_code").await, ["claude_code@relay"]);
    assert_eq!(computer.env("claude_code").await, env);
}

// ── none was picked ─────────────────────────────────────────────────────────

/// What a terminal is set up with (by cc-switch, say) is the agent's own
/// settings; the copies v0.60.0 saved of it would hide the next change there.
#[tokio::test]
async fn what_the_terminal_has_too_stays_the_terminals() {
    let computer = Computer::before().await;
    let there = json!({
        "ANTHROPIC_BASE_URL": RELAY,
        "ANTHROPIC_AUTH_TOKEN": KEY,
        "ANTHROPIC_MODEL": "glm-5",
    });
    computer.write(".claude/settings.json", json!({"env": there}).to_string());
    let mut saved = there.clone();
    saved["HTTPS_PROXY"] = json!(PROXY);
    computer.agent("claude_code", saved).await;
    computer.conversation(1, "claude_code", "s1").await;

    computer.write(
        ".codex/config.toml",
        format!(
            "model = \"gpt-6\"\nmodel_provider = \"custom\"\n\n[model_providers.custom]\n\
             name = \"custom\"\nbase_url = \"{RELAY_V1}\"\nrequires_openai_auth = true\n"
        ),
    );
    computer.write(".codex/auth.json", json!({"OPENAI_API_KEY": KEY}).to_string());
    computer
        .agent(
            "codex",
            json!({"OPENAI_BASE_URL": RELAY_V1, "OPENAI_API_KEY": KEY, "OPENAI_MODEL": "gpt-6"}),
        )
        .await;
    let auth = computer.file(".codex/auth.json");
    computer.upgrade().await;

    // `sources::own` finds them; there is nothing to make.
    assert!(computer.list("claude_code").await.is_empty());
    assert!(computer.list("codex").await.is_empty());
    assert_eq!(
        computer.env("claude_code").await,
        json!({"HTTPS_PROXY": PROXY})
    );
    assert_eq!(computer.env("codex").await, Value::Null);
    assert_eq!(computer.file(".codex/auth.json"), auth);
    assert_eq!(computer.on(1).await, "");
    for kind in [AgentType::ClaudeCode, AgentType::Codex] {
        assert_eq!(
            computer.note(kind).await,
            pair("relay.example", "relay.example")
        );
    }
}

#[tokio::test]
async fn an_address_and_key_only_codeg_had_get_a_provider() {
    let computer = Computer::before().await;
    computer
        .agent(
            "claude_code",
            json!({
                "ANTHROPIC_BASE_URL": RELAY,
                "ANTHROPIC_AUTH_TOKEN": KEY,
                "ANTHROPIC_MODEL": "glm-5",
                "ANTHROPIC_SMALL_FAST_MODEL": "glm-5-air",
                "HTTPS_PROXY": PROXY,
            }),
        )
        .await;
    computer.conversation(1, "claude_code", "s1").await;
    computer.upgrade().await;

    let id = "claude_code@relay-example";
    assert_eq!(computer.list("claude_code").await, [id]);
    let provider = computer.provider_of(id).await;
    assert_eq!(provider.name, "relay.example");
    assert_eq!(provider.api_key, KEY);
    assert!(!provider.no_key);
    assert_eq!(
        serde_json::from_str::<Value>(&provider.endpoints_json).expect("JSON"),
        json!([{"protocol": "anthropic_messages", "baseUrl": RELAY}])
    );
    let source = computer.source(id).await;
    assert_eq!(
        source.model_provider_model.as_deref(),
        Some(r#"{"main":"glm-5"}"#)
    );
    assert_eq!(
        source_env(&source),
        json!({"ANTHROPIC_SMALL_FAST_MODEL": "glm-5-air"})
    );
    assert_eq!(
        computer.env("claude_code").await,
        json!({"HTTPS_PROXY": PROXY})
    );
    assert_eq!(computer.on(1).await, id);
    assert_eq!(
        computer.note(AgentType::ClaudeCode).await,
        pair("relay.example", "relay.example")
    );
}

#[tokio::test]
async fn the_provider_with_that_address_and_key_is_used() {
    let env = json!({"ANTHROPIC_BASE_URL": RELAY, "ANTHROPIC_AUTH_TOKEN": KEY});
    for (key, providers, id) in [
        (KEY, 1, "claude_code@mine"),
        ("sk-another", 2, "claude_code@relay-example"),
    ] {
        let computer = Computer::before().await;
        let url = format!("{RELAY}/");
        computer
            .provider(1, "Mine", "anthropic_messages", &url, key)
            .await;
        computer.agent("claude_code", env.clone()).await;
        computer.upgrade().await;
        assert_eq!(computer.list("claude_code").await, [id]);
        assert_eq!(computer.provider_of(id).await.api_key, KEY);
        let all = computer.texts("SELECT name FROM model_provider").await;
        assert_eq!(all.len(), providers);
    }
}

/// `(kind, variables, the provider's preset, name, address and key, what the
/// source keeps itself)`.
#[tokio::test]
async fn a_key_alone_is_one_of_the_vendors() {
    for (kind, env, (preset, name, url, key), kept) in [
        (
            "claude_code",
            json!({"ANTHROPIC_API_KEY": "sk-ant-0001"}),
            (
                Some("anthropic"),
                "Anthropic",
                "https://api.anthropic.com",
                "sk-ant-0001",
            ),
            json!({}),
        ),
        (
            "gemini",
            json!({"GEMINI_API_KEY": "AIza-0001"}),
            (
                Some("gemini"),
                "Google Gemini",
                "https://generativelanguage.googleapis.com",
                "AIza-0001",
            ),
            json!({}),
        ),
        // One on this computer that takes none.
        (
            "gemini",
            json!({"GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:8080"}),
            (None, "127.0.0.1:8080", "http://127.0.0.1:8080", ""),
            json!({}),
        ),
        // Sent as an API key: a source says so with an empty token.
        (
            "claude_code",
            json!({"ANTHROPIC_BASE_URL": RELAY, "ANTHROPIC_API_KEY": KEY}),
            (None, "relay.example", RELAY, KEY),
            json!({"ANTHROPIC_AUTH_TOKEN": ""}),
        ),
    ] {
        let computer = Computer::before().await;
        computer.agent(kind, env).await;
        computer.upgrade().await;
        let list = computer.list(kind).await;
        assert_eq!(list.len(), 1, "{kind}: {list:?}");
        let provider = computer.provider_of(&list[0]).await;
        assert_eq!(provider.preset_id.as_deref(), preset);
        assert_eq!((provider.name.as_str(), provider.api_key.as_str()), (name, key));
        assert_eq!(provider.no_key, key.is_empty());
        assert!(provider.endpoints_json.contains(url));
        assert_eq!(source_env(&computer.source(&list[0]).await), kept);
        assert_eq!(computer.env(kind).await, Value::Null);
    }
}

/// The ids added to Claude Code's model menu went with the gateway.
#[tokio::test]
async fn a_gateways_models_go_along() {
    let computer = Computer::before().await;
    let env = json!({"ANTHROPIC_BASE_URL": RELAY, "ANTHROPIC_AUTH_TOKEN": KEY});
    computer.agent("claude_code", env).await;
    computer
        .exec(format!(
            "INSERT INTO app_metadata (key, value, created_at, updated_at) VALUES \
             ('{}', '[\"glm-5\"]', {AT}, {AT})",
            picker::METADATA_KEY
        ))
        .await;
    computer.upgrade().await;
    let source = computer.source("claude_code@relay-example").await;
    assert_eq!(
        picker::provider_ids(source.model_provider_model.as_deref()),
        ["glm-5"]
    );
}

/// `(kind, the key's variable, what goes with it)`.
#[tokio::test]
async fn a_vendors_key_is_a_source_with_what_belongs_to_it() {
    for (kind, var, with_it) in [
        ("kiro", "KIRO_API_KEY", None),
        ("cursor", "CURSOR_API_KEY", None),
        (
            "grok",
            "XAI_API_KEY",
            Some(("GROK_XAI_API_BASE_URL", "https://x.example")),
        ),
        (
            "code_buddy",
            "CODEBUDDY_API_KEY",
            Some(("CODEBUDDY_INTERNET_ENVIRONMENT", "internal")),
        ),
        (
            "trae",
            "TRAECLI_PERSONAL_ACCESS_TOKEN",
            Some(("TRAECLI_HOST", "https://trae.example")),
        ),
    ] {
        let computer = Computer::before().await;
        let mut its = json!({var: "vendor-key-1234"});
        if let Some((name, value)) = with_it {
            its[name] = json!(value);
        }
        let mut saved = its.clone();
        saved["HTTPS_PROXY"] = json!(PROXY);
        computer.agent(kind, saved).await;
        computer.conversation(1, kind, "s1").await;
        computer.upgrade().await;

        let id = format!("{kind}@api-key");
        assert_eq!(computer.list(kind).await, std::slice::from_ref(&id));
        let source = computer.source(&id).await;
        assert_eq!(source.source_type, "login");
        assert_eq!(source.account_mode.as_deref(), Some("same_folder"));
        assert_eq!(source_env(&source), its);
        assert_eq!(computer.env(kind).await, json!({"HTTPS_PROXY": PROXY}));
        assert_eq!(computer.on(1).await, id);
        // The key itself is never shown.
        let kind = AgentType::from_wire(kind).expect("a kind");
        assert_eq!(computer.note(kind).await, pair("••••1234", "••••1234"));
    }
}

/// Codeg's own environment has the key, so every agent gets it anyway.
#[tokio::test]
async fn a_key_the_agent_inherits_is_not_kept_twice() {
    let mut computer = Computer::before().await;
    computer
        .vars
        .insert("KIRO_API_KEY".to_owned(), "vendor-key-1234".to_owned());
    computer
        .agent("kiro", json!({"KIRO_API_KEY": "vendor-key-1234"}))
        .await;
    computer.upgrade().await;
    assert!(computer.list("kiro").await.is_empty());
    assert_eq!(computer.env("kiro").await, Value::Null);
}

/// `(the address is inherited too, a provider without a key was picked, the
/// variables that stay, the list)`.
#[tokio::test]
async fn an_inherited_key_is_never_saved() {
    for (kind, protocol, (url_var, key_var)) in [
        (
            "claude_code",
            "anthropic_messages",
            ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"),
        ),
        (
            "gemini",
            "gemini",
            ("GOOGLE_GEMINI_BASE_URL", "GEMINI_API_KEY"),
        ),
    ] {
        let behind = format!("{kind}@local by hand");
        for (url_too, picked, env, list) in [
            (true, false, Value::Null, vec![]),
            (false, false, json!({url_var: RELAY}), vec![]),
            (false, true, json!({url_var: RELAY}), vec![kind, behind.as_str()]),
        ] {
            let mut computer = Computer::before().await;
            computer.vars.insert(key_var.to_owned(), KEY.to_owned());
            if url_too {
                computer.vars.insert(url_var.to_owned(), RELAY.to_owned());
            }
            computer.agent(kind, json!({url_var: RELAY})).await;
            if picked {
                computer.provider(1, "Local", protocol, RELAY, "").await;
                computer.bind(kind, 1, protocol, None).await;
            }
            computer.conversation(1, kind, "s1").await;
            computer.upgrade().await;

            let case = format!("{kind} {url_too} {picked}");
            assert_eq!(computer.list(kind).await, list, "{case}");
            assert_eq!(computer.env(kind).await, env, "{case}");
            assert_eq!(computer.on(1).await, "", "{case}");
            let saved = computer.state().await;
            assert!(!saved.iter().any(|row| row.contains(KEY)), "{case}");
        }
    }
}

/// Logins, clouds and the ways only one agent has.
#[tokio::test]
async fn everything_else_goes_on_as_it_was() {
    for (kind, env) in [
        ("claude_code", Value::Null),
        ("claude_code", json!({"HTTPS_PROXY": PROXY})),
        ("claude_code", json!({"CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat-1"})),
        (
            "claude_code",
            json!({
                "CLAUDE_CODE_USE_VERTEX": "1",
                "ANTHROPIC_VERTEX_PROJECT_ID": "project",
                "CLOUD_ML_REGION": "global",
            }),
        ),
        // Its login goes there.
        ("claude_code", json!({"ANTHROPIC_BASE_URL": RELAY})),
        ("codex", Value::Null),
        (
            "gemini",
            json!({"GOOGLE_GENAI_USE_VERTEXAI": "true", "GOOGLE_CLOUD_PROJECT": "project"}),
        ),
        ("open_code", json!({"OPENAI_API_KEY": "sk-1"})),
        ("open_claw", json!({"OPENCLAW_GATEWAY_TOKEN": "t"})),
        ("pi", json!({"ANTHROPIC_API_KEY": "sk-1"})),
        ("cursor", Value::Null),
    ] {
        let computer = Computer::before().await;
        computer.agent(kind, env.clone()).await;
        computer.conversation(1, kind, "s1").await;
        computer.upgrade().await;
        assert!(computer.list(kind).await.is_empty(), "{kind} {env}");
        assert_eq!(computer.env(kind).await, env, "{kind}");
        assert_eq!(computer.on(1).await, "", "{kind} {env}");
        assert!(computer.backups().is_empty(), "{kind} {env}");
        let kind = AgentType::from_wire(kind).expect("a kind");
        assert_eq!(computer.note(kind).await, None, "{kind:?} {env}");
    }
}

// ── Codex and its files ─────────────────────────────────────────────────────

const LOGIN: &str = r#"{"access_token": "at", "refresh_token": "rt"}"#;

fn codex_config(id: &str, url: &str) -> String {
    format!(
        "model = \"gpt-6\"\nmodel_provider = \"{id}\"\n\n[model_providers.{id}]\n\
         name = \"Relay\"\nbase_url = \"{url}\"\nwire_api = \"responses\"\n\
         requires_openai_auth = true\n"
    )
}

/// Codex bound to a provider, the way v0.60.0 set it up on a computer that was
/// signed in to ChatGPT: the provider's key is in `auth.json` beside the login.
async fn codex_with_a_login_and_a_key() -> Computer {
    let computer = Computer::before().await;
    computer
        .provider(1, "Relay", "openai_responses", RELAY_V1, KEY)
        .await;
    computer
        .agent(
            "codex",
            json!({"OPENAI_BASE_URL": RELAY_V1, "OPENAI_API_KEY": KEY, "HTTPS_PROXY": PROXY}),
        )
        .await;
    computer.bind("codex", 1, "openai_responses", Some("gpt-6")).await;
    computer.conversation(1, "codex", "s1").await;
    computer.write(".codex/config.toml", codex_config("codeg", RELAY_V1));
    computer.write(
        ".codex/auth.json",
        format!(r#"{{"auth_mode": "chatgpt", "OPENAI_API_KEY": "{KEY}", "tokens": {LOGIN}}}"#),
    );
    computer
}

/// What [`codex_with_a_login_and_a_key`] is afterwards.
async fn assert_codex_converted(computer: &Computer) {
    assert_eq!(computer.list("codex").await, ["codex@relay"]);
    assert_eq!(computer.env("codex").await, json!({"HTTPS_PROXY": PROXY}));
    // It began on whatever `codeg` was then.
    assert_eq!(computer.on(1).await, "");
    let config: toml::Table = computer.file(".codex/config.toml").parse().expect("TOML");
    let entry = &config["model_providers"]["codeg"];
    assert_eq!(config["model_provider"].as_str(), Some("codeg"));
    assert_eq!(entry["experimental_bearer_token"].as_str(), Some(KEY));
    assert_eq!(entry["base_url"].as_str(), Some(RELAY_V1));
    let auth: Value = serde_json::from_str(&computer.file(".codex/auth.json")).expect("JSON");
    let login: Value = serde_json::from_str(LOGIN).expect("JSON");
    assert_eq!(auth, json!({"auth_mode": "chatgpt", "tokens": login}));
}

#[tokio::test]
async fn a_providers_key_beside_a_codex_login_goes_to_config_toml() {
    let computer = codex_with_a_login_and_a_key().await;
    let files = [".codex/config.toml", ".codex/auth.json"].map(|file| computer.file(file));
    computer.upgrade().await;
    assert_codex_converted(&computer).await;
    assert_eq!(computer.note(AgentType::Codex).await, pair("Relay", "Relay"));

    let kept = computer.backups();
    let names: Vec<&str> = kept
        .keys()
        .filter_map(|path| path.file_name()?.to_str())
        .collect();
    assert_eq!(names, ["codex-auth.json", "codex-config.toml", "codex.json"]);
    for file in files {
        assert!(kept.values().any(|text| *text == file), "{file}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [".codex/config.toml", ".codex/auth.json"] {
            let there = fs::metadata(computer.home().join(file)).expect("there");
            assert_eq!(there.permissions().mode() & 0o777, 0o600, "{file}");
        }
    }
}

/// Broken off after the files, before the rows: the next start comes to the
/// same, and what the first one kept is still there.
#[tokio::test]
async fn a_codex_conversion_broken_off_after_its_files_is_finished() {
    let computer = codex_with_a_login_and_a_key().await;
    let config = computer.file(".codex/config.toml");
    migrate(&computer.db).await;
    let conn = &computer.db.conn;
    let row = agent_setting_service::get_by_agent_type(conn, AgentType::Codex)
        .await
        .expect("read")
        .expect("there");
    let saved = Saved::read(conn, AgentType::Codex, row).await.expect("read");
    let files = Terminal::read(AgentType::Codex, &saved.env, &computer.host())
        .codex
        .expect("Codex's files");
    let mut backup = Backup::in_dir(&computer.data());
    move_codex_key(conn, &files, &saved, &mut backup)
        .await
        .expect("moved");
    assert!(computer.list("codex").await.is_empty());
    let first = computer.backups();
    assert_eq!(first.len(), 2);
    assert!(first.values().any(|text| *text == config));

    assert!(computer.convert().await);
    assert_codex_converted(&computer).await;
    let kept = computer.backups();
    for (path, text) in &first {
        assert_eq!(kept.get(path), Some(text), "{}", path.display());
    }
    // The second only had the rows to keep.
    assert_eq!(kept.len(), 3);

    let whole = codex_with_a_login_and_a_key().await;
    whole.upgrade().await;
    assert_eq!(computer.state().await, whole.state().await);
}

/// The same between the two files.
#[tokio::test]
async fn a_key_that_was_only_half_moved_is_moved() {
    let computer = codex_with_a_login_and_a_key().await;
    let home = computer.home().join(".codex");
    let bound = Endpoint {
        protocol: crate::models::model_provider::ProviderProtocol::OpenaiResponses,
        base_url: RELAY_V1.to_owned(),
        key: KEY.to_owned(),
        as_api_key: false,
    };
    let provider = codex::Files::read(&home)
        .key_to_move(&[bound])
        .expect("a key to move");
    write_own_provider(&home, provider).await.expect("written");
    computer.upgrade().await;
    assert_codex_converted(&computer).await;
}

/// Set up with something else in a terminal since: that is what Codex ran on,
/// and neither file is touched.
#[tokio::test]
async fn a_provider_codex_was_led_away_from_waits_behind_its_own_settings() {
    let computer = codex_with_a_login_and_a_key().await;
    let config = codex_config("custom", "https://elsewhere.example/v1");
    computer.write(".codex/config.toml", &config);
    let auth = json!({"OPENAI_API_KEY": "sk-elsewhere"}).to_string();
    computer.write(".codex/auth.json", &auth);
    computer.upgrade().await;
    assert_eq!(
        computer.list("codex").await,
        ["codex", "codex@relay by hand"]
    );
    assert_eq!(computer.file(".codex/config.toml"), config);
    assert_eq!(computer.file(".codex/auth.json"), auth);
}

/// A key alone in `auth.json` is in nobody's way.
#[tokio::test]
async fn a_codex_key_without_a_login_stays_in_auth_json() {
    let computer = codex_with_a_login_and_a_key().await;
    let auth = json!({"OPENAI_API_KEY": KEY}).to_string();
    computer.write(".codex/auth.json", &auth);
    let config = computer.file(".codex/config.toml");
    computer.upgrade().await;
    assert_eq!(computer.list("codex").await, ["codex@relay"]);
    assert_eq!(computer.file(".codex/config.toml"), config);
    assert_eq!(computer.file(".codex/auth.json"), auth);
}

/// The variable `config.toml` names for the key is no copy of anything.
#[tokio::test]
async fn a_key_codex_reads_from_a_variable_stays_there() {
    let computer = Computer::before().await;
    computer.write(
        ".codex/config.toml",
        format!(
            "model_provider = \"custom\"\n\n[model_providers.custom]\nname = \"custom\"\n\
             base_url = \"{RELAY_V1}\"\nenv_key = \"OPENAI_API_KEY\"\n"
        ),
    );
    let env = json!({"OPENAI_API_KEY": KEY});
    computer.agent("codex", env.clone()).await;
    computer.upgrade().await;
    assert!(computer.list("codex").await.is_empty());
    assert_eq!(computer.env("codex").await, env);
}

/// Codex keeps a conversation on the provider it began with. Only one on the
/// provider the settings name now is known to go on with them.
#[tokio::test]
async fn codex_conversations_are_told_by_the_provider_in_their_files() {
    let computer = Computer::before().await;
    computer.write(".codex/config.toml", codex_config("custom", RELAY_V1));
    computer.agent("codex", Value::Null).await;
    let threads = [
        ("0199a000-0000-7000-8000-000000000001", Some("custom")),
        ("0199a000-0000-7000-8000-000000000002", Some("openai")),
        ("0199a000-0000-7000-8000-000000000003", Some(CODEG_PROVIDER)),
        ("0199a000-0000-7000-8000-000000000004", None),
    ];
    for (id, (thread, provider)) in (1..).zip(threads) {
        computer.conversation(id, "codex", thread).await;
        if let Some(provider) = provider {
            let head = json!({
                "timestamp": "2026-12-01T10:00:00Z",
                "type": "session_meta",
                "payload": {"id": thread, "cwd": "/work/repo", "model_provider": provider},
            });
            computer.write(
                &format!(".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{thread}.jsonl"),
                format!("{head}\n"),
            );
        }
    }
    computer.upgrade().await;
    for (id, source) in [(1, "codex"), (2, ""), (3, ""), (4, "")] {
        assert_eq!(computer.on(id).await, source, "{id}");
    }

    // `codeg` was every provider ever picked.
    computer.write(".codex/config.toml", codex_config(CODEG_PROVIDER, RELAY_V1));
    assert!(computer.convert().await);
    assert_eq!(computer.on(3).await, "");
}

/// Where a conversation's source leads now is what it last ran on. A Codex
/// conversation without a source gets nothing: it can't be told.
#[tokio::test]
async fn conversations_remember_where_their_source_leads() {
    let computer = Computer::before().await;
    let kinds = ["claude_code", "claude_code", "claude_code", "codex", "codex"];
    for (id, kind) in (1..).zip(kinds) {
        computer.conversation(id, kind, &format!("s{id}")).await;
    }
    migrate(&computer.db).await;
    for (id, source) in [(2, "claude_code@relay"), (5, "codex")] {
        computer
            .exec(format!(
                "UPDATE conversation SET agent_instance = '{source}' WHERE id = {id}"
            ))
            .await;
    }
    let conn = &computer.db.conn;
    let known = LastRoute {
        base_url: Some(RELAY.to_owned()),
        ..LastRoute::default()
    };
    keep_route(conn, &[3], &known).await.expect("kept");

    let id = |id: &str| id.parse::<AgentInstanceId>().expect("an id");
    let open = without_route(conn).await.expect("read");
    assert_eq!(
        open,
        BTreeMap::from([
            (id("claude_code"), vec![1]),
            (id("claude_code@relay"), vec![2]),
            (id("codex"), vec![5]),
        ])
    );
    keep_route(conn, &open[&id("codex")], &known)
        .await
        .expect("kept");
    let row = conversation_source_service::get(conn, 5)
        .await
        .expect("read")
        .expect("there");
    assert_eq!(conversation_source_service::last_route_of(&row), Some(known));
    let open = without_route(conn).await.expect("read");
    assert!(!open.contains_key(&id("codex")));
}

// ── breaking off ────────────────────────────────────────────────────────────

/// One agent that can't be converted keeps what it had, holds up no other, and
/// is converted once it can be.
#[tokio::test]
async fn an_agent_that_fails_is_converted_at_a_later_start() {
    let computer = Computer::before().await;
    let url = "https://relay.example/gemini";
    computer
        .agent(
            "gemini",
            json!({"GOOGLE_GEMINI_BASE_URL": url, "GEMINI_API_KEY": KEY}),
        )
        .await;
    computer
        .agent(
            "claude_code",
            json!({"ANTHROPIC_BASE_URL": RELAY, "ANTHROPIC_AUTH_TOKEN": KEY}),
        )
        .await;
    computer.conversation(1, "gemini", "s1").await;
    migrate(&computer.db).await;
    computer
        .exec(
            "CREATE TRIGGER broken BEFORE INSERT ON agent_instance \
             WHEN NEW.agent_type = 'gemini' BEGIN SELECT RAISE(ABORT, 'disk full'); END",
        )
        .await;

    let kept = "SELECT env_json FROM agent_setting WHERE agent_type = '\"gemini\"'";
    let before = computer.texts(kept).await;
    for _ in 0..2 {
        assert!(!computer.convert().await);
        assert_eq!(
            computer.list("claude_code").await,
            ["claude_code@relay-example"]
        );
        assert!(computer.list("gemini").await.is_empty());
        assert_eq!(computer.texts(kept).await, before);
        // Its provider went back with the rest.
        let providers = computer.texts("SELECT name FROM model_provider").await;
        assert_eq!(providers.len(), 1);
        assert_eq!(computer.on(1).await, "");
    }

    computer.exec("DROP TRIGGER broken").await;
    assert!(computer.convert().await);
    assert_eq!(computer.list("gemini").await, ["gemini@relay-example"]);
    assert_eq!(computer.env("gemini").await, Value::Null);
    assert_eq!(computer.on(1).await, "gemini@relay-example");
    // A start that failed the same way left no copy of its own.
    assert_eq!(computer.backups().len(), 2);
}

/// Neither the rows nor Codex's files, and no word that an agent is done: the
/// row goes on naming its provider, by which the resolver knows.
#[tokio::test]
async fn nothing_changes_without_a_backup() {
    let computer = codex_with_a_login_and_a_key().await;
    let url = "https://relay.example/gemini";
    computer.provider(2, "Google", "gemini", url, KEY).await;
    computer.agent("gemini", Value::Null).await;
    computer.bind("gemini", 2, "gemini", None).await;
    migrate(&computer.db).await;
    let before = computer.state().await;
    fs::create_dir_all(computer.data()).expect("make it");
    let in_the_way = computer.data().join(BACKUPS_DIR);
    fs::write(&in_the_way, "").expect("write");
    let done = format!("SELECT value FROM app_metadata WHERE key = '{AGENTS_DONE_KEY}'");
    for _ in 0..2 {
        assert!(!computer.convert().await);
        assert_eq!(computer.state().await, before);
        assert!(computer.texts(&done).await.is_empty());
    }

    fs::remove_file(in_the_way).expect("remove");
    assert!(computer.convert().await);
    assert_codex_converted(&computer).await;
    assert_eq!(computer.list("gemini").await, ["gemini@google"]);
    assert_eq!(computer.env("gemini").await, Value::Null);
}

/// Codex's files wait while they can't be written. The rows don't: the
/// provider picked is the first source at once, and by that one a later start
/// knows the key.
#[tokio::test]
async fn codex_files_that_could_not_be_changed_are_at_a_later_start() {
    let computer = codex_with_a_login_and_a_key().await;
    let files = || [".codex/config.toml", ".codex/auth.json"].map(|file| computer.file(file));
    let before = files();
    let in_the_way = computer.home().join(".codex").join(JOURNAL_FILE);
    fs::write(&in_the_way, "{").expect("write");
    migrate(&computer.db).await;
    for _ in 0..2 {
        assert!(!computer.convert().await);
        assert_eq!(computer.list("codex").await, ["codex@relay"]);
        assert_eq!(computer.env("codex").await, json!({"HTTPS_PROXY": PROXY}));
        assert_eq!(files(), before);
    }

    fs::remove_file(in_the_way).expect("remove");
    assert!(computer.convert().await);
    assert_codex_converted(&computer).await;
}

/// The folder of a source this database doesn't know (it is an older one that
/// was restored) may hold a login: no new source gets it.
#[tokio::test]
async fn a_folder_left_from_before_is_not_taken_over() {
    let computer = Computer::before().await;
    let url = "https://relay.example/gemini";
    computer.provider(1, "Relay", "gemini", url, KEY).await;
    computer.agent("gemini", Value::Null).await;
    computer.bind("gemini", 1, "gemini", None).await;
    computer
        .agent("kiro", json!({"KIRO_API_KEY": "vendor-key-1234"}))
        .await;
    // Its login goes there, so the provider only waits behind it.
    computer
        .provider(2, "Local", "anthropic_messages", "http://127.0.0.1:4000", "")
        .await;
    computer.agent("claude_code", Value::Null).await;
    computer
        .bind("claude_code", 2, "anthropic_messages", None)
        .await;
    let left = ["gemini@relay", "kiro@api-key", "claude_code@local"].map(|id| {
        let id: AgentInstanceId = id.parse().expect("an id");
        managed_home_dir(&computer.data(), &id).join("login.json")
    });
    for file in &left {
        fs::create_dir_all(file.parent().expect("a directory")).expect("make it");
        fs::write(file, "a login").expect("write");
    }
    computer.upgrade().await;

    assert_eq!(computer.list("gemini").await, ["gemini@relay-2"]);
    assert_eq!(computer.list("kiro").await, ["kiro@api-key-2"]);
    assert_eq!(
        computer.list("claude_code").await,
        ["claude_code", "claude_code@local-2 by hand"]
    );
    for file in &left {
        assert_eq!(fs::read_to_string(file).expect("still there"), "a login");
    }
}

/// Judged again, an agent that is converted could come out differently: the
/// address in Gemini's settings counted for nothing beside the provider, and
/// would count without it.
#[tokio::test]
async fn an_agent_that_is_converted_is_not_judged_again() {
    let computer = Computer::before().await;
    let url = "https://relay.example/gemini";
    computer.provider(1, "Relay", "gemini", url, KEY).await;
    computer.agent("gemini", Value::Null).await;
    computer.bind("gemini", 1, "gemini", None).await;
    let left_over = json!({"env": {
        "GOOGLE_GEMINI_BASE_URL": "https://other.example",
        "GEMINI_API_KEY": "sk-other",
    }});
    computer.write(".gemini/settings.json", left_over.to_string());
    computer.upgrade().await;
    assert_eq!(computer.list("gemini").await, ["gemini@relay"]);

    let markers =
        "SELECT key || '=' || value FROM app_metadata WHERE key LIKE 'source_conversion%'";
    assert_eq!(
        computer.texts(markers).await,
        [format!(r#"{AGENTS_DONE_KEY}=["gemini"]"#)]
    );
    finish(&computer.db.conn).await.expect("recorded");
    assert_eq!(computer.texts(markers).await, [format!("{DONE_KEY}=done")]);
}

// ── the accounts of the versions between ────────────────────────────────────

/// An account in the agent's own folder with an address and a key was a
/// provider in all but name; it keeps its id, and its conversations.
#[tokio::test]
async fn an_account_with_an_address_and_a_key_becomes_a_providers_source() {
    let computer = Computer::before_migration(SOURCES).await;
    computer.agent("claude_code", Value::Null).await;
    let env = json!({
        "ANTHROPIC_BASE_URL": RELAY,
        "ANTHROPIC_AUTH_TOKEN": KEY,
        "HTTPS_PROXY": PROXY,
    });
    computer
        .exec(format!(
            "INSERT INTO agent_instance (id, agent_type, slug, name, account_mode, env_json, \
             created_at, updated_at) VALUES \
             ('claude_code@gw', 'claude_code', 'gw', 'GW', 'preset', '{env}', {AT}, {AT}), \
             ('claude_code@plain', 'claude_code', 'plain', '', 'preset', NULL, {AT}, {AT}), \
             ('claude_code@work', 'claude_code', 'work', '', 'separate_folder', '{env}', \
              {AT}, {AT})"
        ))
        .await;
    computer.conversation(1, "claude_code", "s1").await;
    computer
        .exec("UPDATE conversation SET agent_instance = 'claude_code@gw'")
        .await;
    computer.upgrade().await;

    let source = computer.source("claude_code@gw").await;
    assert_eq!(source.source_type, "provider");
    assert_eq!(source.name, "GW");
    assert_eq!(source.model_provider_protocol.as_deref(), Some("anthropic_messages"));
    assert_eq!(source_env(&source), json!({"HTTPS_PROXY": PROXY}));
    assert_eq!(computer.provider_of("claude_code@gw").await.api_key, KEY);
    assert_eq!(computer.on(1).await, "claude_code@gw");
    for id in ["claude_code@plain", "claude_code@work"] {
        assert_eq!(computer.source(id).await.source_type, "login", "{id}");
    }
}

/// What named the agent's default account goes on with the provider that one
/// ran on.
#[tokio::test]
async fn what_was_fixed_to_the_default_account_follows_it() {
    let computer = Computer::before_migration(SOURCES).await;
    computer
        .provider(1, "Relay", "anthropic_messages", RELAY, KEY)
        .await;
    computer.agent("claude_code", Value::Null).await;
    computer
        .bind("claude_code", 1, "anthropic_messages", None)
        .await;
    computer
        .exec(format!(
            "INSERT INTO agent_instance (id, agent_type, slug, name, account_mode, \
             backup_order, created_at, updated_at) VALUES \
             ('claude_code@work', 'claude_code', 'work', '', 'separate_folder', 1, {AT}, {AT})"
        ))
        .await;
    computer
        .exec(format!(
            "INSERT INTO automation (id, name, enabled, trigger_kind, timezone, agent_type, \
             isolation, is_remote_branch, config, unseen_failures, created_at, updated_at) \
             VALUES (1, 'a', 1, 'manual', 'UTC', 'claude_code', 'shared_in_root', 0, '{{}}', 0, \
             {AT}, {AT})"
        ))
        .await;
    computer.conversation(1, "claude_code", "s1").await;
    migrate(&computer.db).await;
    computer
        .exec(
            r#"UPDATE folder SET source_limits_json =
               '{"claude_code":["claude_code@work","claude_code"],"codex":["codex"]}'"#,
        )
        .await;
    computer.upgrade().await;

    assert_eq!(
        computer.list("claude_code").await,
        ["claude_code@relay", "claude_code@work", "claude_code by hand"]
    );
    assert_eq!(
        computer.texts("SELECT agent_instance FROM automation").await,
        ["claude_code@relay"]
    );
    assert_eq!(computer.on(1).await, "claude_code@relay");
    let limits = computer
        .texts("SELECT source_limits_json FROM folder")
        .await
        .remove(0);
    assert_eq!(
        serde_json::from_str::<Value>(&limits).expect("JSON"),
        json!({"claude_code": ["claude_code@work", "claude_code@relay"], "codex": ["codex"]})
    );
}

/// A personal agent resumes its open session on the source noted with it. An
/// ended one, one with a source of its own and Codex's stay as they are.
#[tokio::test]
async fn a_personal_agents_open_session_goes_on_with_its_conversation() {
    let computer = codex_with_a_login_and_a_key().await;
    let url = "https://relay.example/gemini";
    computer.provider(2, "Google", "gemini", url, KEY).await;
    computer.agent("gemini", Value::Null).await;
    computer.bind("gemini", 2, "gemini", None).await;
    for id in 2..=4 {
        computer.conversation(id, "gemini", &format!("s{id}")).await;
    }
    for (id, kind, ended) in [
        (1, "codex", "NULL"),
        (2, "gemini", "NULL"),
        (3, "gemini", AT),
        (4, "gemini", "NULL"),
    ] {
        computer
            .exec(format!(
                "INSERT INTO personal_agent_segment (id, seq, agent_type, agent_options, \
                 conversation_id, start_reason, started_at, ended_at) VALUES \
                 ({id}, {id}, '{kind}', '{{}}', {id}, 'first', {AT}, {ended})"
            ))
            .await;
    }
    migrate(&computer.db).await;
    computer
        .exec("UPDATE personal_agent_segment SET agent_instance = 'gemini@work' WHERE id = 4")
        .await;
    computer.upgrade().await;

    assert_eq!(computer.on(2).await, "gemini@google");
    assert_eq!(
        computer
            .texts("SELECT agent_instance FROM personal_agent_segment ORDER BY id")
            .await,
        ["", "gemini@google", "", "gemini@work"]
    );
}

/// The provider had an account already, with a copy of one of the
/// conversations: each source has one of a session at most.
#[tokio::test]
async fn a_conversation_its_new_source_has_already_stays_where_it_is() {
    let computer = Computer::before_migration(SOURCES).await;
    computer
        .provider(1, "Relay", "anthropic_messages", RELAY, KEY)
        .await;
    computer.agent("claude_code", Value::Null).await;
    computer
        .bind("claude_code", 1, "anthropic_messages", None)
        .await;
    computer
        .exec(format!(
            "INSERT INTO agent_instance (id, agent_type, slug, name, account_mode, \
             model_provider_id, created_at, updated_at) VALUES \
             ('claude_code@gw', 'claude_code', 'gw', '', 'preset', 1, {AT}, {AT})"
        ))
        .await;
    computer.conversation(1, "claude_code", "s1").await;
    computer
        .exec("UPDATE conversation SET agent_instance = 'claude_code@gw'")
        .await;
    computer.conversation(2, "claude_code", "s1").await;
    computer.conversation(3, "claude_code", "s2").await;
    computer.upgrade().await;

    assert_eq!(
        computer.list("claude_code").await,
        ["claude_code@gw", "claude_code by hand"]
    );
    for (id, source) in [(1, "claude_code@gw"), (2, ""), (3, "claude_code@gw")] {
        assert_eq!(computer.on(id).await, source, "{id}");
    }
}

// ── a config sync, the note ─────────────────────────────────────────────────

/// Another computer's settings, laid over a database that has sources: the new
/// one comes first, what is here stays as the user has it, and nothing is said
/// or moved.
#[tokio::test]
async fn an_import_adds_its_provider_and_leaves_what_is_here() {
    let computer = Computer {
        dir: tempfile::tempdir().expect("a directory"),
        db: fresh_in_memory_db().await,
        vars: Env::new(),
    };
    let conn = &computer.db.conn;
    computer
        .provider(1, "Relay", "anthropic_messages", RELAY, KEY)
        .await;
    computer
        .provider(2, "Other", "anthropic_messages", "https://other.example", KEY)
        .await;
    computer.agent("claude_code", Value::Null).await;
    computer.conversation(1, "claude_code", "s1").await;
    let here = NewInstance {
        auto_use: false,
        ..NewInstance::provider(
            AgentType::ClaudeCode,
            "here",
            ProviderBindingColumns {
                provider_id: Some(1),
                protocol: Some("anthropic_messages".to_owned()),
                model: None,
            },
        )
    };
    agent_instance_service::create_in(conn, here)
        .await
        .expect("a source");

    for (provider, list) in [
        (2, vec!["claude_code@other", "claude_code@here by hand"]),
        // There already.
        (1, vec!["claude_code@other", "claude_code@here by hand"]),
        (2, vec!["claude_code@other", "claude_code@here by hand"]),
    ] {
        computer
            .bind("claude_code", provider, "anthropic_messages", None)
            .await;
        let tx = begin_write(conn).await.expect("a transaction");
        carry_imported(&tx, &computer.data(), &[AgentType::ClaudeCode, AgentType::Codex])
            .await
            .expect("carried");
        tx.commit().await.expect("commit");
        assert_eq!(computer.list("claude_code").await, list, "{provider}");
        assert_eq!(computer.env("claude_code").await, Value::Null);
    }
    assert_eq!(computer.on(1).await, "");
    assert_eq!(computer.note(AgentType::ClaudeCode).await, None);
}

#[tokio::test]
async fn a_note_is_gone_once_it_was_read() {
    let computer = Computer::before().await;
    let env = json!({"ANTHROPIC_BASE_URL": RELAY, "ANTHROPIC_AUTH_TOKEN": KEY});
    computer.agent("claude_code", env).await;
    computer
        .agent("gemini", json!({"GEMINI_API_KEY": "AIza-0001"}))
        .await;
    computer.upgrade().await;
    assert_eq!(
        computer.note(AgentType::Gemini).await,
        pair("generativelanguage.googleapis.com", "Google Gemini")
    );
    source_upgrade_note_seen(&computer.db, AgentType::Gemini)
        .await
        .expect("seen");
    assert_eq!(computer.note(AgentType::Gemini).await, None);
    assert!(computer.note(AgentType::ClaudeCode).await.is_some());
}
