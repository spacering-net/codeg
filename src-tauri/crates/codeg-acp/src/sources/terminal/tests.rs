use std::collections::HashMap;

use codeg_protocol::agent::{AccountMode, KindSources};

use super::own::tests::{add_provider, claude_on, db_with, Home};
use super::*;
use crate::acp::codex_catalog_commit::tests::Env as CodexEnv;
use crate::acp::codex_source_catalog::tests::provider_source;
use crate::app_error::AppErrorCode;
use crate::commands::acp::count_resolutions;
use crate::commands::model_provider::{
    update_model_provider_core, ModelProviderUpdateInput, UpdateModelProviderResult,
};
use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::ProviderBindingColumns;
use crate::db::service::model_provider_service::{create_single, ProviderFields};
use crate::db::test_helpers::fresh_in_memory_db;
use crate::models::model_provider::ProviderEndpoint;

const CLAUDE: AgentType = AgentType::ClaudeCode;

/// A computer whose terminal runs one CLI out of `home`.
struct Desk {
    home: Home,
    db: AppDatabase,
    kind: AgentType,
}

impl Desk {
    /// `var` names the CLI's folder.
    async fn new(kind: AgentType, var: &str, files: &[(&str, &str)]) -> Self {
        let home = Home::with(files);
        let db = db_with(kind, &[(var, home.text().as_str())]).await;
        agent_instance_service::put_own(&db.conn, kind, true)
            .await
            .unwrap();
        Self { home, db, kind }
    }

    async fn claude(files: &[(&str, &str)]) -> Self {
        Self::new(CLAUDE, "CLAUDE_CONFIG_DIR", files).await
    }

    fn data(&self) -> PathBuf {
        self.home.path("data")
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.home.path(name)).unwrap()
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_str(&self.file(name)).unwrap()
    }

    fn named(&self, name: &str) -> String {
        self.home.path(name).display().to_string()
    }

    /// The login in the CLI's own folder, or one beside it.
    async fn add_login(&self, slug: &str, account_mode: AccountMode) -> AgentInstanceId {
        let new = NewInstance {
            account_mode,
            ..NewInstance::login(self.kind, slug)
        };
        let made = agent_instance_service::create(&self.db.conn, new).await;
        made.unwrap().id
    }

    async fn press(
        &self,
        id: &AgentInstanceId,
        confirm: bool,
    ) -> Result<TerminalChange, AppCommandError> {
        use_in_terminal(&self.db, &self.data(), &EventEmitter::Noop, id, confirm).await
    }

    async fn listed(&self) -> KindSources {
        let data = self.data();
        let all = list::kind_sources(&self.db, &data, Some(self.kind)).await;
        all.unwrap().remove(0)
    }

    /// The listed sources: whether a terminal uses it, whether it can.
    async fn rows(&self) -> Vec<(String, bool, bool)> {
        let sources = self.listed().await.sources.into_iter();
        sources
            .map(|one| (one.id.to_string(), one.in_terminal, one.can_use_in_terminal))
            .collect()
    }

    async fn edit(&self, id: &AgentInstanceId, edit: ModelProviderUpdateInput) -> Edited {
        let row = agent_instance_service::get_row(&self.db.conn, id).await;
        let input = ModelProviderUpdateInput {
            id: row.unwrap().unwrap().model_provider_id.unwrap(),
            ..edit
        };
        let done =
            update_model_provider_core(&self.db, &self.data(), input, &EventEmitter::Noop).await;
        let UpdateModelProviderResult {
            updated_in_terminal,
            terminal_warnings,
            ..
        } = done.unwrap();
        (updated_in_terminal, terminal_warnings)
    }

    /// The copies that were kept, by the name of the file.
    fn copies(&self) -> Vec<(String, String)> {
        let Ok(changes) = std::fs::read_dir(self.data().join(COPIES_DIR)) else {
            return Vec::new();
        };
        changes
            .flat_map(|change| std::fs::read_dir(change.unwrap().path()).unwrap())
            .map(|file| {
                let file = file.unwrap();
                let text = std::fs::read_to_string(file.path()).unwrap();
                (file.file_name().to_string_lossy().into_owned(), text)
            })
            .collect()
    }
}

type Edited = (Vec<AgentType>, Vec<String>);

fn is(error: &AppCommandError, code: AppErrorCode) -> bool {
    std::mem::discriminant(&error.code) == std::mem::discriminant(&code)
}

fn row(id: &str, in_terminal: bool, can: bool) -> (String, bool, bool) {
    (id.to_owned(), in_terminal, can)
}

