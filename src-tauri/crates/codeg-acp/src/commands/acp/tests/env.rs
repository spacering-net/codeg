//! Tests of the `env` area.

use super::*;

use codeg_protocol::agent::{
    AccountMode, AgentInstanceId, CredentialBinding, ProviderBinding, ResolvedLaunch,
};

use crate::agents::resolver::{
    codex_provider_id, codex_provider_key_var, LaunchCommand, LaunchEnvironment, RootDirError,
    CLAUDE_SECURE_STORAGE_VAR, CODEX_SQLITE_HOME_VAR, GEMINI_CREDENTIAL_VARS,
    HERMES_CREDENTIAL_VARS,
};
use crate::db::service::agent_instance_service::{self as instances, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::{
    AgentDefaultInput, AgentSettingsUpdate, ProviderBindingColumns,
};
use crate::usage_limits::model::UsageSource;
use crate::usage_limits::ownership::{self, DiskFacts, EffectiveEnv, Ownership, ProviderTarget};
use crate::usage_limits::sources::{self, claude::ClaudeLocation, codex::CodexLocation};

#[test]
fn agent_runtime_config_env_survives_a_non_string_value() {
    // A settings.json corrupted by the old merge (env values as JSON null)
    // must not cost the launch env everything else in the file: the bad
    // entries are skipped, the rest — including the credentials — still land.
    let config: AgentRuntimeConfig = serde_json::from_str(
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://gw","ANTHROPIC_MODEL":null,"PORT":8080}}"#,
    )
    .expect("a null env value must not fail the whole parse");
    assert_eq!(
        config.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("https://gw")
    );
    assert!(!config.env.contains_key("ANTHROPIC_MODEL"));
    assert!(!config.env.contains_key("PORT"));
}

/// A Claude launch carries the `/model` picker ids of whoever owns the
/// model list: the bound provider, else the unbound panel; never an id the
/// per-agent env slipped under the launch key.
#[tokio::test]
async fn a_claude_launch_carries_the_picker_of_whoever_owns_the_models() {
    use crate::acp::claude_model_picker::{decode, LAUNCH_KEY};
    use crate::db::entities::agent_setting;
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let setting = |provider: Option<(i32, &str)>| agent_setting::Model {
        id: 1,
        agent_type: "claude_code".to_string(),
        registry_id: "claude-code".to_string(),
        enabled: true,
        sort_order: 0,
        installed_version: None,
        env_json: None,
        model_provider_id: provider.map(|(id, _)| id),
        model_provider_protocol: provider.map(|_| "anthropic_messages".to_string()),
        model_provider_model: provider.map(|(_, model)| model.to_string()),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        use_as_backup: true,
        backup_order: 0,
    };
    let picked = |env: &BTreeMap<String, String>| env.get(LAUNCH_KEY).map(|raw| decode(raw));
    let gateway = || {
        BTreeMap::from([(
            "ANTHROPIC_BASE_URL".to_string(),
            "https://relay.example".to_string(),
        )])
    };

    store_claude_model_picker(
        &[
            " glm-5.2 ".to_string(),
            "kimi-k3".to_string(),
            "glm-5.2".to_string(),
        ],
        &db.conn,
    )
    .await
    .unwrap();
    let mut env = gateway();
    env.insert(LAUNCH_KEY.to_string(), "[\"slipped\"]".to_string());
    apply_claude_model_picker_env(Some(&setting(None)), &mut env, &db.conn).await;
    assert_eq!(
        picked(&env),
        Some(vec!["glm-5.2".to_string(), "kimi-k3".to_string()])
    );

    let provider = model_provider_service::create_single(
        &db.conn,
        "Relay",
        crate::models::model_provider::ProviderProtocol::AnthropicMessages,
        "https://relay.example",
        "sk",
    )
    .await;
    let mut env = gateway();
    apply_claude_model_picker_env(
        Some(&setting(Some((
            provider.id,
            r#"{"main":"qwen-4","pickerModels":["qwen-4"]}"#,
        )))),
        &mut env,
        &db.conn,
    )
    .await;
    assert_eq!(picked(&env), Some(vec!["qwen-4".to_string()]));

    // A binding without picker ids adds none, the panel's included.
    let mut env = gateway();
    env.insert(LAUNCH_KEY.to_string(), "[\"slipped\"]".to_string());
    apply_claude_model_picker_env(
        Some(&setting(Some((provider.id, r#"{"main":"qwen-4"}"#)))),
        &mut env,
        &db.conn,
    )
    .await;
    assert_eq!(picked(&env), None);

    // Against Anthropic's own API (no gateway), none are added.
    store_claude_model_picker(&["glm-5.2".to_string()], &db.conn)
        .await
        .unwrap();
    let mut env = BTreeMap::new();
    apply_claude_model_picker_env(Some(&setting(None)), &mut env, &db.conn).await;
    assert_eq!(picked(&env), None);

    // Storing none clears the panel's.
    store_claude_model_picker(&[], &db.conn).await.unwrap();
    let mut env = gateway();
    apply_claude_model_picker_env(Some(&setting(None)), &mut env, &db.conn).await;
    assert_eq!(picked(&env), None);
    let too_many: Vec<String> = (0..=crate::acp::claude_model_picker::MAX_MODELS)
        .map(|i| format!("m{i}"))
        .collect();
    assert!(store_claude_model_picker(&too_many, &db.conn)
        .await
        .is_err());
}

#[test]
fn cline_launch_env_clears_the_acp_auth_gate() {
    // `tryRestoreAuth` only knows cline/cline-pass/openai-codex, so without
    // this trio every BYO session dies on "Call authenticate before
    // starting a session".
    let env = cline_launch_env(serde_json::json!({
        "apiProvider": "openai-compatible",
        "apiKey": "sk-test",
        "model": "my-model",
        "apiBaseUrl": "https://proxy.example/v1",
    }));
    assert_eq!(env.get("CLINE_API_KEY").map(String::as_str), Some("sk-test"));
    assert_eq!(
        env.get("CLINE_PROVIDER").map(String::as_str),
        Some("openai-compatible"),
        "without the provider the gate opens onto Cline's own billing"
    );
    assert_eq!(env.get("CLINE_MODEL").map(String::as_str), Some("my-model"));
    // The endpoint travels in providers.json — `CLINE_API_BASE_URL` is
    // cline's ACCOUNT service and must never receive an LLM endpoint.
    assert!(!env.contains_key("CLINE_API_BASE_URL"));
    assert!(!env.contains_key("OPENAI_API_KEY"), "the cline key must not leak into OPENAI_*");
}

#[test]
fn cline_launch_env_normalizes_the_legacy_provider_id() {
    let env = cline_launch_env(serde_json::json!({
        "apiProvider": "openai",
        "apiKey": "sk-test",
    }));
    // `CLINE_PROVIDER=openai` reaches session/new as an unknown provider
    // with an empty model list.
    assert_eq!(
        env.get("CLINE_PROVIDER").map(String::as_str),
        Some("openai-compatible")
    );
}

#[test]
fn cline_launch_env_stays_out_of_the_way_without_a_credential() {
    let env = cline_launch_env(serde_json::json!({ "apiProvider": "anthropic" }));
    // Injecting a provider with no key would mask a working `cline auth`
    // login: the gate would still refuse, but on the wrong provider.
    assert!(!env.contains_key("CLINE_API_KEY"));
    assert!(!env.contains_key("CLINE_PROVIDER"));
}

#[test]
fn the_sign_in_scrub_survives_a_leftover_model_provider_binding() {
    // `apply_model_provider_env` writes the agent's generic credential trio
    // for ANY agent with a `model_provider_id`, so a binding left from a BYO
    // setup used to put `CLINE_API_KEY` back after the scrub — short-circuiting
    // the gate and billing a ClinePass account as plain Cline. Running cline's
    // policy last has to win, and has to stay idempotent for BYO.
    let signed_in = serde_json::json!({ "apiProvider": "cline-pass" }).to_string();
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    apply_cline_launch_env(Some(&signed_in), &mut env);
    // The binding lands after the first pass…
    env.insert("CLINE_API_KEY".to_string(), "sk-from-provider".to_string());
    env.insert(
        "CLINE_BASE_URL".to_string(),
        "https://proxy.example/v1".to_string(),
    );
    // …and the re-application scrubs it again.
    apply_cline_launch_env(Some(&signed_in), &mut env);
    assert_eq!(env.get("CLINE_API_KEY").map(String::as_str), Some(""));
    assert_eq!(env.get("CLINE_PROVIDER").map(String::as_str), Some(""));

    // Idempotent for BYO: running it twice changes nothing.
    let byo = serde_json::json!({
        "apiProvider": "openai-compatible",
        "apiKey": "sk-byo",
    })
    .to_string();
    let mut byo_env: BTreeMap<String, String> = BTreeMap::new();
    apply_cline_launch_env(Some(&byo), &mut byo_env);
    let once = byo_env.clone();
    apply_cline_launch_env(Some(&byo), &mut byo_env);
    assert_eq!(byo_env, once);
}

#[test]
fn a_stray_key_cannot_hijack_a_cline_sign_in() {
    // The failure this prevents is silent and expensive: a non-empty
    // `CLINE_API_KEY` opens the gate WITHOUT setting `authResult`, so
    // `newSession` falls back to `"cline"` and a ClinePass or ChatGPT
    // subscription quietly bills as plain Cline.
    for provider in ["cline", "cline-pass", "openai-codex"] {
        let env = cline_launch_env(serde_json::json!({
            "apiProvider": provider,
            // Left over from a BYO provider the user configured earlier.
            "apiKey": "sk-stale",
            "model": "claude-sonnet-5",
        }));
        assert_eq!(
            env.get("CLINE_API_KEY").map(String::as_str),
            Some(""),
            "{provider}: a stale key must not short-circuit the gate"
        );
        assert_eq!(
            env.get("CLINE_PROVIDER").map(String::as_str),
            Some(""),
            "{provider}: an empty value is the spawn layer's `env_remove`, which is what \
             strips a stale row or one exported in the launching shell"
        );
        // The model still travels — `newSession` reads CLINE_MODEL for
        // every provider, sign-in included.
        assert_eq!(
            env.get("CLINE_MODEL").map(String::as_str),
            Some("claude-sonnet-5")
        );
    }
}

#[test]
fn cline_launch_env_lets_keyless_local_providers_through() {
    let env = cline_launch_env(serde_json::json!({
        "apiProvider": "ollama",
        "model": "qwen3",
    }));
    // Ollama has no API key, but the gate only tests the var for emptiness.
    assert_eq!(env.get("CLINE_API_KEY").map(String::as_str), Some("local"));
    assert_eq!(env.get("CLINE_PROVIDER").map(String::as_str), Some("ollama"));
}

#[test]
fn minimax_code_keeps_explicit_env_without_inventing_provider_overrides() {
    let config = serde_json::json!({
        "apiBaseUrl": "https://example.test", "apiKey": "not-used",
        "model": "not-used",
        "env": {"MINIMAX_DATA_DIR": "/profiles/selected", "EXPLICIT": "value"}
    });
    let env =
        build_runtime_env_from_setting(AgentType::MiniMaxCode, None, Some(&config.to_string()));
    assert_eq!(env.len(), 2);
    assert_eq!(
        env.get("MINIMAX_DATA_DIR").map(String::as_str),
        Some("/profiles/selected")
    );
    assert_eq!(env.get("EXPLICIT").map(String::as_str), Some("value"));
    assert!(skill_storage_spec(AgentType::MiniMaxCode).is_none());
}

// OpenCode's local config is its own opencode.json: its `model` is
// OpenCode's default model and must not turn into `OPENAI_MODEL` (nor
// anything else) in the launch env.
#[test]
fn opencode_config_never_reaches_the_launch_env() {
    let config = "{\n  // comment\n  \"model\": \"anthropic/claude-x\",\n  \"env\": {\"X\": \"y\"},\n}";
    let env = build_runtime_env_from_setting(AgentType::OpenCode, None, Some(config));
    assert!(env.is_empty(), "{env:?}");
}

#[test]
fn an_explicit_cline_provider_env_row_still_wins() {
    let now = chrono::Utc::now();
    let setting = crate::db::entities::agent_setting::Model {
        id: 1,
        agent_type: "cline".to_string(),
        registry_id: "cline".to_string(),
        enabled: true,
        sort_order: 0,
        installed_version: None,
        env_json: Some(serde_json::json!({ "CLINE_PROVIDER": "cline-pass" }).to_string()),
        model_provider_id: None,
        model_provider_protocol: None,
        model_provider_model: None,
        created_at: now,
        updated_at: now,
        use_as_backup: true,
        backup_order: 0,
    };
    let env = build_runtime_env_from_setting(
        AgentType::Cline,
        Some(&setting),
        Some(&serde_json::json!({ "apiProvider": "deepseek", "apiKey": "sk" }).to_string()),
    );
    assert_eq!(env.get("CLINE_PROVIDER").map(String::as_str), Some("cline-pass"));
}

// ─── Instances: `resolve_launch_for_instance` ────────────────────────────

/// What the resolver reads from outside, without Codeg's own environment: the
/// inherited variables and the keyring are the fixture's, the directories
/// follow the production rules over the fixture's inherited home variables
/// (never the test runner's), and every home below is a temp dir named in
/// the kind's env, so nothing reads the real home.
struct Outside {
    inherited: BTreeMap<String, String>,
    case_insensitive: bool,
    secrets: BTreeMap<String, String>,
    allowed_providers: Option<Vec<String>>,
}

impl LaunchEnvironment for Outside {
    fn inherited_names(&self) -> Vec<String> {
        self.inherited.keys().cloned().collect()
    }

    fn case_insensitive(&self) -> bool {
        self.case_insensitive
    }

    fn root_dir(
        &self,
        kind: AgentType,
        root: usize,
        overlay: &BTreeMap<String, String>,
    ) -> Result<PathBuf, RootDirError> {
        let env = with_inherited_home_vars(kind, overlay, self.case_insensitive, |name| {
            self.inherited.get(name).cloned()
        });
        launch_root_dir(kind, root, &env)
    }

    fn secret(&self, id: &str) -> Option<String> {
        self.secrets.get(id).cloned()
    }

    fn codex_allowed_model_providers(&self) -> Option<Vec<String>> {
        self.allowed_providers.clone()
    }
}

/// Codeg's own environment has `inherited`, with a value of no meaning.
fn outside(inherited: &[&str]) -> Outside {
    let pairs: Vec<(&str, &str)> = inherited.iter().map(|name| (*name, "inherited")).collect();
    outside_with(&pairs)
}

fn outside_with(inherited: &[(&str, &str)]) -> Outside {
    Outside {
        inherited: vars(inherited),
        case_insensitive: false,
        secrets: BTreeMap::new(),
        allowed_providers: None,
    }
}

fn dir_in(tmp: &tempfile::TempDir, name: &str) -> String {
    let dir = tmp.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().into_owned()
}

fn managed_home(data_dir: &str, instance: &str) -> String {
    Path::new(data_dir)
        .join("agent-homes")
        .join(instance)
        .to_string_lossy()
        .into_owned()
}

fn instance_id(raw: &str) -> AgentInstanceId {
    raw.parse().unwrap()
}

fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// `env_set` without the git credential helper every launch gets.
fn set_vars(launch: &ResolvedLaunch) -> BTreeMap<String, String> {
    launch
        .env_set
        .iter()
        .filter(|(name, _)| !name.starts_with("GIT_CONFIG_"))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// The kind's settings row (its default instance), enabled, with `env`.
async fn add_kind(db: &AppDatabase, kind: AgentType, env: &[(&str, &str)]) {
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    let env_json = serde_json::to_string(&vars(env)).unwrap();
    agent_setting_service::update_preferences(&db.conn, kind, true, Some(env_json))
        .await
        .unwrap();
}

async fn set_kind_enabled(db: &AppDatabase, kind: AgentType, enabled: bool) {
    let row = agent_setting_service::get_by_agent_type(&db.conn, kind)
        .await
        .unwrap()
        .unwrap();
    agent_setting_service::update_preferences(&db.conn, kind, enabled, row.env_json)
        .await
        .unwrap();
}

async fn add_instance(
    db: &AppDatabase,
    kind: AgentType,
    slug: &str,
    account_mode: AccountMode,
    home_dir: Option<&str>,
    share_with: Option<&str>,
    env: &[(&str, &str)],
) -> AgentInstanceId {
    instances::create(
        &db.conn,
        NewInstance {
            kind,
            slug: slug.to_owned(),
            name: format!("Account {slug}"),
            color: None,
            account_mode,
            home_dir: home_dir.map(str::to_owned),
            share_with: share_with.map(instance_id),
            env: vars(env),
        },
    )
    .await
    .unwrap();
    AgentInstanceId::new(kind, slug).unwrap()
}

async fn resolve(
    db: &AppDatabase,
    data_dir: &str,
    instance: &str,
    outside: &Outside,
) -> Result<ResolvedLaunch, AcpError> {
    resolve_launch_with(
        db,
        &instance_id(instance),
        LaunchCommand {
            program: PathBuf::from("agent-cli"),
            args: vec!["--acp".to_owned()],
        },
        None,
        Path::new(data_dir),
        false,
        outside,
    )
    .await
}

/// A resolution that starts no session (`allow_disabled`).
async fn read(
    db: &AppDatabase,
    data_dir: &str,
    instance: &str,
    outside: &Outside,
) -> Result<ResolvedLaunch, AcpError> {
    resolve_launch_with(
        db,
        &instance_id(instance),
        LaunchCommand::default(),
        None,
        Path::new(data_dir),
        true,
        outside,
    )
    .await
}

#[tokio::test]
async fn the_default_instance_launches_as_its_kind_row_always_did() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "claude-default");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::ClaudeCode,
        &[
            ("CLAUDE_CONFIG_DIR", home.as_str()),
            ("DISABLE_AUTOUPDATER", "1"),
            (CLAUDE_SECURE_STORAGE_VAR, "/renamed"),
        ],
    )
    .await;
    let mut codeg = outside(&["ANTHROPIC_API_KEY", "PATH"]);
    codeg.case_insensitive = cfg!(windows);

    let launch = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap();
    assert_eq!(launch.instance, instance_id("claude_code"));
    assert_eq!(launch.program, PathBuf::from("agent-cli"));
    assert_eq!(launch.args, vec!["--acp".to_owned()]);
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("CLAUDE_CONFIG_DIR", home.as_str()),
            ("DISABLE_AUTOUPDATER", "1"),
        ])
    );
    // Nothing is taken from the default instance but the keychain renamer: a
    // key exported in Codeg's own shell still reaches it.
    assert_eq!(launch.env_remove, vec![CLAUDE_SECURE_STORAGE_VAR.to_owned()]);
    assert_eq!(
        launch.home,
        BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), PathBuf::from(&home))])
    );
    assert_eq!(launch.provider_binding, None);

    // The funnel every caller already uses is the same resolution.
    let funnel = build_runtime_env_for_agent(
        &db,
        AgentType::ClaudeCode,
        None,
        Path::new(&data_dir),
        false,
    )
    .await
    .unwrap();
    assert_eq!(funnel, launch_env_map(&launch));

    // Its account is the report the usage reader makes of the same env.
    let effective = EffectiveEnv::new(launch_env_map(&launch));
    if ownership::decide(AgentType::ClaudeCode, &effective, None, &DiskFacts::default())
        == Ownership::Subscription(UsageSource::Claude)
    {
        assert_eq!(
            launch.credential_binding.as_str(),
            ClaudeLocation::from_env(&effective).unwrap().report_id()
        );
    }

    set_kind_enabled(&db, AgentType::ClaudeCode, false).await;
    let refused = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("is disabled in settings"),
        "{refused}"
    );
    assert!(build_runtime_env_for_agent(
        &db,
        AgentType::ClaudeCode,
        None,
        Path::new(&data_dir),
        true,
    )
    .await
    .is_ok());
}