fn new_key(key: &str) -> ModelProviderUpdateInput {
    ModelProviderUpdateInput {
        api_key: Some(key.to_owned()),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// Claude Code, from the button to the list
// ---------------------------------------------------------------------------

const USED_BEFORE: &str = r#"{
  "permissions": {"allow": ["Read"]},
  "apiKeyHelper": "/bin/key",
  "model": "glm-5.2",
  "env": {
    "HTTP_PROXY": "http://proxy.example",
    "ANTHROPIC_BASE_URL": "https://old.example",
    "ANTHROPIC_API_KEY": "sk-old-12345678",
    "ANTHROPIC_DEFAULT_OPUS_MODEL": "glm-5.2"
  }
}"#;

#[tokio::test]
async fn a_look_changes_nothing_and_a_press_makes_them_one() {
    let desk = Desk::claude(&[("settings.json", USED_BEFORE)]).await;
    let one = add_provider(&desk.db, "one", "sk-one-11111111").await;
    let two = add_provider(&desk.db, "two", "sk-two-22222222").await;
    let own = row("claude_code", true, false);
    let free = |id: &str| row(id, false, true);
    let before = [own, free("claude_code@one"), free("claude_code@two")];
    assert_eq!(desk.rows().await, before);

    let settings = desk.named("settings.json");
    let looked = desk.press(&one, false).await.unwrap();
    let from = UsedNow {
        account: None,
        host: Some("old.example".into()),
        key_hint: Some("5678".into()),
    };
    let expected = TerminalChange {
        from: Some(from),
        to: "one".into(),
        files: vec![settings.clone()],
        done: false,
    };
    assert_eq!(looked, expected);
    assert_eq!(desk.file("settings.json"), USED_BEFORE);
    assert!(desk.copies().is_empty());
    assert_eq!(desk.rows().await, before);

    let done = desk.press(&one, true).await.unwrap();
    assert_eq!(done, TerminalChange { done: true, ..expected });
    let now = desk.json("settings.json");
    let env = |name: &str| now["env"][name].as_str().unwrap_or_default().to_owned();
    assert_eq!(env("ANTHROPIC_BASE_URL"), "https://api.deepseek.com/anthropic");
    assert_eq!(env("ANTHROPIC_AUTH_TOKEN"), "sk-one-11111111");
    // What would be sent along, or asked for there.
    assert_eq!(env("ANTHROPIC_API_KEY"), "");
    assert_eq!(env("ANTHROPIC_DEFAULT_OPUS_MODEL"), "");
    assert!(now.get("apiKeyHelper").is_none() && now.get("model").is_none());
    // The rest is the user's.
    assert_eq!(env("HTTP_PROXY"), "http://proxy.example");
    assert_eq!(now["permissions"], json!({ "allow": ["Read"] }));
    let kept = ("settings.json".to_owned(), USED_BEFORE.to_owned());
    assert_eq!(desk.copies(), [kept]);

    // The two are one row, and there is nothing left to press on it.
    let list = desk.listed().await;
    assert_eq!(list.own_as, Some(one.clone()));
    let on_one = [row("claude_code@one", true, false), free("claude_code@two")];
    assert_eq!(desk.rows().await, on_one);
    assert!(desk.press(&one, true).await.unwrap().files.is_empty());
    assert_eq!(desk.copies().len(), 1);

    // It is changed back by a press on the other one.
    assert_eq!(desk.press(&two, true).await.unwrap().files, [settings]);
    let on_two = [free("claude_code@one"), row("claude_code@two", true, false)];
    assert_eq!(desk.rows().await, on_two);
    desk.press(&one, true).await.unwrap();
    assert_eq!(desk.rows().await, on_one);
}

#[cfg(unix)]
#[tokio::test]
async fn a_copy_and_a_new_file_are_for_the_owner_alone() {
    use std::os::unix::fs::PermissionsExt;

    let desk = Desk::claude(&[("settings.json", USED_BEFORE)]).await;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let settings = desk.home.path("settings.json");
    std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o640)).unwrap();
    let one = add_provider(&desk.db, "one", "sk-one-11111111").await;
    desk.press(&one, true).await.unwrap();
    // One that is there keeps what the user gave it.
    assert_eq!(mode(&settings), 0o640);
    let changes = std::fs::read_dir(desk.data().join(COPIES_DIR)).unwrap();
    let folder = changes.map(|one| one.unwrap().path()).next().unwrap();
    assert!(folder.to_string_lossy().contains("-claude_code-"));
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&folder.join("settings.json")), 0o600);

    std::fs::remove_file(&settings).unwrap();
    desk.press(&one, true).await.unwrap();
    assert_eq!(mode(&settings), 0o600);
}

/// A sign-in is used once nothing goes before it, and only the one in the
/// CLI's own folder can be.
#[tokio::test]
async fn the_login_of_the_own_folder_comes_back() {
    let settings = claude_on("sk-ds-12345678");
    let desk = Desk::claude(&[
        ("settings.json", settings.as_str()),
        (".credentials.json", r#"{"claudeAiOauth": {"accessToken": "tok"}}"#),
        (".claude.json", r#"{"oauthAccount": {"emailAddress": "me@example.com"}}"#),
    ])
    .await;
    let mine = desk.add_login("mine", AccountMode::SameFolder).await;
    let work = desk.add_login("work", AccountMode::SeparateFolder).await;
    let other = add_provider(&desk.db, "other", "sk-other-1234567").await;
    let can: Vec<bool> = desk.rows().await.into_iter().map(|row| row.2).collect();
    assert_eq!(can, [false, true, false, true]);

    let done = desk.press(&mine, true).await.unwrap();
    assert_eq!(done.files, [desk.named("settings.json")]);
    assert_eq!(done.from.unwrap().key_hint.as_deref(), Some("5678"));
    let env = desk.json("settings.json")["env"].clone();
    for name in CLAUDE_KEYS.into_iter().chain([CLAUDE_ADDRESS]) {
        assert_eq!(env[name].as_str().unwrap_or_default(), "", "{name}");
    }
    let read = own::known(&desk.db, &desk.data(), CLAUDE).await;
    let account = Some("me@example.com".to_owned());
    assert_eq!(read.settings, OwnSettings::Login { account });
    assert_eq!(
        desk.rows().await,
        [
            row("claude_code@mine", true, false),
            row("claude_code@work", false, false),
            row("claude_code@other", false, true),
        ]
    );
    desk.press(&other, true).await.unwrap();
    assert!(desk.rows().await.contains(&row("claude_code@mine", false, true)));

    for refused in [work, AgentInstanceId::default_for(CLAUDE)] {
        let error = desk.press(&refused, true).await.unwrap_err();
        assert!(is(&error, AppErrorCode::InvalidInput), "{refused}: {error}");
    }
    let unknown = AgentInstanceId::new(CLAUDE, "nobody").unwrap();
    let error = desk.press(&unknown, true).await.unwrap_err();
    assert!(is(&error, AppErrorCode::NotFound), "{error}");
}

#[tokio::test]
async fn a_file_its_cli_does_not_read_stays_as_it_is() {
    let desk = Desk::claude(&[]).await;
    let one = add_provider(&desk.db, "one", "sk-one-11111111").await;
    for (broken, why) in [
        ("{\"env\": {\n  \"ANTHROPIC_API_KEY\": sk-old", "line 2"),
        ("{} // mine", "line 1"),
        ("[]", "not a JSON object"),
        (r#"{"model": 5}"#, "wrong type"),
    ] {
        desk.home.put("settings.json", broken);
        for confirm in [false, true] {
            let error = desk.press(&one, confirm).await.unwrap_err();
            assert!(is(&error, AppErrorCode::ConfigurationInvalid), "{error}");
            assert!(error.message.contains(&desk.named("settings.json")), "{error}");
            assert!(error.message.contains(why), "{error}");
            assert!(!error.message.contains("sk-old"), "{error}");
        }
        assert_eq!(desk.file("settings.json"), broken);
    }
    assert!(desk.copies().is_empty());
}

#[tokio::test]
async fn a_provider_without_a_key_has_none_to_write() {
    let desk = Desk::claude(&[]).await;
    let one = add_provider(&desk.db, "one", "sk-one-11111111").await;
    let no_key = ModelProviderUpdateInput {
        no_key: Some(true),
        ..Default::default()
    };
    desk.edit(&one, no_key).await;
    let rows = desk.rows().await;
    assert!(rows.contains(&row("claude_code@one", false, false)), "{rows:?}");
    let error = desk.press(&one, true).await.unwrap_err();
    assert!(is(&error, AppErrorCode::ConfigurationMissing), "{error}");
    assert!(!desk.home.path("settings.json").exists());
}

// ---------------------------------------------------------------------------
// Codex, from the button to the list
// ---------------------------------------------------------------------------

#[tokio::test]
async fn codex_goes_to_a_provider_and_back_to_its_login() {
    let _codex = CodexEnv::new();
    let (config, auth) = (
        "# mine\nmodel = \"gpt-6.1\"\nsandbox_mode = \"read-only\"\n",
        r#"{"tokens": {"access_token": "t"}}"#,
    );
    let files = [("config.toml", config), ("auth.json", auth)];
    let desk = Desk::new(AgentType::Codex, "CODEX_HOME", &files).await;
    let mine = desk.add_login("mine", AccountMode::SameFolder).await;
    let (base, key) = ("https://gw.example/v1", "sk-gw-12345678");
    let relay = provider_source(&desk.db, "relay", base, Some(key), None).await;
    let model = InstancePatch {
        default_model: Some(Some("glm-5.2".to_owned())),
        ..InstancePatch::default()
    };
    agent_instance_service::update(&desk.db.conn, &relay, model)
        .await
        .unwrap();
    let on_login = [row("codex@mine", true, false), row("codex@relay", false, true)];
    let on_relay = [row("codex@mine", false, true), row("codex@relay", true, false)];
    assert_eq!(desk.rows().await, on_login);

    let looked = desk.press(&relay, false).await.unwrap();
    assert_eq!(looked.files, [desk.named("config.toml")]);
    assert_eq!(looked.from, Some(UsedNow::default()));
    assert_eq!(desk.file("config.toml"), config);

    desk.press(&relay, true).await.unwrap();
    let written: toml::Table = desk.file("config.toml").parse().unwrap();
    let id = written["model_provider"].as_str().unwrap();
    let entry = &written["model_providers"][id];
    assert_eq!(entry["base_url"].as_str(), Some(base));
    assert_eq!(entry["experimental_bearer_token"].as_str(), Some(key));
    assert_eq!(written["model"].as_str(), Some("glm-5.2"));
    assert_eq!(written["sandbox_mode"].as_str(), Some("read-only"));
    assert!(desk.file("config.toml").contains("# mine"));
    assert_eq!(desk.file("auth.json"), auth);
    assert_eq!(desk.copies(), [("config.toml".to_owned(), config.to_owned())]);
    assert_eq!(desk.rows().await, on_relay);

    desk.press(&mine, true).await.unwrap();
    let back: toml::Table = desk.file("config.toml").parse().unwrap();
    assert!(!back.contains_key("model_provider") && !back.contains_key("model"));
    // Its conversations in the terminal go on.
    assert!(back["model_providers"].get(id).is_some());
    assert_eq!(desk.file("auth.json"), auth);
    assert_eq!(desk.rows().await, on_login);

    desk.home.put("config.toml", "model_provider = ");
    let error = desk.press(&relay, true).await.unwrap_err();
    assert!(is(&error, AppErrorCode::ConfigurationInvalid), "{error}");
    assert!(error.message.contains(&desk.named("config.toml")), "{error}");
    assert_eq!(desk.file("config.toml"), "model_provider = ");
}

// ---------------------------------------------------------------------------
// A provider's change
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_providers_change_reaches_the_terminal_that_is_on_it() {
    let desk = Desk::claude(&[]).await;
    let ds = add_provider(&desk.db, "ds", "sk-ds-11111111").await;
    let untouched: Edited = (Vec::new(), Vec::new());

    // Something else is there, by the address or by the key.
    let same_key = r#"{"env": {"ANTHROPIC_BASE_URL": "https://b.example",
        "ANTHROPIC_AUTH_TOKEN": "sk-ds-22222222"}}"#;
    desk.home.put("settings.json", &claude_on("sk-other-1234567"));
    assert_eq!(desk.edit(&ds, new_key("sk-ds-22222222")).await, untouched);
    assert_eq!(desk.file("settings.json"), claude_on("sk-other-1234567"));
    desk.home.put("settings.json", same_key);
    assert_eq!(desk.edit(&ds, new_key("sk-ds-33333333")).await, untouched);
    assert_eq!(desk.file("settings.json"), same_key);
    assert!(desk.copies().is_empty());

    // The terminal is on it; a trailing slash is no other address.
    desk.home.put("settings.json", &claude_on("sk-ds-33333333"));
    let done = desk.edit(&ds, new_key("sk-ds-44444444")).await;
    assert_eq!(done, (vec![CLAUDE], Vec::new()));
    let env = desk.json("settings.json")["env"].clone();
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "sk-ds-44444444");
    assert_eq!(env["ANTHROPIC_BASE_URL"], "https://api.deepseek.com/anthropic/");
    assert_eq!(desk.copies().len(), 1);
    let elsewhere = ModelProviderUpdateInput {
        endpoints: Some(vec![ProviderEndpoint {
            protocol: ProviderProtocol::AnthropicMessages,
            base_url: "https://ds.example/anthropic".into(),
        }]),
        ..Default::default()
    };
    assert_eq!(desk.edit(&ds, elsewhere).await.0, [CLAUDE]);
    let env = desk.json("settings.json")["env"].clone();
    assert_eq!(env["ANTHROPIC_BASE_URL"], "https://ds.example/anthropic");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "sk-ds-44444444");
    let rows = desk.rows().await;
    assert!(rows.contains(&row("claude_code@ds", true, false)), "{rows:?}");

    // A name is nothing a terminal holds.
    let named = ModelProviderUpdateInput {
        name: Some("DeepSeek".into()),
        ..Default::default()
    };
    assert_eq!(desk.edit(&ds, named).await, untouched);
}