#[tokio::test]
async fn an_added_claude_account_runs_in_its_own_folder_without_codegs_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let default_home = dir_in(&tmp, "claude-default");
    let work = dir_in(&tmp, "claude-work");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::ClaudeCode,
        &[
            ("CLAUDE_CONFIG_DIR", default_home.as_str()),
            ("ANTHROPIC_API_KEY", "sk-kind"),
            ("ANTHROPIC_BASE_URL", "https://gw.example"),
            ("ANTHROPIC_MODEL", "opus"),
            (CLAUDE_SECURE_STORAGE_VAR, "/renamed"),
        ],
    )
    .await;
    add_instance(
        &db,
        AgentType::ClaudeCode,
        "work",
        AccountMode::SeparateFolder,
        Some(work.as_str()),
        None,
        &[("DISABLE_AUTOUPDATER", "1")],
    )
    .await;
    add_instance(
        &db,
        AgentType::ClaudeCode,
        "managed",
        AccountMode::SeparateFolder,
        None,
        None,
        &[],
    )
    .await;
    let codeg = outside(&[
        "PATH",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_FOUNDRY_API_KEY",
        "ANTHROPIC_SMALL_FAST_MODEL",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        "CLAUDE_CODE_USE_MANTLE",
    ]);

    let launch = resolve(&db, &data_dir, "claude_code@work", &codeg)
        .await
        .unwrap();
    assert_eq!(launch.instance, instance_id("claude_code@work"));
    // The kind's env without its key and gateway, its own env, its folder.
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("ANTHROPIC_MODEL", "opus"),
            ("CLAUDE_CONFIG_DIR", work.as_str()),
            ("DISABLE_AUTOUPDATER", "1"),
        ])
    );
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_CUSTOM_HEADERS",
        "ANTHROPIC_PROFILE",
        "ANTHROPIC_FOUNDRY_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
        "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_MANTLE",
        CLAUDE_SECURE_STORAGE_VAR,
    ] {
        assert!(
            launch.env_remove.contains(&name.to_owned()),
            "{name} must not reach an added account"
        );
    }
    for name in [
        "PATH",
        "HOME",
        "ANTHROPIC_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
        "CLAUDE_CONFIG_DIR",
    ] {
        assert!(!launch.env_remove.contains(&name.to_owned()), "{name}");
    }
    assert!(launch
        .env_remove
        .iter()
        .all(|name| !launch.env_set.contains_key(name)));
    assert_eq!(
        launch.home,
        BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), PathBuf::from(&work))])
    );
    assert_eq!(launch.provider_binding, None);

    // Its account is the report the usage reader makes of that folder.
    let effective = EffectiveEnv::new(launch_env_map(&launch));
    assert_eq!(
        launch.credential_binding.as_str(),
        ClaudeLocation::from_env(&effective).unwrap().report_id()
    );
    assert_eq!(
        launch.credential_binding.as_str(),
        sources::report_id(
            "claude",
            &format!(
                "{}\0{}",
                sources::claude::keychain_service(Some(work.as_str())),
                work
            )
        )
    );

    // No folder named: the one Codeg makes for it, never the default one.
    let managed = resolve(&db, &data_dir, "claude_code@managed", &codeg)
        .await
        .unwrap();
    let managed_dir = managed_home(&data_dir, "claude_code@managed");
    assert_eq!(
        managed.env_set.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(managed_dir.as_str())
    );
    assert_ne!(managed.credential_binding, launch.credential_binding);
}

#[tokio::test]
async fn a_preset_runs_in_the_home_it_shares_with_its_own_provider() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let default_home = dir_in(&tmp, "claude-default");
    let work = dir_in(&tmp, "claude-work");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::ClaudeCode,
        &[
            ("CLAUDE_CONFIG_DIR", default_home.as_str()),
            ("ANTHROPIC_API_KEY", "sk-kind"),
        ],
    )
    .await;
    add_instance(
        &db,
        AgentType::ClaudeCode,
        "work",
        AccountMode::SeparateFolder,
        Some(work.as_str()),
        None,
        &[],
    )
    .await;
    let gateway = add_instance(
        &db,
        AgentType::ClaudeCode,
        "gw",
        AccountMode::Preset,
        None,
        Some("claude_code@work"),
        &[],
    )
    .await;
    // A preset on the default home that names another one itself.
    add_instance(
        &db,
        AgentType::ClaudeCode,
        "alt",
        AccountMode::Preset,
        None,
        None,
        &[("CLAUDE_CONFIG_DIR", "/elsewhere/claude")],
    )
    .await;
    let provider = model_provider_service::create_single(
        &db.conn,
        "DeepSeek",
        crate::models::model_provider::ProviderProtocol::AnthropicMessages,
        "https://api.deepseek.com/anthropic",
        "sk-ds",
    )
    .await;
    instances::update(
        &db.conn,
        &gateway,
        InstancePatch {
            provider_binding: Some(ProviderBindingColumns {
                provider_id: Some(provider.id),
                protocol: Some("anthropic_messages".to_owned()),
                model: None,
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Windows: names compare case-insensitively.
    let mut codeg = outside(&["anthropic_api_key", "Anthropic_Base_Url", "Path"]);
    codeg.case_insensitive = true;

    let launch = resolve(&db, &data_dir, "claude_code@gw", &codeg)
        .await
        .unwrap();
    assert_eq!(
        launch.env_set.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(work.as_str())
    );
    assert_eq!(
        launch.env_set.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("https://api.deepseek.com/anthropic")
    );
    assert_eq!(
        launch.env_set.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some("sk-ds")
    );
    // Removal runs first and never takes what the launch sets, in any
    // spelling; an inherited key in another spelling still goes.
    assert!(!launch.env_remove.iter().any(|name| {
        name.eq_ignore_ascii_case("ANTHROPIC_BASE_URL")
            || name.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
    }));
    assert!(launch.env_remove.contains(&"anthropic_api_key".to_owned()));
    assert!(launch.env_remove.contains(&"ANTHROPIC_API_KEY".to_owned()));
    assert!(!launch.env_remove.contains(&"Path".to_owned()));
    assert_eq!(
        launch.provider_binding,
        Some(ProviderBinding {
            provider: provider.id.to_string(),
            base_url: Some("https://api.deepseek.com/anthropic".to_owned()),
        })
    );
    // Bound to a provider, it draws on the provider's balance.
    let target = ProviderTarget {
        source: UsageSource::DeepSeek,
        provider_id: provider.id,
        provider_name: provider.name.clone(),
        host: "api.deepseek.com".to_owned(),
        api_key: "sk-ds".to_owned(),
    };
    assert_eq!(
        launch.credential_binding.as_str(),
        sources::providers::provider_report_id(&target)
    );

    // A preset of the default instance: the default instance's folder,
    // without the kind's key. Its own env never moves it; the folder's `env`
    // block moves it as it moves the default instance's.
    let alt = resolve(&db, &data_dir, "claude_code@alt", &codeg)
        .await
        .unwrap();
    assert_eq!(
        set_vars(&alt),
        vars(&[("CLAUDE_CONFIG_DIR", default_home.as_str())])
    );
    std::fs::write(
        Path::new(&default_home).join("settings.json"),
        r#"{"env":{"CLAUDE_CONFIG_DIR":"/native/claude"}}"#,
    )
    .unwrap();
    let moved = resolve(&db, &data_dir, "claude_code@alt", &codeg)
        .await
        .unwrap();
    let default = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap();
    assert_eq!(
        moved.env_set.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some("/native/claude")
    );
    assert_eq!(
        moved.env_set.get("CLAUDE_CONFIG_DIR"),
        default.env_set.get("CLAUDE_CONFIG_DIR")
    );
    assert!(alt.env_remove.contains(&"ANTHROPIC_API_KEY".to_owned()));
}

#[tokio::test]
async fn a_codex_shadow_home_shares_the_history_of_its_base() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    let solo = dir_in(&tmp, "codex-solo");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    add_instance(
        &db,
        AgentType::Codex,
        "shadow",
        AccountMode::ShareHistory,
        None,
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Codex,
        "solo",
        AccountMode::SeparateFolder,
        Some(solo.as_str()),
        None,
        &[],
    )
    .await;
    let codeg = outside(&["PATH", "OPENAI_API_KEY", CODEX_SQLITE_HOME_VAR]);

    let launch = resolve(&db, &data_dir, "codex@shadow", &codeg)
        .await
        .unwrap();
    let shadow = managed_home(&data_dir, "codex@shadow");
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("CODEX_HOME", shadow.as_str()),
            (CODEX_SQLITE_HOME_VAR, base.as_str()),
        ])
    );
    let mut expected = owned(&["--acp", "-c", "cli_auth_credentials_store=\"file\""]);
    expected.extend(on_openai());
    assert_eq!(launch.args, expected);
    for name in [
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "CODEX_API_KEY",
        "CODEX_ACCESS_TOKEN",
        "MODEL_PROVIDER",
        "CODEX_CONFIG",
    ] {
        assert!(launch.env_remove.contains(&name.to_owned()), "{name}");
    }
    assert!(!launch
        .env_remove
        .contains(&CODEX_SQLITE_HOME_VAR.to_owned()));
    assert_eq!(
        launch.home,
        BTreeMap::from([("CODEX_HOME".to_owned(), PathBuf::from(&shadow))])
    );
    // Its login is the shadow's own `auth.json`, reported by its home.
    let effective = EffectiveEnv::new(launch_env_map(&launch));
    assert_eq!(
        launch.credential_binding.as_str(),
        CodexLocation::from_env(&effective).unwrap().report_id()
    );
    assert_eq!(
        launch.credential_binding.as_str(),
        sources::report_id("codex", &shadow)
    );

    // A separate home never reads another home's databases.
    let solo_launch = resolve(&db, &data_dir, "codex@solo", &codeg)
        .await
        .unwrap();
    assert_eq!(
        solo_launch.env_set.get("CODEX_HOME").map(String::as_str),
        Some(solo.as_str())
    );
    assert!(solo_launch
        .env_remove
        .contains(&CODEX_SQLITE_HOME_VAR.to_owned()));
    let mut defined = owned(&["--acp"]);
    defined.extend(openai_defined());
    assert_eq!(solo_launch.args, defined);
    assert_ne!(solo_launch.credential_binding, launch.credential_binding);
}