/// The provider is saved all the same, and what stays old is told.
#[tokio::test]
async fn a_change_that_cannot_reach_the_terminal_is_told() {
    let broken = "{\"env\": {\"ANTHROPIC_AUTH_TOKEN\": \"sk-ds-11111111\"";
    let desk = Desk::claude(&[("settings.json", broken)]).await;
    let ds = add_provider(&desk.db, "ds", "sk-ds-11111111").await;
    let told = |(updated, warnings): Edited| {
        assert!(updated.is_empty());
        let [warning] = warnings.as_slice() else {
            panic!("not one sentence: {warnings:?}");
        };
        assert!(warning.contains(&desk.named("settings.json")), "{warning}");
        assert!(!warning.contains("sk-ds"), "{warning}");
    };
    told(desk.edit(&ds, new_key("sk-ds-22222222")).await);
    assert_eq!(desk.file("settings.json"), broken);

    // A second key would be sent to the new address with the first.
    let two_keys = r#"{"env": {"ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
        "ANTHROPIC_AUTH_TOKEN": "sk-ds-22222222", "ANTHROPIC_API_KEY": "sk-mine-1234567"}}"#;
    desk.home.put("settings.json", two_keys);
    let elsewhere = ModelProviderUpdateInput {
        endpoints: Some(vec![ProviderEndpoint {
            protocol: ProviderProtocol::AnthropicMessages,
            base_url: "https://ds.example/anthropic".into(),
        }]),
        ..new_key("sk-ds-33333333")
    };
    told(desk.edit(&ds, elsewhere).await);
    assert_eq!(desk.file("settings.json"), two_keys);

    let old = json!({ "env": {
        "ANTHROPIC_BASE_URL": "https://ds.example/anthropic",
        "ANTHROPIC_AUTH_TOKEN": "sk-ds-33333333",
    } })
    .to_string();
    desk.home.put("settings.json", &old);
    let no_key = ModelProviderUpdateInput {
        no_key: Some(true),
        ..Default::default()
    };
    told(desk.edit(&ds, no_key).await);
    assert_eq!(desk.file("settings.json"), old);
}

/// `old` at `url` with `key`, and the same with another address and key.
async fn moved(protocol: ProviderProtocol, url: &str, key: &str) -> Moved {
    let db = fresh_in_memory_db().await;
    let old = create_single(&db.conn, "GW", protocol, url, key).await;
    let endpoints = [ProviderEndpoint {
        protocol,
        base_url: "https://new.example/v1".into(),
    }];
    let new = model_provider::Model {
        api_key: "sk-new".into(),
        endpoints_json: serde_json::to_string(&endpoints).unwrap(),
        ..old.clone()
    };
    Moved { old, new }
}

/// The same edit, of the key alone.
fn key_alone(moved: Moved) -> Moved {
    let new = model_provider::Model {
        endpoints_json: moved.old.endpoints_json.clone(),
        ..moved.new
    };
    Moved {
        old: moved.old,
        new,
    }
}

/// What goes to a new address, or before a new key, besides the key itself.
#[tokio::test]
async fn claude_code_follows_only_with_a_key_that_is_alone() {
    let there = "https://gw.example";
    let gw = moved(ProviderProtocol::AnthropicMessages, there, "sk-gw").await;
    let settings = |more: Value| {
        let mut settings = json!({ "env": {
            "ANTHROPIC_BASE_URL": there, "ANTHROPIC_AUTH_TOKEN": "sk-gw",
        } });
        for (name, value) in more.as_object().unwrap() {
            if name.ends_with("Helper") {
                settings[name] = value.clone();
            } else {
                settings["env"][name] = value.clone();
            }
        }
        settings.to_string()
    };
    let no_shell = shell(&[], &[]);
    let env_of = |text: &str| serde_json::from_str::<Value>(text).unwrap()["env"].clone();

    for (more, named) in [
        (json!({ "ANTHROPIC_API_KEY": "sk-two" }), "ANTHROPIC_API_KEY"),
        (json!({ "CLAUDE_CODE_OAUTH_TOKEN": "sk-two" }), "CLAUDE_CODE_OAUTH_TOKEN"),
        (json!({ "apiKeyHelper": "/bin/sk-two" }), "apiKeyHelper"),
        (json!({ "ANTHROPIC_CUSTOM_HEADERS": "X-Key: sk-two" }), "ANTHROPIC_CUSTOM_HEADERS"),
        (json!({ "customHeadersHelper": "/bin/sk-two" }), "customHeadersHelper"),
    ] {
        let why = claude_moved(&settings(more), &no_shell, &gw).unwrap_err();
        assert!(why.contains(named) && !why.contains("sk-"), "{why}");
    }
    let exported = shell(&[], &[("ANTHROPIC_API_KEY", "sk-gw")]);
    let why = claude_moved(&settings(json!({})), &exported, &gw).unwrap_err();
    assert!(why.contains("ANTHROPIC_API_KEY"), "{why}");
    // The file's empty value hides it.
    let hidden = settings(json!({ "ANTHROPIC_API_KEY": "" }));
    let env = env_of(&claude_moved(&hidden, &exported, &gw).unwrap());
    assert_eq!(env["ANTHROPIC_BASE_URL"], "https://new.example/v1");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "sk-new");

    // An address only the shell has is not there for every terminal: the new
    // key would go to Anthropic.
    let key_only = r#"{"env": {"ANTHROPIC_AUTH_TOKEN": "sk-gw"}}"#;
    assert_eq!(claude_moved(key_only, &no_shell, &gw).unwrap(), key_only);
    let exported = shell(&[], &[("ANTHROPIC_BASE_URL", there)]);
    let new_key = key_alone(moved(ProviderProtocol::AnthropicMessages, there, "sk-gw").await);
    for edit in [&gw, &new_key] {
        let why = claude_moved(key_only, &exported, edit).unwrap_err();
        assert!(why.contains("ANTHROPIC_BASE_URL") && !why.contains("sk-"), "{why}");
    }
    // Without any the file is on Anthropic's own.
    let vendor = moved(ProviderProtocol::AnthropicMessages, own::CLAUDE_URL, "sk-gw").await;
    let env = env_of(&claude_moved(key_only, &no_shell, &key_alone(vendor)).unwrap());
    assert_eq!(env, json!({ "ANTHROPIC_AUTH_TOKEN": "sk-new" }));

    // Anthropic takes a key in the other variable than most services do.
    let mut to_anthropic = moved(ProviderProtocol::AnthropicMessages, there, "sk-gw").await;
    let endpoints = to_anthropic.old.endpoints_json.replace(there, own::CLAUDE_URL);
    to_anthropic.new.endpoints_json = endpoints;
    for (shells, left) in [("", Value::Null), ("sk-shell", json!(""))] {
        let exported = shell(&[], &[("ANTHROPIC_AUTH_TOKEN", shells)]);
        let env = env_of(&claude_moved(&settings(json!({})), &exported, &to_anthropic).unwrap());
        assert_eq!(env["ANTHROPIC_API_KEY"], "sk-new");
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], left);
    }

    // Headers go on where they went before.
    let gw = key_alone(gw);
    let headers = settings(json!({ "ANTHROPIC_CUSTOM_HEADERS": "X-Team: a" }));
    let env = env_of(&claude_moved(&headers, &no_shell, &gw).unwrap());
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "sk-new");
    assert_eq!(env["ANTHROPIC_BASE_URL"], there);
    assert_eq!(env["ANTHROPIC_CUSTOM_HEADERS"], "X-Team: a");
}