/// An extension's env may move a launch to another login: its limits are
/// that one's.
#[tokio::test]
async fn a_launch_is_rebound_to_the_login_its_process_gets() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let codeg = outside(&["PATH"]);
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let mut launches = Vec::new();
    for (kind, name) in [(AgentType::Codex, "codex"), (AgentType::Pi, "pi")] {
        add_kind(&db, kind, &[]).await;
        let home = dir_in(&tmp, &format!("{name}-own"));
        let mode = AccountMode::SeparateFolder;
        add_instance(&db, kind, "own", mode, Some(home.as_str()), None, &[]).await;
        let instance = format!("{name}@own");
        launches.push(resolve(&db, &data_dir, &instance, &codeg).await.unwrap());
    }
    let codex_home = dir_in(&tmp, "codex-other");
    let pi_home = dir_in(&tmp, "pi-other");
    let pi_login = Path::new(&pi_home).join("auth.json");
    std::fs::write(
        &pi_login,
        r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":0}}"#,
    )
    .unwrap();

    let codex = launches[0].credential_binding.as_str().to_owned();
    let keyed = own_report_id("codex", "codex@own");
    for (launch, change, expected) in [
        // Nothing of its login changed: Codex reads no `OPENAI_API_KEY` over
        // its sign-in (`usage_limits::ownership`).
        (&launches[0], ("SOME_FLAG", "1"), codex.clone()),
        (&launches[0], ("OPENAI_API_KEY", "sk"), codex),
        // Another home holds another login.
        (
            &launches[0],
            ("CODEX_HOME", codex_home.as_str()),
            sources::report_id("codex", &codex_home),
        ),
        // An API key is no login Codeg reads: the instance's own id.
        (&launches[0], ("CODEX_API_KEY", "sk"), keyed),
        (
            &launches[1],
            ("PI_CODING_AGENT_DIR", pi_home.as_str()),
            sources::report_id("pi", &pi_login.display().to_string()),
        ),
    ] {
        let resolved = launch_env_map(launch);
        let mut started = resolved.clone();
        started.insert(change.0.to_owned(), change.1.to_owned());
        let mut launch = launch.clone();
        rebind_credentials(&mut launch, &resolved, &started).await;
        assert_eq!(launch.credential_binding.as_str(), expected, "{}", change.0);

        // One on a model provider stays bound to it.
        launch.provider_binding = Some(ProviderBinding {
            provider: "7".to_owned(),
            base_url: None,
        });
        let bound = CredentialBinding::new("codex:provider");
        launch.credential_binding = bound.clone();
        rebind_credentials(&mut launch, &resolved, &started).await;
        assert_eq!(launch.credential_binding, bound);
    }
}

#[tokio::test]
async fn a_pi_account_sharing_sessions_keeps_its_own_agent_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let pi_default = dir_in(&tmp, "pi-default");
    let owner = dir_in(&tmp, "pi-owner");
    let sharer = dir_in(&tmp, "pi-sharer");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::Pi,
        &[("PI_CODING_AGENT_DIR", pi_default.as_str())],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "owner",
        AccountMode::SeparateFolder,
        Some(owner.as_str()),
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "sharer",
        AccountMode::ShareHistory,
        Some(sharer.as_str()),
        Some("pi@owner"),
        &[],
    )
    .await;
    // Codeg's own environment names a session dir of its own: the owner
    // never uses it, so neither does its sharer.
    let elsewhere = dir_in(&tmp, "pi-inherited-sessions");
    let codeg = outside_with(&[
        ("PATH", "/usr/bin"),
        ("PI_CODING_AGENT_SESSION_DIR", elsewhere.as_str()),
    ]);
    let sessions = Path::new(&owner)
        .join("sessions")
        .to_string_lossy()
        .into_owned();

    let launch = resolve(&db, &data_dir, "pi@sharer", &codeg)
        .await
        .unwrap();
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("PI_CODING_AGENT_DIR", sharer.as_str()),
            ("PI_CODING_AGENT_SESSION_DIR", sessions.as_str()),
        ])
    );
    assert_eq!(
        launch.args,
        vec![
            "--acp".to_owned(),
            "--session-dir".to_owned(),
            sessions.clone()
        ]
    );
    assert_eq!(
        launch.home,
        BTreeMap::from([
            ("PI_CODING_AGENT_DIR".to_owned(), PathBuf::from(&sharer)),
            (
                "PI_CODING_AGENT_SESSION_DIR".to_owned(),
                PathBuf::from(&sessions)
            ),
        ])
    );

    // The owner's own sessions: never one an inherited variable names.
    let owner_launch = resolve(&db, &data_dir, "pi@owner", &codeg)
        .await
        .unwrap();
    assert!(owner_launch
        .env_remove
        .contains(&"PI_CODING_AGENT_SESSION_DIR".to_owned()));
    assert_eq!(
        owner_launch.home.get("PI_CODING_AGENT_SESSION_DIR"),
        Some(&PathBuf::from(&sessions))
    );

    // The owner's settings name its session dir (Pi reads `sessionDir` when
    // no variable or flag does): the sharer follows it there.
    let custom = dir_in(&tmp, "pi-owner-custom-sessions");
    std::fs::write(
        Path::new(&owner).join("settings.json"),
        serde_json::json!({ "sessionDir": custom.as_str() }).to_string(),
    )
    .unwrap();
    let launch = resolve(&db, &data_dir, "pi@sharer", &codeg)
        .await
        .unwrap();
    assert_eq!(
        launch
            .env_set
            .get("PI_CODING_AGENT_SESSION_DIR")
            .map(String::as_str),
        Some(custom.as_str())
    );
    assert_eq!(
        launch.args,
        vec!["--acp".to_owned(), "--session-dir".to_owned(), custom.clone()]
    );
    // A relative `sessionDir` puts the owner's sessions under each
    // workspace: there's no one directory to share, so the sharer is
    // refused, saying why, rather than pointed at a guess.
    std::fs::write(
        Path::new(&owner).join("settings.json"),
        r#"{"sessionDir":".pi/sessions"}"#,
    )
    .unwrap();
    let refused = resolve(&db, &data_dir, "pi@sharer", &codeg)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("pi@sharer can't share the history of pi@owner"), "{refused}");
    assert!(refused.contains("\".pi/sessions\""), "{refused}");
    assert!(refused.contains("relative to each workspace"), "{refused}");
    // The owner itself still launches: Pi keeps them under its workspace.
    assert!(resolve(&db, &data_dir, "pi@owner", &codeg).await.is_ok());
    std::fs::remove_file(Path::new(&owner).join("settings.json")).unwrap();

    // Sharing with the default instance, which does use Codeg's own session
    // dir: so does its sharer.
    add_instance(
        &db,
        AgentType::Pi,
        "with-default",
        AccountMode::ShareHistory,
        Some(dir_in(&tmp, "pi-with-default").as_str()),
        None,
        &[],
    )
    .await;
    let launch = resolve(&db, &data_dir, "pi@with-default", &codeg)
        .await
        .unwrap();
    assert_eq!(
        launch
            .env_set
            .get("PI_CODING_AGENT_SESSION_DIR")
            .map(String::as_str),
        Some(elsewhere.as_str())
    );
}

#[tokio::test]
async fn renaming_or_recolouring_an_account_keeps_its_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let default_home = dir_in(&tmp, "claude-default");
    let work = dir_in(&tmp, "claude-work");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::ClaudeCode,
        &[("CLAUDE_CONFIG_DIR", default_home.as_str())],
    )
    .await;
    let id = add_instance(
        &db,
        AgentType::ClaudeCode,
        "work",
        AccountMode::SeparateFolder,
        Some(work.as_str()),
        None,
        &[],
    )
    .await;
    let codeg = outside(&[]);

    let before = resolve(&db, &data_dir, "claude_code@work", &codeg)
        .await
        .unwrap();
    instances::update(
        &db.conn,
        &id,
        InstancePatch {
            name: Some("Renamed".to_owned()),
            color: Some(Some("#ff8800".to_owned())),
            use_as_backup: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let after = resolve(&db, &data_dir, "claude_code@work", &codeg)
        .await
        .unwrap();
    assert_eq!(before, after);
    assert_eq!(launch_fingerprint(&before), launch_fingerprint(&after));

    // What reaches the process does change it.
    instances::update(
        &db.conn,
        &id,
        InstancePatch {
            env: Some(vars(&[("DISABLE_AUTOUPDATER", "1")])),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let changed = resolve(&db, &data_dir, "claude_code@work", &codeg)
        .await
        .unwrap();
    assert_ne!(launch_fingerprint(&before), launch_fingerprint(&changed));
    let mut more_args = before.clone();
    more_args.args.push("--verbose".to_owned());
    assert_ne!(launch_fingerprint(&before), launch_fingerprint(&more_args));
}

#[tokio::test]
async fn a_turned_off_or_deleted_account_only_resolves_for_a_read() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let default_home = dir_in(&tmp, "codex-default");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::Codex,
        &[("CODEX_HOME", default_home.as_str())],
    )
    .await;
    let off = add_instance(
        &db,
        AgentType::Codex,
        "off",
        AccountMode::SeparateFolder,
        None,
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Codex,
        "on",
        AccountMode::SeparateFolder,
        None,
        None,
        &[],
    )
    .await;
    let codeg = outside(&[]);

    instances::update(
        &db.conn,
        &off,
        InstancePatch {
            enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let refused = resolve(&db, &data_dir, "codex@off", &codeg)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("turned off"), "{refused}");
    assert!(read(&db, &data_dir, "codex@off", &codeg).await.is_ok());

    instances::tombstone(&db.conn, &off).await.unwrap();
    let refused = resolve(&db, &data_dir, "codex@off", &codeg)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("was deleted"), "{refused}");
    // Its conversations are still read from its home.
    let deleted = read(&db, &data_dir, "codex@off", &codeg).await.unwrap();
    assert_eq!(
        deleted.env_set.get("CODEX_HOME").map(String::as_str),
        Some(managed_home(&data_dir, "codex@off").as_str())
    );

    assert!(resolve(&db, &data_dir, "codex@on", &codeg).await.is_ok());
    set_kind_enabled(&db, AgentType::Codex, false).await;
    let refused = resolve(&db, &data_dir, "codex@on", &codeg)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("is disabled in settings"),
        "{refused}"
    );
    assert!(read(&db, &data_dir, "codex@on", &codeg).await.is_ok());
}

/// A shadow group's shared `config.toml` as Codeg's Codex catalog writes it
/// (a provider of Codeg's own, the turns of every member that reads it sent
/// to its endpoint), with the built-in `openai` moved to a gateway as well.
const STALE_CODEX_CONFIG: &str = r#"model_provider = "codeg"
openai_base_url = "https://gateway.example/v1"

[model_providers.codeg]
name = "codeg"
base_url = "https://stale.example/v1"
wire_api = "responses"
requires_openai_auth = true
"#;

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// OpenAI's provider under Codeg's id, as every Codex launch defines it.
fn openai_defined() -> Vec<String> {
    owned(&[
        "-c",
        "model_providers.codeg-openai.name=\"OpenAI\"",
        "-c",
        "model_providers.codeg-openai.wire_api=\"responses\"",
        "-c",
        "model_providers.codeg-openai.requires_openai_auth=true",
    ])
}

/// A provider row as every Codex launch defines it while it's there, its
/// key in its own variable.
fn provider_defined(provider_id: i32, base_url: &str) -> Vec<String> {
    let id = codex_provider_id(provider_id);
    let key_var = codex_provider_key_var(provider_id);
    let mut args = Vec::new();
    for pair in [
        format!("model_providers.{id}.name=\"{id}\""),
        format!("model_providers.{id}.base_url=\"{base_url}\""),
        format!("model_providers.{id}.wire_api=\"responses\""),
        format!("model_providers.{id}.requires_openai_auth=false"),
        format!("model_providers.{id}.env_key=\"{key_var}\""),
    ] {
        args.push("-c".to_owned());
        args.push(pair);
    }
    args
}

/// A shadow group member's pick.
fn picked(provider: &str) -> Vec<String> {
    vec!["-c".to_owned(), format!("model_provider=\"{provider}\"")]
}

/// What an unbound Codex group member adds when no provider row is there:
/// OpenAI's provider under Codeg's id, which the shared file's
/// `openai_base_url` can't move.
fn on_openai() -> Vec<String> {
    let mut args = openai_defined();
    args.extend(picked("codeg-openai"));
    args
}

#[tokio::test]
async fn every_member_of_a_codex_shadow_group_picks_its_own_provider() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    let solo = dir_in(&tmp, "codex-solo");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    let shadow = add_instance(
        &db,
        AgentType::Codex,
        "shadow",
        AccountMode::ShareHistory,
        None,
        None,
        &[],
    )
    .await;
    let bound = add_instance(
        &db,
        AgentType::Codex,
        "bound",
        AccountMode::ShareHistory,
        None,
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Codex,
        "solo",
        AccountMode::SeparateFolder,
        Some(solo.as_str()),
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Codex,
        "solo-shadow",
        AccountMode::ShareHistory,
        None,
        Some("codex@solo"),
        &[],
    )
    .await;
    let shadow_home = managed_home(&data_dir, "codex@shadow");
    let bound_home = managed_home(&data_dir, "codex@bound");
    // What a shadow reads never routes it. The bases' own files name nothing.
    for home in [&shadow_home, &bound_home] {
        std::fs::create_dir_all(home).unwrap();
        std::fs::write(Path::new(home).join("config.toml"), STALE_CODEX_CONFIG).unwrap();
    }
    std::fs::write(
        Path::new(&base).join("auth.json"),
        r#"{"OPENAI_API_KEY":"sk-stale"}"#,
    )
    .unwrap();
    let provider = model_provider_service::create_single(
        &db.conn,
        "OpenRouter",
        crate::models::model_provider::ProviderProtocol::OpenaiResponses,
        "https://openrouter.ai/api/v1",
        "sk-or",
    )
    .await;
    instances::update(
        &db.conn,
        &bound,
        InstancePatch {
            provider_binding: Some(ProviderBindingColumns {
                provider_id: Some(provider.id),
                protocol: Some("openai_responses".to_owned()),
                model: None,
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut codeg = outside(&["PATH", "OPENAI_BASE_URL", "MODEL_PROVIDER"]);
    codeg.case_insensitive = cfg!(windows);
    // Every launch defines the provider row, bound to it or not.
    let or_defined = provider_defined(provider.id, "https://openrouter.ai/api/v1");
    let or_key_var = codex_provider_key_var(provider.id);
    let with_definitions = |before: &[&str], pick: &str| {
        let mut args = owned(before);
        args.extend(openai_defined());
        args.extend(or_defined.clone());
        args.extend(picked(pick));
        args
    };

    // The base: OpenAI's provider, and no key of its file's in its env.
    let base_launch = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    assert_eq!(base_launch.args, with_definitions(&["--acp"], "codeg-openai"));
    assert_eq!(
        set_vars(&base_launch),
        vars(&[("CODEX_HOME", base.as_str()), (or_key_var.as_str(), "sk-or")])
    );
    for name in ["OPENAI_BASE_URL", "OPENAI_API_KEY", "MODEL_PROVIDER"] {
        assert!(base_launch.env_remove.contains(&name.to_owned()), "{name}");
    }
    let funnel = build_runtime_env_for_agent(
        &db,
        AgentType::Codex,
        None,
        Path::new(&data_dir),
        false,
    )
    .await
    .unwrap();
    assert_eq!(funnel, launch_env_map(&base_launch));
    // Its account is the login in its own home, unless Codeg's own shell
    // hands it a key.
    let effective = EffectiveEnv::new(launch_env_map(&base_launch));
    let built_in = DiskFacts {
        codex_config_toml: Some("model_provider = \"openai\"\n".to_owned()),
        ..Default::default()
    };
    if ownership::decide(AgentType::Codex, &effective, None, &built_in)
        == Ownership::Subscription(UsageSource::Codex)
    {
        assert_eq!(
            base_launch.credential_binding.as_str(),
            sources::report_id("codex", &base)
        );
    }

    // An unbound shadow: OpenAI with its own login, whatever the file it
    // shares says (its `openai_base_url` included).
    let shadow_launch = resolve(&db, &data_dir, "codex@shadow", &codeg)
        .await
        .unwrap();
    let on_file = ["--acp", "-c", "cli_auth_credentials_store=\"file\""];
    assert_eq!(shadow_launch.args, with_definitions(&on_file, "codeg-openai"));
    assert_eq!(
        set_vars(&shadow_launch),
        vars(&[
            ("CODEX_HOME", shadow_home.as_str()),
            (CODEX_SQLITE_HOME_VAR, base.as_str()),
            (or_key_var.as_str(), "sk-or"),
        ])
    );
    assert_eq!(
        shadow_launch.credential_binding.as_str(),
        sources::report_id("codex", &shadow_home)
    );

    // A bound shadow: a provider of its own, defined on argv, its key in the
    // env only.
    let bound_launch = resolve(&db, &data_dir, "codex@bound", &codeg)
        .await
        .unwrap();
    let id = codex_provider_id(provider.id);
    assert_eq!(bound_launch.args, with_definitions(&on_file, id.as_str()));
    assert!(bound_launch.args.iter().all(|arg| !arg.contains("sk-or")));
    assert_eq!(
        set_vars(&bound_launch),
        vars(&[
            ("CODEX_HOME", bound_home.as_str()),
            (CODEX_SQLITE_HOME_VAR, base.as_str()),
            (or_key_var.as_str(), "sk-or"),
        ])
    );
    for name in ["OPENAI_BASE_URL", "OPENAI_API_KEY", "MODEL_PROVIDER"] {
        assert!(bound_launch.env_remove.contains(&name.to_owned()), "{name}");
    }
    assert!(!bound_launch.env_remove.contains(&or_key_var));
    assert_eq!(
        bound_launch.provider_binding,
        Some(ProviderBinding {
            provider: provider.id.to_string(),
            base_url: Some("https://openrouter.ai/api/v1".to_owned()),
        })
    );
    let target = ProviderTarget {
        source: UsageSource::OpenRouter,
        provider_id: provider.id,
        provider_name: provider.name.clone(),
        host: "openrouter.ai".to_owned(),
        api_key: "sk-or".to_owned(),
    };
    assert_eq!(
        bound_launch.credential_binding.as_str(),
        sources::providers::provider_report_id(&target)
    );

    // Its provider gone: refused, never on OpenAI instead.
    model_provider_service::delete(&db.conn, provider.id)
        .await
        .unwrap();
    let refused = resolve(&db, &data_dir, "codex@bound", &codeg)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("doesn't fall back to OpenAI"),
        "{refused}"
    );

    // A `CODEX_CONFIG` Codeg's own shell exports never reaches a member.
    let exported = outside(&["PATH", "CODEX_CONFIG"]);
    let launch = resolve(&db, &data_dir, "codex", &exported).await.unwrap();
    assert!(launch.env_remove.contains(&"CODEX_CONFIG".to_owned()));

    // A separate folder with a shadow of its own is a base too.
    let solo_launch = resolve(&db, &data_dir, "codex@solo", &codeg)
        .await
        .unwrap();
    let mut on_its_login = owned(&["--acp"]);
    on_its_login.extend(on_openai());
    assert_eq!(solo_launch.args, on_its_login);
    assert!(!solo_launch.env_set.contains_key("OPENAI_BASE_URL"));
    assert!(!solo_launch.env_set.contains_key(&or_key_var));

    // With its shadows deleted the base is alone again: its file routes it.
    // Its threads, and its shadows', were started on OpenAI's provider under
    // Codeg's id or on a provider row: it still defines them (picking
    // neither), so they resume.
    instances::tombstone(&db.conn, &shadow).await.unwrap();
    instances::tombstone(&db.conn, &bound).await.unwrap();
    std::fs::write(Path::new(&base).join("config.toml"), STALE_CODEX_CONFIG).unwrap();
    let kept = model_provider_service::create_single(
        &db.conn,
        "Gateway",
        crate::models::model_provider::ProviderProtocol::OpenaiResponses,
        "https://gateway.example/v1",
        "sk-gw",
    )
    .await;
    let alone = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    let mut defined = owned(&["--acp"]);
    defined.extend(openai_defined());
    defined.extend(provider_defined(kept.id, "https://gateway.example/v1"));
    assert_eq!(alone.args, defined);
    assert_eq!(
        alone
            .env_set
            .get(&codex_provider_key_var(kept.id))
            .map(String::as_str),
        Some("sk-gw")
    );
    let launch = resolve(&db, &data_dir, "codex", &exported).await.unwrap();
    assert!(!launch.env_remove.contains(&"CODEX_CONFIG".to_owned()));
    assert_eq!(
        alone.env_set.get("OPENAI_BASE_URL").map(String::as_str),
        Some("https://stale.example/v1")
    );
    assert_eq!(
        alone.env_set.get("OPENAI_API_KEY").map(String::as_str),
        Some("sk-stale")
    );
}

/// An account bound to no provider whose own `config.toml` routes it (the
/// panel's endpoint, a table of the user's, `openai_base_url`) launches the
/// same once another shares its history; so does a preset in its folder. The
/// one sharing it stays on OpenAI, on its own login.
#[tokio::test]
async fn a_group_base_its_own_file_routes_launches_as_before() {
    for config in [
        STALE_CODEX_CONFIG,
        "model_provider = \"relay\"\n\n[model_providers.relay]\nname = \"Relay\"\n\
         base_url = \"https://relay.example/v1\"\nenv_key = \"RELAY_KEY\"\n",
        "openai_base_url = \"https://relay.example/v1\"\n",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = dir_in(&tmp, "data");
        let base = dir_in(&tmp, "codex-base");
        std::fs::write(Path::new(&base).join("config.toml"), config).unwrap();
        std::fs::write(
            Path::new(&base).join("auth.json"),
            r#"{"OPENAI_API_KEY":"sk-relay"}"#,
        )
        .unwrap();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
        let add = |slug: &'static str, mode: AccountMode| {
            add_instance(&db, AgentType::Codex, slug, mode, None, None, &[])
        };
        add("alt", AccountMode::Preset).await;
        let codeg = outside(&["PATH", "OPENAI_BASE_URL"]);
        let before = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
        let alt_before = resolve(&db, &data_dir, "codex@alt", &codeg).await.unwrap();

        add("shadow", AccountMode::ShareHistory).await;
        let after = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
        assert!(after == before, "{:?}", after.args);
        let alt = resolve(&db, &data_dir, "codex@alt", &codeg).await.unwrap();
        assert!(alt == alt_before, "{:?}", alt.args);

        let shadow = resolve(&db, &data_dir, "codex@shadow", &codeg)
            .await
            .unwrap();
        assert!(shadow.args.ends_with(&picked("codeg-openai")), "{:?}", shadow.args);
        assert!(!shadow.env_set.contains_key("OPENAI_API_KEY"));
        assert!(!shadow.env_set.contains_key("OPENAI_BASE_URL"));
    }
}

/// The default account is bound to a provider, but its `config.toml` lost
/// Codeg's routing to a group that is gone: its launch picks the provider
/// itself, never the login in its folder, and still defines `codeg` for the
/// threads from before the group.
#[tokio::test]
async fn a_bound_default_whose_config_lost_its_routing_stays_on_its_provider() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    let config = Path::new(&base).join("config.toml");
    std::fs::write(&config, "model = \"mine\"\n").unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    let provider = model_provider_service::create_single(
        &db.conn,
        "Gateway",
        crate::models::model_provider::ProviderProtocol::OpenaiResponses,
        "https://gateway.example/v1",
        "sk-gw",
    )
    .await;
    let row = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Codex)
        .await
        .unwrap()
        .unwrap();
    agent_setting_service::update(
        &db.conn,
        AgentType::Codex,
        AgentSettingsUpdate {
            enabled: true,
            env_json: row.env_json,
            binding: ProviderBindingColumns {
                provider_id: Some(provider.id),
                protocol: Some("openai_responses".to_owned()),
                model: None,
            },
        },
    )
    .await
    .unwrap();
    let codeg = outside(&["PATH"]);

    let launch = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    let id = codex_provider_id(provider.id);
    assert!(launch.args.ends_with(&picked(&id)), "{:?}", launch.args);
    let old = "model_providers.codeg.base_url=\"https://gateway.example/v1\"";
    assert!(launch.args.iter().any(|arg| arg == old), "{:?}", launch.args);
    assert!(!launch.env_set.contains_key("OPENAI_API_KEY"));

    // Routed again, the file decides.
    std::fs::write(&config, STALE_CODEX_CONFIG).unwrap();
    let launch = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    let mut defined = owned(&["--acp"]);
    defined.extend(openai_defined());
    defined.extend(provider_defined(provider.id, "https://gateway.example/v1"));
    assert_eq!(launch.args, defined);
}