/// Codex keeps the id with each conversation: an old one goes on where it
/// began, or not at all.
#[tokio::test]
async fn codex_gets_a_new_address_under_a_new_id_and_a_new_key_under_the_old_one() {
    let base = "https://gw.example/v1";
    let gw = moved(ProviderProtocol::OpenaiResponses, base, "sk-gw").await;
    let new = "https://new.example/v1";
    let new_id = provider_id(&gw.new.uid, new);
    let entry = |more: &str| {
        format!(
            "model_provider = \"gw\"\nmodel = \"m\"\n\n[model_providers.gw]\nname = \"gw\"\n\
             base_url = \"{base}/\"\n{more}\n"
        )
    };
    let on_entry = |text: &str, id: &str, address: &str| {
        let config: toml::Table = text.parse().unwrap();
        assert_eq!(config["model_provider"].as_str(), Some(id));
        let entry = &config["model_providers"][id];
        assert_eq!(entry["base_url"].as_str(), Some(address));
        assert_eq!(entry["experimental_bearer_token"].as_str(), Some("sk-new"));
        assert!(entry.get("requires_openai_auth").is_none());
        config
    };
    let token = entry(
        "experimental_bearer_token = \"sk-gw\" # until May\n\n\
         [model_providers.gw.http_headers]\nX-Org = \"o\"",
    );
    let stored = entry("requires_openai_auth = true");
    for (was, stored) in [(&token, None), (&stored, Some("sk-gw"))] {
        let text = codex_moved(was, stored, &gw).unwrap();
        let config = on_entry(&text, &new_id, new);
        assert!(config["model_providers"][&new_id].get("http_headers").is_none());
        // What was there stays to the letter.
        let (_, section) = was.split_once("[model_providers.gw]").unwrap();
        assert!(text.contains(section.trim_end()), "{text}");
    }
    // The vendor's id takes no key: the provider gets one of its own.
    let vendor = format!("openai_base_url = \"{base}\"\n");
    on_entry(&codex_moved(&vendor, Some("sk-gw"), &gw).unwrap(), &new_id, new);

    let env_key = entry("env_key = \"GW_KEY\"\nexperimental_bearer_token = \"sk-gw\"");
    let why = codex_moved(&env_key, None, &gw).unwrap_err();
    assert!(why.contains("GW_KEY") && !why.contains("sk-gw"), "{why}");
    for (other, stored) in [
        (entry("experimental_bearer_token = \"sk-other\""), Some("sk-gw")),
        (entry("requires_openai_auth = true"), Some("sk-other")),
        (token.replace("gw.example", "b.example"), None),
        (token.replace("model_provider = \"gw\"", "model_provider = \"ollama\""), None),
        ("model = \"gpt-6.1\"\n".to_owned(), Some("sk-gw")),
    ] {
        assert_eq!(codex_moved(&other, stored, &gw).unwrap(), other);
    }
    // One that can't be read is somebody's trouble only with the key in it.
    assert!(codex_moved("model = ", None, &gw).is_ok());
    let why = codex_moved("model = # sk-gw", None, &gw).unwrap_err();
    assert!(!why.contains("sk-gw"), "{why}");

    let gw = key_alone(gw);
    let config = on_entry(&codex_moved(&token, None, &gw).unwrap(), "gw", base);
    let entry = &config["model_providers"]["gw"];
    assert_eq!(entry["name"].as_str(), Some("gw"));
    assert_eq!(entry["http_headers"]["X-Org"].as_str(), Some("o"));
    on_entry(&codex_moved(&stored, Some("sk-gw"), &gw).unwrap(), "gw", base);
    let same_id = provider_id(&gw.new.uid, base);
    on_entry(&codex_moved(&vendor, Some("sk-gw"), &gw).unwrap(), &same_id, base);
}

// ---------------------------------------------------------------------------
// Each file
// ---------------------------------------------------------------------------

/// What the shell exports, for a CLI started with `set`.
fn shell(set: &[(&str, &str)], exported: &[(&str, &str)]) -> EffectiveEnv {
    fn owned<T: FromIterator<(String, String)>>(vars: &[(&str, &str)]) -> T {
        vars.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }
    EffectiveEnv::with_parent(
        owned::<BTreeMap<_, _>>(set),
        owned::<HashMap<_, _>>(exported),
    )
}

fn vars(set: &[(&str, &str)]) -> BTreeMap<String, String> {
    set.iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn claude_codes_file_hides_what_the_shell_exports() {
    let set = vars(&[
        ("ANTHROPIC_BASE_URL", "https://gw.example"),
        ("ANTHROPIC_AUTH_TOKEN", "sk-gw"),
        ("ANTHROPIC_API_KEY", ""),
        ("ANTHROPIC_MODEL", "glm-5.2"),
        ("CLAUDE_CONFIG_DIR", "/somewhere"),
    ]);
    let exported = shell(&[], &[("ANTHROPIC_API_KEY", "sk-shell"), ("MODEL_PROVIDER", "x")]);
    let text = claude_text("", &set, &exported).unwrap();
    let expected = json!({ "env": {
        "ANTHROPIC_BASE_URL": "https://gw.example",
        "ANTHROPIC_AUTH_TOKEN": "sk-gw",
        "ANTHROPIC_API_KEY": "",
        "ANTHROPIC_MODEL": "glm-5.2",
    } });
    let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    assert_eq!(read(&text), expected);
    // The same again is the same.
    assert_eq!(claude_text(&text, &set, &exported).unwrap(), text);

    // Back to the login: nothing of it is left, nor an empty `env`.
    let login = claude_text(&text, &BTreeMap::new(), &shell(&[], &[])).unwrap();
    assert_eq!(read(&login), json!({}));
    let login = claude_text(&text, &BTreeMap::new(), &exported).unwrap();
    assert_eq!(read(&login), json!({ "env": { "ANTHROPIC_API_KEY": "" } }));
}

#[test]
fn claude_codes_file_loses_every_other_way_and_keeps_its_own_models() {
    let text = r#"{
  "model": "opus[1m]",
  "customHeadersHelper": "/bin/headers",
  "hooks": {},
  "env": {
    "CLAUDE_CODE_USE_BEDROCK": "1",
    "AWS_REGION": "eu-west-1",
    "ANTHROPIC_CUSTOM_HEADERS": "X-Key: k",
    "CLAUDE_CODE_OAUTH_TOKEN": "tok",
    "MODEL_PROVIDER": "mine"
  }
}"#;
    let set = vars(&[
        ("ANTHROPIC_BASE_URL", "https://gw.example"),
        ("ANTHROPIC_AUTH_TOKEN", "sk-gw"),
    ]);
    let done = claude_text(text, &set, &shell(&[], &[])).unwrap();
    let done: Value = serde_json::from_str(&done).unwrap();
    let expected = json!({
        "model": "opus[1m]",
        "hooks": {},
        "env": {
            "AWS_REGION": "eu-west-1",
            "MODEL_PROVIDER": "mine",
            "ANTHROPIC_BASE_URL": "https://gw.example",
            "ANTHROPIC_AUTH_TOKEN": "sk-gw",
        }
    });
    assert_eq!(done, expected);

    // At the same address the model is that service's too.
    let there = r#"{"model": "glm-5.2", "env": {"ANTHROPIC_BASE_URL": "https://gw.example/"}}"#;
    let done = claude_text(there, &set, &shell(&[], &[])).unwrap();
    assert!(done.contains("\"model\": \"glm-5.2\""), "{done}");
}

/// A model provider as the files of `kind` get it, with two models.
fn provider(protocol: ProviderProtocol, env: &[(&str, &str)]) -> Arc<Provider> {
    let model = |id: &str, name: Option<&str>, context_window: Option<u64>| ProviderModelEntry {
        id: id.to_owned(),
        name: name.map(str::to_owned),
        context_window,
    };
    let models = vec![model("m1", Some("One"), Some(400_000)), model("m2", None, None)];
    Arc::new(Provider {
        binding: ResolvedBinding {
            id: "codeg-0123456789".to_owned(),
            name: "GW".to_owned(),
            protocol,
            base_url: "https://gw.example/v1".to_owned(),
            api_key: "sk-gw".to_owned(),
            model: None,
            models: models.clone(),
        },
        model: Some("m2".to_owned()),
        models,
        env: vars(env),
    })
}

/// Write `goal` for the CLI `env` starts: the names of the files it changed.
fn write(home: &Home, kind: AgentType, env: &EffectiveEnv, goal: Goal) -> Vec<String> {
    let copies = Copies::new(&home.path("data"), kind);
    let written = run(&changes(kind, env, goal).unwrap(), Some(&copies)).unwrap();
    let name = |path: &String| Path::new(path).file_name().unwrap().to_string_lossy().into_owned();
    written.iter().map(name).collect()
}

fn text(home: &Home, name: &str) -> String {
    std::fs::read_to_string(home.path(name)).unwrap()
}

#[tokio::test]
async fn gemini_cli_gets_its_key_in_env_and_the_way_in_its_settings() {
    let settings = "{\n  // mine\n  \"ui\": {\"theme\": \"x\"},\n  \
                    \"security\": {\"auth\": {\"selectedType\": \"oauth-personal\"}}\n}\n";
    let home = Home::with(&[
        (".gemini/settings.json", settings),
        (".gemini/.env", "# mine\nOTHER=1\nGEMINI_API_KEY=sk-old\nGEMINI_MODEL=old\n"),
    ]);
    let place = home.text();
    let place = [("GEMINI_CLI_HOME", place.as_str())];
    let env = shell(&place, &[]);
    let gw = provider(
        ProviderProtocol::Gemini,
        &[(GEMINI_ADDRESS, "https://gw.example"), (GEMINI_KEY, "sk-gw")],
    );
    let kind = AgentType::Gemini;
    let goal = || Goal::Provider(Arc::clone(&gw));
    assert_eq!(write(&home, kind, &env, goal()), [".env", "settings.json"]);
    assert_eq!(
        text(&home, ".gemini/.env"),
        "# mine\nOTHER=1\nGEMINI_API_KEY=sk-gw\nGEMINI_MODEL=\n\
         GOOGLE_GEMINI_BASE_URL=https://gw.example\n"
    );
    let now = settings.replace("oauth-personal", "gemini-api-key");
    assert_eq!(text(&home, ".gemini/settings.json"), now);
    assert!(write(&home, kind, &env, goal()).is_empty());
    let own::Uses::Endpoint(there) = own::look(kind, &env).await.uses else {
        panic!("no address and no key");
    };
    assert_eq!(there.base_url.as_deref(), Some("https://gw.example"));
    assert_eq!(there.key.as_deref(), Some("sk-gw"));

    // A variable of the shell would go before the file.
    let exported = shell(&place, &[("GEMINI_API_KEY", "sk-shell")]);
    let error = changes(kind, &exported, goal()).err().unwrap();
    assert!(is(&error, AppErrorCode::ConfigurationInvalid));
    assert!(error.message.starts_with("GEMINI_API_KEY "), "{error}");

    let gw = Arc::new(moved(ProviderProtocol::Gemini, "https://gw.example", "sk-gw").await);
    let goal = || Goal::Moved(Arc::clone(&gw));
    // The shell's old address would get the new key, its old key the new
    // address, and its headers may hold another key.
    let before = text(&home, ".gemini/.env");
    for (name, value) in [
        (GEMINI_ADDRESS, "https://gw.example"),
        (GEMINI_KEY, "sk-gw"),
        (GEMINI_HEADERS, "X-Key: k"),
    ] {
        let exported = shell(&place, &[(name, value)]);
        let error = run(&changes(kind, &exported, goal()).unwrap(), None).unwrap_err();
        assert!(is(&error, AppErrorCode::ConfigurationInvalid), "{error}");
        assert!(error.message.contains(name) && !error.message.contains("sk-gw"), "{error}");
    }
    // The address stays: the shell's is the same one.
    let same_place = shell(&place, &[(GEMINI_ADDRESS, "https://gw.example/")]);
    let new_key = key_alone(moved(ProviderProtocol::Gemini, "https://gw.example", "sk-gw").await);
    let done = gemini_moved(&before, &same_place, &new_key).unwrap();
    assert_eq!(done, before.replace("sk-gw", "sk-new"));
    // Only the shell has it: elsewhere the new key would go to Google.
    let key_only = before.replace("GOOGLE_GEMINI_BASE_URL=https://gw.example\n", "");
    let why = gemini_moved(&key_only, &same_place, &new_key).unwrap_err();
    assert!(why.contains(GEMINI_ADDRESS) && !why.contains("sk-"), "{why}");
    assert_eq!(write(&home, kind, &env, goal()), [".env"]);
    let now = text(&home, ".gemini/.env");
    assert!(now.contains("GEMINI_API_KEY=sk-new\n"), "{now}");
    assert!(now.contains("GOOGLE_GEMINI_BASE_URL=https://new.example/v1\n"), "{now}");
    assert!(write(&home, kind, &env, goal()).is_empty());
}