#[tokio::test]
async fn a_managed_provider_list_keeps_an_unbound_member_where_it_may_run() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    add_instance(
        &db,
        AgentType::Codex,
        "shadow",
        AccountMode::ShareHistory,
        None,
        None,
        &[],
    )
    .await;
    let mut codeg = outside(&["PATH"]);

    // Managed policy allows the built-in only: an unbound member picks it
    // (the policy strips the shared file's provider definitions and
    // `openai_base_url` itself), never Codeg's id, which Codex would refuse.
    codeg.allowed_providers = Some(owned(&["openai"]));
    for (instance, before) in [
        ("codex", owned(&["--acp"])),
        (
            "codex@shadow",
            owned(&["--acp", "-c", "cli_auth_credentials_store=\"file\""]),
        ),
    ] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        let mut expected = before;
        expected.extend(openai_defined());
        expected.extend(picked("openai"));
        assert_eq!(launch.args, expected, "{instance}");
    }

    // One that allows Codeg's id, or none at all: Codeg's id.
    let mut on_its_login = owned(&["--acp"]);
    on_its_login.extend(on_openai());
    codeg.allowed_providers = Some(owned(&["openai", "codeg-openai"]));
    let launch = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    assert_eq!(launch.args, on_its_login);
    codeg.allowed_providers = None;
    let launch = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    assert_eq!(launch.args, on_its_login);
}

#[tokio::test]
async fn an_added_accounts_home_is_its_own_whatever_else_names_one() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let default_home = dir_in(&tmp, "claude-default");
    let work = dir_in(&tmp, "claude-work");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::ClaudeCode,
        &[
            ("CLAUDE_CONFIG_DIR", default_home.as_str()),
            ("HOME", "/kind/home"),
            ("UserProfile", "/kind/profile"),
        ],
    )
    .await;
    add_instance(
        &db,
        AgentType::ClaudeCode,
        "work",
        AccountMode::SeparateFolder,
        Some(work.as_str()),
        None,
        &[
            ("CLAUDE_CONFIG_DIR", "/own/env"),
            ("Home", "/own/home"),
            ("DISABLE_AUTOUPDATER", "1"),
        ],
    )
    .await;
    // The account's own config names other homes in its `env` block too.
    std::fs::write(
        Path::new(&work).join("settings.json"),
        serde_json::json!({
            "env": {
                "CLAUDE_CONFIG_DIR": "/native",
                "claude_config_dir": "/native-lower",
                "HOME": "/native-home"
            }
        })
        .to_string(),
    )
    .unwrap();
    // Windows: one variable in every spelling.
    let mut codeg = outside(&["PATH", "HOME"]);
    codeg.case_insensitive = true;

    let launch = resolve(&db, &data_dir, "claude_code@work", &codeg)
        .await
        .unwrap();
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("CLAUDE_CONFIG_DIR", work.as_str()),
            ("DISABLE_AUTOUPDATER", "1"),
        ])
    );
    // The account's `HOME` is the one Codeg runs under: inherited, never
    // removed, never replaced.
    assert!(!launch.env_remove.iter().any(|name| {
        ["HOME", "USERPROFILE", "CLAUDE_CONFIG_DIR"]
            .iter()
            .any(|var| name.eq_ignore_ascii_case(var))
    }));
    assert_eq!(
        launch.home,
        BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), PathBuf::from(&work))])
    );
    let effective = EffectiveEnv::new(launch_env_map(&launch));
    assert_eq!(
        launch.credential_binding.as_str(),
        ClaudeLocation::from_env(&effective).unwrap().report_id()
    );

    // The default instance runs as its kind's env says, `HOME` included.
    let default = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap();
    assert_eq!(
        default.env_set.get("HOME").map(String::as_str),
        Some("/kind/home")
    );
}