#[tokio::test]
async fn opencode_keeps_its_other_providers() {
    let config = r#"{
  // mine
  "model": "alpha/a1",
  "enabled_providers": ["alpha"],
  "providers": {"alpha": {"name": "Alpha"}}
}
"#;
    let home = Home::with(&[("opencode.json", config)]);
    let place = home.text();
    // Its data is looked at too.
    let folders = [
        ("OPENCODE_CONFIG_DIR", place.as_str()),
        ("XDG_DATA_HOME", place.as_str()),
    ];
    let env = shell(&folders, &[]);
    let gw = provider(ProviderProtocol::AnthropicMessages, &[]);
    let kind = AgentType::OpenCode;
    let goal = || Goal::Provider(Arc::clone(&gw));
    assert_eq!(write(&home, kind, &env, goal()), ["opencode.json"]);
    let raw = text(&home, "opencode.json");
    assert!(raw.contains("// mine"), "{raw}");
    let now = parse_object(&raw).unwrap();
    let id = "codeg-0123456789";
    assert_eq!(now["model"], format!("{id}/m2"));
    assert_eq!(now["enabled_providers"], json!(["alpha", id]));
    assert_eq!(now["providers"]["alpha"], json!({ "name": "Alpha" }));
    let entry = &now["providers"][id];
    assert_eq!(entry["package"], "@opencode/ai/providers/anthropic-compatible");
    let settings = json!({ "baseURL": "https://gw.example/v1/v1", "apiKey": "sk-gw" });
    assert_eq!(entry["settings"], settings);
    assert_eq!(entry["models"]["m1"]["limit"]["context"], 400_000);
    assert!(write(&home, kind, &env, goal()).is_empty());

    let base = "https://gw.example/v1";
    let gw = moved(ProviderProtocol::AnthropicMessages, base, "sk-gw").await;
    let gw = Arc::new(gw);
    let left = |env: &EffectiveEnv, why: &str| {
        let goal = Goal::Moved(Arc::clone(&gw));
        let error = run(&changes(kind, env, goal).unwrap(), None).unwrap_err();
        assert!(error.message.contains(why), "{error}");
    };
    // A credential OpenCode keeps itself goes before the one of the file.
    let stored = json!({ id: { "type": "api", "key": "sk-two" } }).to_string();
    let env_with = |stored: &str| shell(&folders, &[("OPENCODE_AUTH_CONTENT", stored)]);
    left(&env_with(&stored), "the stored credential of codeg-0123456789");
    let before = text(&home, "opencode.json");
    let headers = edited(&before, |root| {
        let providers = root.object_value_or_set("providers");
        put(&providers.object_value_or_set(id), "headers", json!({ "X-Key": "k" }));
    });
    home.put("opencode.json", &headers.unwrap());
    left(&env, "the headers of codeg-0123456789");
    home.put("opencode.json", &before);
    assert_eq!(
        write(&home, kind, &env, Goal::Moved(Arc::clone(&gw))),
        ["opencode.json"]
    );
    let now = parse_object(&text(&home, "opencode.json")).unwrap();
    let settings = json!({ "baseURL": "https://new.example/v1/v1", "apiKey": "sk-new" });
    assert_eq!(now["providers"][id]["settings"], settings);
    assert!(write(&home, kind, &env, Goal::Moved(gw)).is_empty());
}