#[tokio::test]
async fn an_added_account_of_any_kind_draws_on_no_credential_it_does_not_name() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let plain = dir_in(&tmp, "gemini-plain");
    let own = dir_in(&tmp, "gemini-own");
    let keyring = dir_in(&tmp, "gemini-keyring");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(
        &db,
        AgentType::Gemini,
        &[
            ("GEMINI_API_KEY", "kind-key"),
            ("GOOGLE_GEMINI_BASE_URL", "https://kind.example"),
            ("GEMINI_MODEL", "pro"),
        ],
    )
    .await;
    add_instance(
        &db,
        AgentType::Gemini,
        "plain",
        AccountMode::SeparateFolder,
        Some(plain.as_str()),
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Gemini,
        "own",
        AccountMode::SeparateFolder,
        Some(own.as_str()),
        None,
        &[("GOOGLE_API_KEY", "own-key")],
    )
    .await;
    let keyring_id = add_instance(
        &db,
        AgentType::Gemini,
        "keyring",
        AccountMode::SeparateFolder,
        Some(keyring.as_str()),
        None,
        &[],
    )
    .await;
    let secret_id = "agent-instance/gemini@keyring/GEMINI_API_KEY";
    instances::update(
        &db.conn,
        &keyring_id,
        InstancePatch {
            secret_refs: Some(vars(&[("GEMINI_API_KEY", secret_id)])),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut codeg = outside(&[
        "PATH",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_CLOUD_ACCESS_TOKEN",
    ]);

    // Neither the kind's key and gateway nor Codeg's own keys.
    let launch = resolve(&db, &data_dir, "gemini@plain", &codeg)
        .await
        .unwrap();
    assert_eq!(
        set_vars(&launch),
        vars(&[("GEMINI_CLI_HOME", plain.as_str()), ("GEMINI_MODEL", "pro")])
    );
    for name in GEMINI_CREDENTIAL_VARS {
        assert!(launch.env_remove.contains(&(*name).to_owned()), "{name}");
    }

    // A key of its own is the one it gets.
    let own_launch = resolve(&db, &data_dir, "gemini@own", &codeg)
        .await
        .unwrap();
    assert_eq!(
        own_launch.env_set.get("GOOGLE_API_KEY").map(String::as_str),
        Some("own-key")
    );
    assert!(!own_launch.env_remove.contains(&"GOOGLE_API_KEY".to_owned()));
    assert!(own_launch.env_remove.contains(&"GEMINI_API_KEY".to_owned()));

    // Its key is in a keyring that doesn't have it: no key, not Codeg's.
    let missing = resolve(&db, &data_dir, "gemini@keyring", &codeg)
        .await
        .unwrap();
    assert!(!missing.env_set.contains_key("GEMINI_API_KEY"));
    assert!(missing.env_remove.contains(&"GEMINI_API_KEY".to_owned()));
    codeg
        .secrets
        .insert(secret_id.to_owned(), "from-keyring".to_owned());
    let found = resolve(&db, &data_dir, "gemini@keyring", &codeg)
        .await
        .unwrap();
    assert_eq!(
        found.env_set.get("GEMINI_API_KEY").map(String::as_str),
        Some("from-keyring")
    );
    assert!(!found.env_remove.contains(&"GEMINI_API_KEY".to_owned()));
}

/// The id a launch on no login Codeg reads gets: its own instance's.
fn own_report_id(kind_wire: &str, instance: &str) -> String {
    sources::report_id(kind_wire, &format!("instance\0{instance}"))
}

#[tokio::test]
async fn a_login_is_an_accounts_only_where_its_turns_go_to_it() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let codeg = outside(&["PATH"]);

    // Gemini: the auth its settings select, and the endpoint its env names.
    add_kind(&db, AgentType::Gemini, &[]).await;
    let signed_in = dir_in(&tmp, "gemini-signed-in");
    let keyed = dir_in(&tmp, "gemini-keyed");
    for (home, selected) in [(&signed_in, "oauth-personal"), (&keyed, "gemini-api-key")] {
        let dir = Path::new(home).join(".gemini");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            serde_json::json!({ "security": { "auth": { "selectedType": selected } } })
                .to_string(),
        )
        .unwrap();
    }
    for (slug, home) in [("signed-in", &signed_in), ("keyed", &keyed)] {
        add_instance(
            &db,
            AgentType::Gemini,
            slug,
            AccountMode::SeparateFolder,
            Some(home.as_str()),
            None,
            &[],
        )
        .await;
    }
    add_instance(
        &db,
        AgentType::Gemini,
        "gateway",
        AccountMode::Preset,
        None,
        Some("gemini@signed-in"),
        &[("CODE_ASSIST_ENDPOINT", "https://gw.example")],
    )
    .await;
    let gemini_dir = Path::new(&signed_in).join(".gemini");
    for (instance, expected) in [
        (
            "gemini@signed-in",
            sources::report_id("gemini", &gemini_dir.display().to_string()),
        ),
        ("gemini@keyed", own_report_id("gemini", "gemini@keyed")),
        ("gemini@gateway", own_report_id("gemini", "gemini@gateway")),
    ] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert_eq!(launch.credential_binding.as_str(), expected, "{instance}");
    }

    // Kimi Code: a default model on a provider of its own config's.
    add_kind(&db, AgentType::KimiCode, &[]).await;
    let kimi_signed_in = dir_in(&tmp, "kimi-signed-in");
    let kimi_gateway = dir_in(&tmp, "kimi-gateway");
    std::fs::write(
        Path::new(&kimi_gateway).join("config.toml"),
        r#"default_model = "own"

[models.own]
provider = "my-gateway"
model = "m"
"#,
    )
    .unwrap();
    for (slug, home) in [("signed-in", &kimi_signed_in), ("gateway", &kimi_gateway)] {
        add_instance(
            &db,
            AgentType::KimiCode,
            slug,
            AccountMode::SeparateFolder,
            Some(home.as_str()),
            None,
            &[],
        )
        .await;
    }
    for (instance, expected) in [
        (
            "kimi_code@signed-in",
            sources::report_id("kimi", &kimi_signed_in),
        ),
        (
            "kimi_code@gateway",
            own_report_id("kimi_code", "kimi_code@gateway"),
        ),
    ] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert_eq!(launch.credential_binding.as_str(), expected, "{instance}");
    }

    // Pi: a login at all, not a provider key.
    add_kind(&db, AgentType::Pi, &[]).await;
    let pi_signed_in = dir_in(&tmp, "pi-signed-in");
    let pi_keyed = dir_in(&tmp, "pi-keyed");
    std::fs::write(
        Path::new(&pi_signed_in).join("auth.json"),
        r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":0}}"#,
    )
    .unwrap();
    std::fs::write(
        Path::new(&pi_keyed).join("auth.json"),
        r#"{"anthropic":{"type":"api_key","key":"sk-pi"}}"#,
    )
    .unwrap();
    for (slug, home) in [("signed-in", &pi_signed_in), ("keyed", &pi_keyed)] {
        add_instance(
            &db,
            AgentType::Pi,
            slug,
            AccountMode::SeparateFolder,
            Some(home.as_str()),
            None,
            &[],
        )
        .await;
    }
    let auth_file = Path::new(&pi_signed_in).join("auth.json");
    for (instance, expected) in [
        (
            "pi@signed-in",
            sources::report_id("pi", &auth_file.display().to_string()),
        ),
        ("pi@keyed", own_report_id("pi", "pi@keyed")),
    ] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert_eq!(launch.credential_binding.as_str(), expected, "{instance}");
    }
}

#[tokio::test]
async fn a_pi_launch_changes_with_the_files_pi_reads_when_it_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let agent_dir = dir_in(&tmp, "pi-work");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Pi, &[]).await;
    add_instance(
        &db,
        AgentType::Pi,
        "work",
        AccountMode::SeparateFolder,
        Some(agent_dir.as_str()),
        None,
        &[],
    )
    .await;
    let codeg = outside(&["PATH"]);
    let launch = resolve(&db, &data_dir, "pi@work", &codeg).await.unwrap();
    let bare = launch_fingerprint(&launch);

    let models = Path::new(&agent_dir).join("models.json");
    std::fs::write(
        &models,
        r#"{"providers":{"gw":{"baseUrl":"https://gw.example/v1"}}}"#,
    )
    .unwrap();
    let with_models = launch_fingerprint(&launch);
    assert_ne!(bare, with_models);
    // The same JSON written again with other whitespace changes nothing Pi
    // reads.
    std::fs::write(
        &models,
        r#"{
  "providers": {
    "gw": { "baseUrl": "https://gw.example/v1" }
  }
}
"#,
    )
    .unwrap();
    assert_eq!(launch_fingerprint(&launch), with_models);
    std::fs::write(
        models,
        r#"{"providers":{"gw":{"baseUrl":"https://other.example/v1"}}}"#,
    )
    .unwrap();
    let moved = launch_fingerprint(&launch);
    assert_ne!(moved, with_models);

    std::fs::write(
        Path::new(&agent_dir).join("settings.json"),
        r#"{"defaultProvider":"gw","defaultModel":"m"}"#,
    )
    .unwrap();
    let with_settings = launch_fingerprint(&launch);
    assert_ne!(with_settings, moved);
    // The launch resolved again is the same launch.
    let again = resolve(&db, &data_dir, "pi@work", &codeg).await.unwrap();
    assert_eq!(launch_fingerprint(&again), with_settings);
}

#[tokio::test]
async fn a_pi_sharer_reads_its_owners_tilde_against_the_owners_home() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let pi_default = dir_in(&tmp, "pi-default");
    let isolated = dir_in(&tmp, "isolated");
    let codeg_home = dir_in(&tmp, "codeg-home");
    let owner = dir_in(&tmp, "pi-owner");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    // The default instance runs under a home of its own, its sessions
    // under it.
    add_kind(
        &db,
        AgentType::Pi,
        &[
            ("PI_CODING_AGENT_DIR", pi_default.as_str()),
            (CHILD_HOME_KEY, isolated.as_str()),
            ("PI_CODING_AGENT_SESSION_DIR", "~/sessions"),
        ],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "of-default",
        AccountMode::ShareHistory,
        Some(dir_in(&tmp, "pi-of-default").as_str()),
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "owner",
        AccountMode::SeparateFolder,
        Some(owner.as_str()),
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "of-owner",
        AccountMode::ShareHistory,
        Some(dir_in(&tmp, "pi-of-owner").as_str()),
        Some("pi@owner"),
        &[],
    )
    .await;
    let codeg = outside_with(&[("PATH", "/usr/bin"), (CHILD_HOME_KEY, codeg_home.as_str())]);
    let sessions_var = |launch: &ResolvedLaunch| {
        launch
            .env_set
            .get("PI_CODING_AGENT_SESSION_DIR")
            .map(PathBuf::from)
    };

    let launch = resolve(&db, &data_dir, "pi@of-default", &codeg)
        .await
        .unwrap();
    assert_eq!(
        sessions_var(&launch),
        Some(Path::new(&isolated).join("sessions"))
    );

    // An added owner runs under Codeg's home (no env gives it another), and
    // its settings' `~` is that one, never the test runner's.
    std::fs::write(
        Path::new(&owner).join("settings.json"),
        r#"{"sessionDir":"~/owner-sessions"}"#,
    )
    .unwrap();
    let launch = resolve(&db, &data_dir, "pi@of-owner", &codeg)
        .await
        .unwrap();
    assert_eq!(
        sessions_var(&launch),
        Some(Path::new(&codeg_home).join("owner-sessions"))
    );

    // A preset on the default instance runs with the default instance's
    // selectors, verbatim (`HOME` included, `~` as written), so in its
    // sessions; an account sharing the preset's sessions reads the same ones,
    // resolved from that same env.
    add_instance(
        &db,
        AgentType::Pi,
        "preset",
        AccountMode::Preset,
        None,
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "of-preset",
        AccountMode::ShareHistory,
        Some(dir_in(&tmp, "pi-of-preset").as_str()),
        Some("pi@preset"),
        &[],
    )
    .await;
    let isolated_sessions = Path::new(&isolated).join("sessions");
    let preset = resolve(&db, &data_dir, "pi@preset", &codeg).await.unwrap();
    let default = resolve(&db, &data_dir, "pi", &codeg).await.unwrap();
    for var in [
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
        CHILD_HOME_KEY,
    ] {
        assert_eq!(preset.env_set.get(var), default.env_set.get(var), "{var}");
    }
    assert_eq!(
        preset
            .env_set
            .get("PI_CODING_AGENT_SESSION_DIR")
            .map(String::as_str),
        Some("~/sessions")
    );
    assert_eq!(
        preset.env_set.get(CHILD_HOME_KEY).map(String::as_str),
        Some(isolated.as_str())
    );
    assert_eq!(
        preset.home.get("PI_CODING_AGENT_SESSION_DIR"),
        Some(&isolated_sessions)
    );
    let sharer = resolve(&db, &data_dir, "pi@of-preset", &codeg)
        .await
        .unwrap();
    assert_eq!(sessions_var(&sharer), Some(isolated_sessions.clone()));
    let flag = [
        "--session-dir".to_owned(),
        isolated_sessions.to_string_lossy().into_owned(),
    ];
    assert!(sharer.args.ends_with(&flag), "{:?}", sharer.args);
}