#[tokio::test]
async fn pi_gets_the_provider_its_key_and_the_choice() {
    let models = r#"{"providers": {"mine": {"baseUrl": "https://a.example", "models": []}}}"#;
    let auth = r#"{"anthropic": {"type": "oauth", "access": "t"}}"#;
    let settings = r#"{"theme": "dark", "defaultProvider": "anthropic"}"#;
    let home = Home::with(&[
        ("models.json", models),
        ("auth.json", auth),
        ("settings.json", settings),
    ]);
    let place = home.text();
    let env = shell(&[("PI_CODING_AGENT_DIR", place.as_str())], &[]);
    let gw = provider(ProviderProtocol::OpenaiChat, &[]);
    let kind = AgentType::Pi;
    let goal = || Goal::Provider(Arc::clone(&gw));
    let all = ["models.json", "auth.json", "settings.json"];
    assert_eq!(write(&home, kind, &env, goal()), all);
    let read = |name: &str| serde_json::from_str::<Value>(&text(&home, name)).unwrap();
    let id = "codeg-0123456789";
    let entry = read("models.json")["providers"][id].clone();
    assert_eq!(entry["baseUrl"], "https://gw.example/v1");
    assert_eq!(entry["api"], "openai-completions");
    let one = json!({ "id": "m1", "name": "One", "contextWindow": 400_000 });
    assert_eq!(entry["models"][0], one);
    assert_eq!(entry["models"][1]["name"], "m2");
    assert!(read("models.json")["providers"].get("mine").is_some());
    let key = json!({ "type": "api_key", "key": "sk-gw" });
    assert_eq!(read("auth.json")[id], key);
    assert_eq!(read("auth.json")["anthropic"]["access"], "t");
    let chosen = json!({ "theme": "dark", "defaultProvider": id, "defaultModel": "m2" });
    assert_eq!(read("settings.json"), chosen);
    assert!(write(&home, kind, &env, goal()).is_empty());

    let base = "https://gw.example/v1";
    let new_key = key_alone(moved(ProviderProtocol::OpenaiChat, base, "sk-gw").await);
    let goal = Goal::Moved(Arc::new(new_key));
    let looked = run(&changes(kind, &env, goal).unwrap(), None).unwrap();
    assert_eq!(looked, [home.path("auth.json").display().to_string()]);

    let gw = Arc::new(moved(ProviderProtocol::OpenaiChat, base, "sk-gw").await);
    // Cut off anywhere, the new address is never there with the old key.
    let steps = changes(kind, &env, Goal::Moved(Arc::clone(&gw))).unwrap();
    let files: Vec<PathBuf> = steps.iter().map(|step| step.path.clone()).collect();
    let (auth_file, models_file) = (home.path("auth.json"), home.path("models.json"));
    assert_eq!(files, [auth_file.clone(), models_file, auth_file]);
    let without = (steps[0].edit)(&text(&home, "auth.json")).unwrap();
    let without: Value = serde_json::from_str(&without).unwrap();
    assert!(without.get(id).is_none() && without.get("anthropic").is_some());
    // Headers may hold another key.
    let before = text(&home, "models.json");
    let headers = edited(&before, |root| {
        let providers = root.object_value_or_set("providers");
        let models = json!({ "m1": { "headers": { "X-Key": "k" } } });
        put(&providers.object_value_or_set(id), "modelOverrides", models);
    });
    home.put("models.json", &headers.unwrap());
    let refused = changes(kind, &env, Goal::Moved(Arc::clone(&gw)));
    let error = refused.err().unwrap();
    assert!(error.message.contains("the headers or apiKey of codeg-0123456789"), "{error}");
    home.put("models.json", &before);

    let changed = write(&home, kind, &env, Goal::Moved(Arc::clone(&gw)));
    assert_eq!(changed, ["auth.json", "models.json"]);
    let entry = read("models.json")["providers"][id].clone();
    assert_eq!(entry["baseUrl"], "https://new.example/v1");
    assert_eq!(read("auth.json")[id]["key"], "sk-new");
    assert!(write(&home, kind, &env, Goal::Moved(gw)).is_empty());

    // One of three can't be read: none is written.
    home.put("auth.json", "{");
    home.put("settings.json", settings);
    let copies = Copies::new(&home.path("data"), kind);
    let before = text(&home, "models.json");
    let gw = provider(ProviderProtocol::OpenaiResponses, &[]);
    let goal = Goal::Provider(gw);
    run(&changes(kind, &env, goal).unwrap(), Some(&copies)).unwrap_err();
    assert_eq!(text(&home, "models.json"), before);
    assert_eq!(text(&home, "settings.json"), settings);
}

/// Half a change is worse than none.
#[test]
fn what_was_written_is_put_back_when_the_rest_cannot_be() {
    let home = Home::with(&[("one.json", "old")]);
    let set = |name: &str| Change::new(home.path(name), |_| Ok("new".to_owned()));
    // A folder comes in the way of the last one.
    let folder = home.path("three.json/there");
    let blocked = Change::new(home.path("three.json"), move |_| {
        std::fs::create_dir_all(&folder).unwrap();
        Ok("new".to_owned())
    });
    let changes = [set("one.json"), set("two.json"), blocked];
    let looked = run(&changes[..2], None).unwrap();
    assert_eq!(looked.len(), 2);
    let copies = Copies::new(&home.path("data"), CLAUDE);
    // Another change of the same second has a folder of its own.
    assert_ne!(copies.dir, Copies::new(&home.path("data"), CLAUDE).dir);
    run(&changes, Some(&copies)).unwrap_err();
    assert_eq!(text(&home, "one.json"), "old");
    assert!(!home.path("two.json").exists());
}

/// OpenCode and Pi go on with several providers of their own: the button goes
/// once this one is what they start on.
#[tokio::test]
async fn the_button_goes_once_opencode_starts_on_the_source() {
    let kind = AgentType::OpenCode;
    let desk = Desk::new(kind, "OPENCODE_CONFIG_DIR", &[]).await;
    let add = |slug: &'static str, models: Vec<ProviderModelEntry>| {
        let db = &desk.db;
        async move {
            let protocol = ProviderProtocol::OpenaiChat;
            let fields = ProviderFields {
                name: slug.to_owned(),
                api_key: "sk-gw-12345678".to_owned(),
                endpoints: vec![ProviderEndpoint {
                    protocol,
                    base_url: "https://gw.example/v1".to_owned(),
                }],
                models,
                ..ProviderFields::default()
            };
            let made = model_provider_service::create(&db.conn, fields).await.unwrap();
            let binding = ProviderBindingColumns {
                provider_id: Some(made.id),
                protocol: Some(protocol.as_str().to_owned()),
                model: None,
            };
            let new = NewInstance::provider(kind, slug, binding);
            agent_instance_service::create(&db.conn, new).await.unwrap().id
        }
    };
    let model = ProviderModelEntry {
        id: "m1".to_owned(),
        name: None,
        context_window: None,
    };
    let gw = add("gw", vec![model]).await;
    let empty = add("empty", Vec::new()).await;
    let can = |rows: Vec<(String, bool, bool)>, id: &AgentInstanceId| {
        let id = id.to_string();
        rows.iter().any(|row| row.0 == id && row.2)
    };
    assert!(can(desk.rows().await, &gw));
    let done = desk.press(&gw, true).await.unwrap();
    assert_eq!(done.from, None);
    assert_eq!(done.files, [desk.named("opencode.json")]);
    assert!(!can(desk.rows().await, &gw));
    // OpenCode's own settings stay a row of their own.
    let own = AgentInstanceId::default_for(kind);
    let (listed, looks) = count_resolutions(desk.listed()).await;
    assert!(listed.sources.iter().any(|one| one.id == own));
    // What to write is compared with the files for each, which are found once.
    assert_eq!(looks, 3);

    let error = desk.press(&empty, true).await.unwrap_err();
    assert!(is(&error, AppErrorCode::ConfigurationMissing), "{error}");
}

#[test]
fn the_answer_has_the_shape_the_page_reads() {
    let change = TerminalChange {
        from: Some(UsedNow {
            account: Some("me@example.com".into()),
            ..UsedNow::default()
        }),
        to: "GW".into(),
        files: vec!["/a".into()],
        done: true,
    };
    let expected = json!({
        "from": { "account": "me@example.com" }, "to": "GW", "files": ["/a"], "done": true,
    });
    assert_eq!(serde_json::to_value(&change).unwrap(), expected);
    let unknown = TerminalChange { from: None, ..change };
    assert_eq!(serde_json::to_value(&unknown).unwrap()["from"], Value::Null);
}