#[test]
fn every_hermes_provider_variable_is_a_credential_of_hermes() {
    for provider in HERMES_PROVIDERS {
        for var in [provider.key_env_var, provider.base_url_env_var] {
            if !var.is_empty() {
                assert!(
                    HERMES_CREDENTIAL_VARS.contains(&var),
                    "{}: {var}",
                    provider.id
                );
            }
        }
    }
}

#[test]
fn a_home_variable_the_launch_leaves_alone_is_the_one_codeg_passes_on() {
    let overlay = vars(&[("PI_CODING_AGENT_DIR", "/own/pi")]);
    let codeg = vars(&[
        ("PI_CODING_AGENT_DIR", "/codeg/pi"),
        ("PI_CODING_AGENT_SESSION_DIR", "/codeg/sessions"),
        (CHILD_HOME_KEY, "/codeg/home"),
    ]);
    let passed_on = with_inherited_home_vars(AgentType::Pi, &overlay, false, |name| {
        codeg.get(name).cloned()
    });
    assert_eq!(
        passed_on,
        vars(&[
            ("PI_CODING_AGENT_DIR", "/own/pi"),
            ("PI_CODING_AGENT_SESSION_DIR", "/codeg/sessions"),
            (CHILD_HOME_KEY, "/codeg/home"),
        ])
    );
    // Codeg has none: absent, and never the test runner's own.
    let absent = with_inherited_home_vars(AgentType::Pi, &overlay, false, |_| None);
    assert_eq!(
        absent,
        vars(&[
            ("PI_CODING_AGENT_DIR", "/own/pi"),
            ("PI_CODING_AGENT_SESSION_DIR", ""),
            (CHILD_HOME_KEY, ""),
        ])
    );
    // Windows: a variable in another spelling is the same one, its value
    // kept under the name the directory rules look up.
    let home_spelled = CHILD_HOME_KEY.to_ascii_lowercase();
    let spelled = vars(&[
        ("pi_coding_agent_dir", "/own/pi"),
        ("Pi_Coding_Agent_Session_Dir", "/own/sessions"),
        (home_spelled.as_str(), "/own/home"),
        ("PATH", "/bin"),
    ]);
    let kept = with_inherited_home_vars(AgentType::Pi, &spelled, true, |_| {
        Some("/codeg".to_owned())
    });
    assert_eq!(
        kept,
        vars(&[
            ("PI_CODING_AGENT_DIR", "/own/pi"),
            ("PI_CODING_AGENT_SESSION_DIR", "/own/sessions"),
            (CHILD_HOME_KEY, "/own/home"),
            ("PATH", "/bin"),
        ])
    );
    // Several spellings: the last, the one the spawn applies, and only it.
    let twice = vars(&[
        ("Pi_Coding_Agent_Dir", "/first/pi"),
        ("pi_coding_agent_dir", "/last/pi"),
    ]);
    let kept = with_inherited_home_vars(AgentType::Pi, &twice, true, |_| None);
    assert_eq!(
        kept,
        vars(&[
            ("PI_CODING_AGENT_DIR", "/last/pi"),
            ("PI_CODING_AGENT_SESSION_DIR", ""),
            (CHILD_HOME_KEY, ""),
        ])
    );
    // A store's variable alike: Qoder's directory name.
    let qoder = with_inherited_home_vars(AgentType::Qoder, &BTreeMap::new(), false, |name| {
        (name == "QODER_CONFIG_DIR_NAME").then(|| ".qalt".to_owned())
    });
    assert_eq!(
        qoder.get("QODER_CONFIG_DIR_NAME").map(String::as_str),
        Some(".qalt")
    );
}

/// [`launch_root_dir`]'s directory, if it is one.
fn launch_root_dir_ok(
    kind: AgentType,
    root: usize,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    launch_root_dir(kind, root, env).ok()
}

#[test]
fn a_later_root_follows_its_own_variable_else_sits_under_the_home() {
    let tmp = tempfile::tempdir().unwrap();
    let pi = tmp.path().join("pi").to_string_lossy().into_owned();
    let env = vars(&[
        ("PI_CODING_AGENT_DIR", pi.as_str()),
        ("PI_CODING_AGENT_SESSION_DIR", ""),
    ]);
    assert_eq!(
        launch_root_dir_ok(AgentType::Pi, 0, &env),
        Some(PathBuf::from(&pi))
    );
    assert_eq!(
        launch_root_dir_ok(AgentType::Pi, 1, &env),
        Some(Path::new(&pi).join("sessions"))
    );
    let elsewhere = tmp.path().join("elsewhere");
    let mut moved = env.clone();
    moved.insert(
        "PI_CODING_AGENT_SESSION_DIR".to_owned(),
        elsewhere.to_string_lossy().into_owned(),
    );
    assert_eq!(launch_root_dir_ok(AgentType::Pi, 1, &moved), Some(elsewhere));
    // A relative one is under each workspace: no one directory.
    moved.insert(
        "PI_CODING_AGENT_SESSION_DIR".to_owned(),
        "relative/sessions".to_owned(),
    );
    assert_eq!(
        launch_root_dir(AgentType::Pi, 1, &moved),
        Err(RootDirError::PerWorkspace(
            "PI_CODING_AGENT_SESSION_DIR=relative/sessions is a relative path".to_owned()
        ))
    );
    // Pi's tilde rule, against the child's home.
    let child_home = tmp.path().join("child-home");
    moved.insert(
        CHILD_HOME_KEY.to_owned(),
        child_home.to_string_lossy().into_owned(),
    );
    moved.insert(
        "PI_CODING_AGENT_SESSION_DIR".to_owned(),
        "~/pi-sessions".to_owned(),
    );
    assert_eq!(
        launch_root_dir_ok(AgentType::Pi, 1, &moved),
        Some(child_home.join("pi-sessions"))
    );
    // With no variable, the agent dir's `settings.json` `sessionDir`, when it
    // names an absolute directory; under the variable.
    std::fs::create_dir_all(&pi).unwrap();
    let settings = Path::new(&pi).join("settings.json");
    let custom = tmp.path().join("custom-sessions");
    std::fs::write(
        &settings,
        serde_json::json!({ "sessionDir": custom.to_string_lossy().into_owned() }).to_string(),
    )
    .unwrap();
    assert_eq!(launch_root_dir_ok(AgentType::Pi, 1, &env), Some(custom));
    let by_variable = tmp.path().join("by-variable");
    moved.insert(
        "PI_CODING_AGENT_SESSION_DIR".to_owned(),
        by_variable.to_string_lossy().into_owned(),
    );
    assert_eq!(launch_root_dir_ok(AgentType::Pi, 1, &moved), Some(by_variable));
    // Its `~` is the child's home too.
    std::fs::write(&settings, r#"{"sessionDir":"~/from-settings"}"#).unwrap();
    let mut at_home = env.clone();
    at_home.insert(
        CHILD_HOME_KEY.to_owned(),
        child_home.to_string_lossy().into_owned(),
    );
    assert_eq!(
        launch_root_dir_ok(AgentType::Pi, 1, &at_home),
        Some(child_home.join("from-settings"))
    );
    // A relative one is under each workspace: no one directory.
    std::fs::write(settings, r#"{"sessionDir":"relative/sessions"}"#).unwrap();
    assert!(matches!(
        launch_root_dir(AgentType::Pi, 1, &env),
        Err(RootDirError::PerWorkspace(why)) if why.contains("relative/sessions")
    ));

    let dsh = tmp.path().join("dsh").to_string_lossy().into_owned();
    let env = vars(&[
        ("DSH_HOME", dsh.as_str()),
        ("DEEPSEEK_ACP_SESSIONS_ROOT", ""),
    ]);
    assert_eq!(
        launch_root_dir_ok(AgentType::DeepSeek, 1, &env),
        Some(Path::new(&dsh).join("sessions"))
    );
    // Claude Code has no second root.
    assert_eq!(launch_root_dir_ok(AgentType::ClaudeCode, 1, &env), None);
}

/// The base of a Codex shadow group picks its provider on argv: a spawn
/// resolves it through the launch resolver (`resolve_for_spawn`), which
/// carries the pick after the recipe's command, and the env the env-only
/// builder hands is that launch's env without it.
#[tokio::test]
async fn a_codex_shadow_group_base_spawns_through_the_launch_resolver() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    add_instance(
        &db,
        AgentType::Codex,
        "shadow",
        AccountMode::ShareHistory,
        None,
        None,
        &[],
    )
    .await;
    let codeg = outside(&["PATH"]);

    let launch = resolve_for_spawn_with(
        &db,
        &instance_id("codex"),
        LaunchCommand {
            program: PathBuf::from("codex-acp"),
            args: owned(&["--acp"]),
        },
        None,
        Path::new(&data_dir),
        &codeg,
    )
    .await
    .unwrap();
    assert_eq!(launch.instance, instance_id("codex"));
    assert_eq!(launch.program, PathBuf::from("codex-acp"));
    assert_eq!(launch.args.first().map(String::as_str), Some("--acp"));
    assert!(
        launch.args.ends_with(&picked("codeg-openai")),
        "{:?}",
        launch.args
    );
    assert_eq!(
        launch.env_set.get("CODEX_HOME").map(String::as_str),
        Some(base.as_str())
    );
    let env_only = launch_env_map(&launch);
    assert!(env_only
        .values()
        .all(|value| !value.contains("model_provider=")));
}

/// A spawn's command is the registry recipe's, by name only: nothing is
/// looked up on disk.
#[test]
fn a_spawn_command_is_the_recipes_by_name() {
    let codex = spawn_command(AgentType::Codex);
    assert!(!codex.program.as_os_str().is_empty());
    let claude = spawn_command(AgentType::ClaudeCode);
    assert!(!claude.program.as_os_str().is_empty());
}
