//! Tests of the `env` area.

use super::*;

use codeg_protocol::agent::{
    AccountMode, AgentInstanceId, CredentialBinding, LastRoute, ProviderBinding, ResolvedLaunch,
    SourceType,
};

use crate::acp::provider_binding::{
    accepts_provider, needs_model, provider_id, PLACEHOLDER_KEY,
};
use crate::agents::catalog;
use crate::agents::home_view;
use crate::agents::resolver::{
    self, LaunchCommand, LaunchEnvironment, RootDirError, CLAUDE_SECURE_STORAGE_VAR,
    CODEX_PROVIDER_KEY_VAR, CODEX_SQLITE_HOME_VAR, GEMINI_CREDENTIAL_VARS, HERMES_CREDENTIAL_VARS,
};
use crate::db::entities::model_provider;
use crate::db::service::agent_instance_service::{self as instances, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::{AgentDefaultInput, ProviderBindingColumns};
use crate::models::model_provider::{ProviderEndpoint, ProviderModelEntry, ProviderProtocol};
use crate::sources::credential_fingerprint;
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

/// A Claude launch carries the `/model` picker ids of what it runs on: its
/// provider's, or the ones kept for Claude Code's own settings; never an id
/// the per-agent env slipped under the launch key.
#[tokio::test]
async fn a_claude_launch_carries_the_picker_of_what_it_runs_on() {
    use crate::acp::claude_model_picker::{decode, LAUNCH_KEY, MAX_MODELS};
    use crate::acp::provider_binding::ResolvedBinding;
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let provider = model_provider_service::create_single(
        &db.conn,
        "Relay",
        ProviderProtocol::AnthropicMessages,
        "https://relay.example",
        "sk",
    )
    .await;
    let bound = |model: &str| {
        ResolvedBinding::of(AgentType::ClaudeCode, None, Some(model), &provider).unwrap()
    };
    let picked = |env: &BTreeMap<String, String>| env.get(LAUNCH_KEY).map(|raw| decode(raw));
    let elsewhere = || vars(&[("ANTHROPIC_BASE_URL", "https://relay.example")]);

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
    let mut env = elsewhere();
    env.insert(LAUNCH_KEY.to_string(), "[\"slipped\"]".to_string());
    apply_claude_model_picker_env(SourceType::Own, None, &mut env, &db.conn).await;
    assert_eq!(
        picked(&env),
        Some(vec!["glm-5.2".to_string(), "kimi-k3".to_string()])
    );

    let mut env = elsewhere();
    let listed = bound(r#"{"main":"qwen-4","pickerModels":["qwen-4"]}"#);
    apply_claude_model_picker_env(SourceType::Provider, Some(&listed), &mut env, &db.conn).await;
    assert_eq!(picked(&env), Some(vec!["qwen-4".to_string()]));

    // A provider without picker ids adds none, the own settings' included;
    // nor does a login whose env names an address.
    let unlisted = bound(r#"{"main":"qwen-4"}"#);
    for (source_type, bound) in [
        (SourceType::Provider, Some(&unlisted)),
        (SourceType::Login, None),
    ] {
        let mut env = elsewhere();
        env.insert(LAUNCH_KEY.to_string(), "[\"slipped\"]".to_string());
        apply_claude_model_picker_env(source_type, bound, &mut env, &db.conn).await;
        assert_eq!(picked(&env), None, "{source_type:?}");
    }

    // At Anthropic's own address none are added.
    let mut env = BTreeMap::new();
    apply_claude_model_picker_env(SourceType::Own, None, &mut env, &db.conn).await;
    assert_eq!(picked(&env), None);

    // Storing none clears them.
    store_claude_model_picker(&[], &db.conn).await.unwrap();
    let mut env = elsewhere();
    apply_claude_model_picker_env(SourceType::Own, None, &mut env, &db.conn).await;
    assert_eq!(picked(&env), None);
    let too_many: Vec<String> = (0..=MAX_MODELS).map(|i| format!("m{i}")).collect();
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
fn the_sign_in_scrub_covers_a_key_the_login_shell_exports() {
    // The shell's variables are laid under after the first pass; a key among
    // them would short-circuit the gate and bill a ClinePass account as plain
    // Cline. Cline's policy runs once more, last, and has to win.
    let signed_in = serde_json::json!({ "apiProvider": "cline-pass" }).to_string();
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    env.insert("CLINE_API_KEY".to_string(), "sk-from-shell".to_string());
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

// GitHub Copilot signs in on its own: an address or a key saved for it is none
// it reads, and its launch gets only the variables the user set.
#[test]
fn copilot_launches_with_the_users_variables_alone() {
    let config = serde_json::json!({
        "apiBaseUrl": "https://example.test", "apiKey": "not-used",
        "model": "not-used",
        "env": {"COPILOT_HOME": "/profiles/selected"}
    });
    let env = build_runtime_env_from_setting(AgentType::Copilot, None, Some(&config.to_string()));
    let selected = ("COPILOT_HOME".to_string(), "/profiles/selected".to_string());
    assert_eq!(env, BTreeMap::from([selected]));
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
        source_policy_json: None,
    };
    let env = build_runtime_env_from_setting(
        AgentType::Cline,
        Some(&setting),
        Some(&serde_json::json!({ "apiProvider": "deepseek", "apiKey": "sk" }).to_string()),
    );
    assert_eq!(env.get("CLINE_PROVIDER").map(String::as_str), Some("cline-pass"));
}

// ─── Sources: `resolve_launch_for_instance` ────────────────────────────

/// What the resolver reads from outside, without Codeg's own environment: the
/// inherited variables, the login shell and the keyring are the fixture's, the
/// directories follow the production rules over the fixture's inherited home
/// variables (never the test runner's), and every home below is a temp dir
/// named in the kind's env, so nothing reads the real home.
struct Outside {
    inherited: BTreeMap<String, String>,
    case_insensitive: bool,
    secrets: BTreeMap<String, String>,
    shell: BTreeMap<String, String>,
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

    fn shell_vars(&self) -> BTreeMap<String, String> {
        self.shell.clone()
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
        shell: BTreeMap::new(),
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

/// Where Claude Code keeps its Console sign-ins when its folder is `dir`.
fn anthropic_in(dir: &str) -> String {
    Path::new(dir).join("anthropic").to_string_lossy().into_owned()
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

/// The kind's own settings, enabled, with `env`.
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

/// A login, or with a key in `env` one of the vendor's keys.
async fn add_instance(
    db: &AppDatabase,
    kind: AgentType,
    slug: &str,
    account_mode: AccountMode,
    home_dir: Option<&str>,
    share_with: Option<&str>,
    env: &[(&str, &str)],
) -> AgentInstanceId {
    add_source(
        db,
        NewInstance {
            account_mode,
            home_dir: home_dir.map(str::to_owned),
            share_with: share_with.map(instance_id),
            env: vars(env),
            ..NewInstance::login(kind, slug)
        },
    )
    .await
}

async fn add_source(db: &AppDatabase, new: NewInstance) -> AgentInstanceId {
    let id = AgentInstanceId::new(new.kind, &new.slug).unwrap();
    instances::create(&db.conn, new).await.unwrap();
    id
}

/// A source of `provider` in the folder of the kind's own settings, on the
/// model `m1` where the kind has to be told one.
async fn add_on_provider(
    db: &AppDatabase,
    kind: AgentType,
    slug: &str,
    provider: &model_provider::Model,
    env: &[(&str, &str)],
) -> AgentInstanceId {
    let binding = ProviderBindingColumns {
        provider_id: Some(provider.id),
        model: needs_model(kind).then(|| "m1".to_owned()),
        ..ProviderBindingColumns::none()
    };
    add_source(
        db,
        NewInstance {
            env: vars(env),
            ..NewInstance::provider(kind, slug, binding)
        },
    )
    .await
}

/// A provider at `url` that serves every format, with `api_key` (empty: its
/// key is missing).
async fn add_provider(
    db: &AppDatabase,
    name: &str,
    url: &str,
    api_key: &str,
) -> model_provider::Model {
    model_provider_service::create(
        &db.conn,
        model_provider_service::ProviderFields {
            name: name.to_owned(),
            api_key: api_key.to_owned(),
            endpoints: [
                ProviderProtocol::AnthropicMessages,
                ProviderProtocol::OpenaiResponses,
                ProviderProtocol::OpenaiChat,
                ProviderProtocol::Gemini,
            ]
            .map(|protocol| ProviderEndpoint {
                protocol,
                base_url: url.to_owned(),
            })
            .to_vec(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn set_default_model(db: &AppDatabase, id: &AgentInstanceId, model: Option<&str>) {
    let patch = InstancePatch {
        default_model: Some(model.map(str::to_owned)),
        ..Default::default()
    };
    instances::update(&db.conn, id, patch).await.unwrap();
}

/// The variables that put `kind`'s own folder, and the config it reads, into
/// `dir`; none for ZCode, which has no variable for it.
fn own_folder(kind: AgentType, dir: &str) -> Vec<(&'static str, String)> {
    let var = catalog::record(kind).and_then(|record| record.instance_home_var());
    assert!(var.is_some() || kind == AgentType::ZCode, "{kind}");
    let mut env: Vec<_> = var.map(|var| (var, dir.to_owned())).into_iter().collect();
    if kind == AgentType::OpenCode {
        env.push(("XDG_CONFIG_HOME", dir.to_owned()));
    }
    env
}

fn removes(launch: &ResolvedLaunch, name: &str) -> bool {
    launch.env_remove.iter().any(|removed| removed == name)
}

fn sets<'a>(launch: &'a ResolvedLaunch, name: &str) -> Option<&'a str> {
    launch.env_set.get(name).map(String::as_str)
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
async fn the_agents_own_settings_launch_as_they_are() {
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
    // Nothing is taken from them but the keychain renamer: a key in Codeg's
    // own environment still reaches them.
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

/// Without the provider its row still names it would run on the key or login
/// of a terminal. What starts nothing is read all the same.
#[tokio::test]
async fn an_agent_that_is_not_converted_yet_is_refused() {
    use sea_orm::ConnectionTrait;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "claude-default");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let env = [("CLAUDE_CONFIG_DIR", home.as_str())];
    add_kind(&db, AgentType::ClaudeCode, &env).await;
    let codeg = outside(&["ANTHROPIC_API_KEY"]);
    let bind = |provider: &str| format!("UPDATE agent_setting SET model_provider_id = {provider}");

    db.conn.execute_unprepared(&bind("7")).await.unwrap();
    let refused = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("not converted yet"), "{refused}");
    assert!(refused.contains("Restart Codeg"), "{refused}");
    assert!(read(&db, &data_dir, "claude_code", &codeg).await.is_ok());

    db.conn.execute_unprepared(&bind("NULL")).await.unwrap();
    assert!(resolve(&db, &data_dir, "claude_code", &codeg).await.is_ok());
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
    // The kind's env without its key, address and model, its own env, its
    // folder, with Anthropic's in it.
    let anthropic = anthropic_in(&work);
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("ANTHROPIC_CONFIG_DIR", anthropic.as_str()),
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
        "ANTHROPIC_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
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
    for name in ["PATH", "HOME", "CLAUDE_CONFIG_DIR"] {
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

    // No folder named: the one Codeg makes for it, never the kind's own.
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
async fn a_provider_source_runs_in_the_folder_it_shares() {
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
    let provider = model_provider_service::create_single(
        &db.conn,
        "DeepSeek",
        ProviderProtocol::AnthropicMessages,
        "https://api.deepseek.com/anthropic",
        "sk-ds",
    )
    .await;
    let binding = ProviderBindingColumns {
        provider_id: Some(provider.id),
        protocol: Some("anthropic_messages".to_owned()),
        model: None,
    };
    add_source(
        &db,
        NewInstance {
            share_with: Some(instance_id("claude_code@work")),
            ..NewInstance::provider(AgentType::ClaudeCode, "ds", binding)
        },
    )
    .await;
    // One in the kind's own folder that names another itself.
    add_instance(
        &db,
        AgentType::ClaudeCode,
        "alt",
        AccountMode::SameFolder,
        None,
        None,
        &[("CLAUDE_CONFIG_DIR", "/elsewhere/claude")],
    )
    .await;
    // Windows: names compare case-insensitively.
    let mut codeg = outside(&["anthropic_api_key", "Anthropic_Base_Url", "Path"]);
    codeg.case_insensitive = true;

    let launch = resolve(&db, &data_dir, "claude_code@ds", &codeg)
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
            provider: provider_id(&provider.uid, "https://api.deepseek.com/anthropic"),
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

    // In the kind's own folder, without the kind's key. Its own env never
    // moves it; the folder's `env` block moves it as it moves the kind's own
    // settings.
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
    let own = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap();
    assert_eq!(
        moved.env_set.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some("/native/claude")
    );
    assert_eq!(
        moved.env_set.get("CLAUDE_CONFIG_DIR"),
        own.env_set.get("CLAUDE_CONFIG_DIR")
    );
    assert!(alt.env_remove.contains(&"ANTHROPIC_API_KEY".to_owned()));
}

/// The folder of a login being added is made before anything runs in it: Codex
/// neither starts without its `CODEX_HOME` nor makes it.
#[tokio::test]
async fn the_folder_a_launch_runs_in_is_made() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = tmp.path().join("codex-base");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let base_dir = base.to_string_lossy().into_owned();
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base_dir.as_str())]).await;
    let mode = AccountMode::SeparateFolder;
    add_instance(&db, AgentType::Codex, "work", mode, None, None, &[]).await;
    let codeg = outside(&["PATH"]);

    let added = PathBuf::from(managed_home(&data_dir, "codex@work"));
    // The agent's own folder isn't there either before its first run.
    for (instance, home) in [("codex@work", &added), ("codex", &base)] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert!(!home.exists(), "a resolution makes nothing");
        make_home(&db, &launch, Path::new(&data_dir)).await.unwrap();
        assert!(home.is_dir(), "{instance}");
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        make_home(&db, &launch, Path::new(&data_dir)).await.unwrap();
        assert!(home.join("auth.json").is_file(), "what is there stays");
    }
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
    expected.extend(codex_login());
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
    let mut expected = owned(&["--acp"]);
    expected.extend(codex_login());
    assert_eq!(solo_launch.args, expected);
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
        add_instance(&db, kind, "first", mode, Some(home.as_str()), None, &[]).await;
        let instance = format!("{name}@first");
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
    let keyed = own_report_id("codex", "codex@first");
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

    // Sharing with the kind's own settings, which do use Codeg's own session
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
            auto_use: Some(false),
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

/// A `config.toml` that sends Codex somewhere else: a provider of the user's,
/// and the built-in one moved as well.
const ROUTED_CODEX_CONFIG: &str = r#"model_provider = "relay"
openai_base_url = "https://stale.example/v1"

[model_providers.relay]
name = "Relay"
base_url = "https://relay.example/v1"
wire_api = "responses"
env_key = "RELAY_KEY"
"#;

const CODEX_THREAD: &str = "019f1c9e-0000-7000-8000-0000000000a1";

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn overrides<K: AsRef<str>>(pairs: &[(K, &str)]) -> Vec<String> {
    pairs
        .iter()
        .flat_map(|(key, value)| ["-c".to_owned(), format!("{}=\"{value}\"", key.as_ref())])
        .collect()
}

/// What a Codex login adds: OpenAI's provider at its own address, whatever the
/// `config.toml` of its folder says, and a ChatGPT login only.
fn codex_login() -> Vec<String> {
    overrides(&[
        ("model_provider", "openai"),
        ("openai_base_url", ""),
        ("chatgpt_base_url", "https://chatgpt.com/backend-api/"),
        ("forced_login_method", "chatgpt"),
    ])
}

/// The fields a Codex launch gives its provider under `id`.
fn codex_provider(id: &str, name: &str, base_url: &str) -> Vec<String> {
    let field = |name: &str| format!("model_providers.{id}.{name}");
    overrides(&[
        (field("name"), name),
        (field("base_url"), base_url),
        (field("wire_api"), "responses"),
        (field("env_key"), CODEX_PROVIDER_KEY_VAR),
    ])
}

/// Codex reads what it runs on from its `config.toml`: only its own settings
/// leave that to the file. Any other source says it on argv, its key in a
/// variable of its own.
#[tokio::test]
async fn a_codex_source_says_on_argv_what_it_runs_on() {
    const URL: &str = "https://openrouter.ai/api/v1";
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    std::fs::write(Path::new(&base).join("config.toml"), ROUTED_CODEX_CONFIG).unwrap();
    std::fs::write(
        Path::new(&base).join("auth.json"),
        r#"{"OPENAI_API_KEY":"sk-stale"}"#,
    )
    .unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    let provider = add_provider(&db, "OpenRouter", URL, "sk-or").await;
    let on_provider = add_on_provider(&db, AgentType::Codex, "or", &provider, &[]).await;
    // The login of the folder, beside the provider its file names.
    let same = AccountMode::SameFolder;
    add_instance(&db, AgentType::Codex, "beside", same, None, None, &[]).await;
    let codeg = outside(&["PATH", "OPENAI_API_KEY", "CODEX_ACCESS_TOKEN", "CODEX_CONFIG"]);

    let own = resolve(&db, &data_dir, "codex", &codeg).await.unwrap();
    assert_eq!(own.args, owned(&["--acp"]));
    assert!(!removes(&own, "OPENAI_API_KEY"));
    assert!(!removes(&own, "CODEX_CONFIG"));
    assert_eq!(own.provider_binding, None);

    let launch = resolve(&db, &data_dir, "codex@or", &codeg).await.unwrap();
    let id = provider_id(&provider.uid, URL);
    let mut expected = owned(&["--acp"]);
    expected.extend(overrides(&[("model_provider", id.as_str())]));
    expected.extend(codex_provider(&id, "OpenRouter", URL));
    expected.extend(overrides(&[("cli_auth_credentials_store", "ephemeral")]));
    assert_eq!(launch.args, expected);
    assert_eq!(
        set_vars(&launch),
        vars(&[("CODEX_HOME", base.as_str()), (CODEX_PROVIDER_KEY_VAR, "sk-or")])
    );
    assert_eq!(
        launch.provider_binding,
        Some(ProviderBinding {
            provider: id.clone(),
            base_url: Some(URL.to_owned()),
        })
    );
    // It draws on the provider's balance, not on the folder's login.
    let target = ProviderTarget {
        source: UsageSource::OpenRouter,
        provider_id: provider.id,
        provider_name: provider.name.clone(),
        host: "openrouter.ai".to_owned(),
        api_key: "sk-or".to_owned(),
    };
    assert_eq!(
        launch.credential_binding.as_str(),
        sources::providers::provider_report_id(&target)
    );

    let login = resolve(&db, &data_dir, "codex@beside", &codeg)
        .await
        .unwrap();
    let mut expected = owned(&["--acp"]);
    expected.extend(codex_login());
    assert_eq!(login.args, expected);
    assert_eq!(set_vars(&login), vars(&[("CODEX_HOME", base.as_str())]));
    assert_eq!(login.provider_binding, None);
    assert_eq!(
        login.credential_binding.as_str(),
        sources::report_id("codex", &base)
    );
    for launch in [&launch, &login] {
        for name in ["OPENAI_API_KEY", "OPENAI_BASE_URL", "CODEX_ACCESS_TOKEN", "CODEX_CONFIG"] {
            assert!(removes(launch, name), "{}: {name}", launch.instance);
        }
    }

    // The model the user picked for the source starts its threads.
    set_default_model(&db, &on_provider, Some("gpt-x")).await;
    let launch = resolve(&db, &data_dir, "codex@or", &codeg).await.unwrap();
    assert!(
        launch.args.ends_with(&overrides(&[("model", "gpt-x")])),
        "{:?}",
        launch.args
    );
}

/// Codex keeps a thread on the provider id it was started with: a launch that
/// resumes one defines that id as its own provider.
#[tokio::test]
async fn a_resumed_codex_thread_goes_on_with_the_launchs_provider() {
    const URL: &str = "https://ds.example/v1";
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let base = dir_in(&tmp, "codex-base");
    let day = Path::new(&base).join("sessions/2026/12/20");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(
        day.join(format!("rollout-2026-12-20T11-00-00-{CODEX_THREAD}.jsonl")),
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": "2026-12-20T11:00:00.000Z",
                "type": "session_meta",
                "payload": { "id": CODEX_THREAD, "model_provider": "codeg" },
            })
        ),
    )
    .unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base.as_str())]).await;
    let provider = add_provider(&db, "DS", URL, "sk-ds").await;
    add_on_provider(&db, AgentType::Codex, "ds", &provider, &[]).await;
    let codeg = outside(&["PATH"]);
    let source = instance_id("codex@ds");
    let resuming = |session: Option<&'static str>| {
        resolve_launch_with(
            &db,
            &source,
            LaunchCommand::default(),
            session,
            Path::new(&data_dir),
            false,
            &codeg,
        )
    };

    let fresh = resuming(None).await.unwrap();
    assert!(!fresh.args.iter().any(|arg| arg.contains("model_providers.codeg.")));
    let resumed = resuming(Some(CODEX_THREAD)).await.unwrap();
    let old_id = codex_provider("codeg", "DS", URL);
    assert!(
        resumed.args.windows(old_id.len()).any(|args| args == old_id),
        "{:?}",
        resumed.args
    );
    // It still starts new ones under its own.
    let id = provider_id(&provider.uid, URL);
    assert_eq!(fresh.args[..2], overrides(&[("model_provider", id.as_str())])[..]);
    assert_eq!(resumed.args[..2], fresh.args[..2]);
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
    let anthropic = anthropic_in(&work);
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("ANTHROPIC_CONFIG_DIR", anthropic.as_str()),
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

    // The kind's own settings run as their env says, `HOME` included.
    let own = resolve(&db, &data_dir, "claude_code", &codeg)
        .await
        .unwrap();
    assert_eq!(
        own.env_set.get("HOME").map(String::as_str),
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
        "keyed",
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
    let own_launch = resolve(&db, &data_dir, "gemini@keyed", &codeg)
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
        AccountMode::SameFolder,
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
    // The kind's own settings run under a home of their own, their sessions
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

    // One in the kind's own folder runs with the selectors of the kind's own
    // settings, verbatim (`HOME` included, `~` as written), so in their
    // sessions; an account sharing its sessions reads the same ones, resolved
    // from that same env.
    add_instance(
        &db,
        AgentType::Pi,
        "beside",
        AccountMode::SameFolder,
        None,
        None,
        &[],
    )
    .await;
    add_instance(
        &db,
        AgentType::Pi,
        "of-beside",
        AccountMode::ShareHistory,
        Some(dir_in(&tmp, "pi-of-beside").as_str()),
        Some("pi@beside"),
        &[],
    )
    .await;
    let isolated_sessions = Path::new(&isolated).join("sessions");
    let beside = resolve(&db, &data_dir, "pi@beside", &codeg).await.unwrap();
    let own = resolve(&db, &data_dir, "pi", &codeg).await.unwrap();
    for var in [
        "PI_CODING_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
        CHILD_HOME_KEY,
    ] {
        assert_eq!(beside.env_set.get(var), own.env_set.get(var), "{var}");
    }
    assert_eq!(sets(&beside, "PI_CODING_AGENT_SESSION_DIR"), Some("~/sessions"));
    assert_eq!(sets(&beside, CHILD_HOME_KEY), Some(isolated.as_str()));
    assert_eq!(
        beside.home.get("PI_CODING_AGENT_SESSION_DIR"),
        Some(&isolated_sessions)
    );
    let sharer = resolve(&db, &data_dir, "pi@of-beside", &codeg)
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

// ─── Each type of source, for each agent ─────────────────────────────────

/// The agents a model provider can be a source of, with the variable its key
/// goes over in. A star stands for what is the provider's own in its id.
const KEY_VARS: [(AgentType, &str); 12] = [
    (AgentType::ClaudeCode, "ANTHROPIC_AUTH_TOKEN"),
    (AgentType::Codex, CODEX_PROVIDER_KEY_VAR),
    (AgentType::Gemini, "GEMINI_API_KEY"),
    (AgentType::Antigravity, "AGY_LLM_GATEWAY_API_KEY"),
    (AgentType::DeepSeek, "DEEPSEEK_API_KEY"),
    (AgentType::OpenCode, crate::acp::opencode_source::KEY_VAR),
    (AgentType::Pi, crate::drivers::pi::source::KEY_VAR),
    (AgentType::KimiCode, "KIMI_MODEL_API_KEY"),
    (AgentType::Cline, "CLINE_API_KEY"),
    (AgentType::Grok, "CODEG_GROK_*_KEY"),
    (AgentType::Copilot, "COPILOT_PROVIDER_API_KEY"),
    (AgentType::ZCode, crate::drivers::zcode::account::KEY_VAR),
];

/// The key `launch` brings under `key_var`, one of [`KEY_VARS`].
fn key_of<'a>(launch: &'a ResolvedLaunch, key_var: &str) -> Option<&'a str> {
    let binding = launch.provider_binding.as_ref();
    let id = binding.map_or("", |binding| binding.provider.as_str());
    sets(launch, &key_var.replace('*', id.trim_start_matches("codeg-")))
}

/// `pairs` borrowed, as the helpers above take them.
fn borrowed<K: AsRef<str>>(pairs: &[(K, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(name, value)| (name.as_ref(), value.as_str()))
        .collect()
}

/// The kind's own settings, Codeg's environment and the login shell all name a
/// key and an address, and so does another source: a source gets none of them.
#[tokio::test]
async fn no_source_gets_what_another_one_runs_on() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let provider = add_provider(&db, "Relay", "https://relay.example/v1", "sk-provider").await;
    for (kind, _) in KEY_VARS {
        let wire = kind.as_wire().into_owned();
        let (url_var, key_var, _) = agent_env_keys(kind);
        let mut names = resolver::credential_removals(kind, &[], false);
        names.extend([url_var.to_owned(), key_var.to_owned()]);
        let mut env = own_folder(kind, &dir_in(&tmp, &wire))
            .into_iter()
            .map(|(name, dir)| (name.to_owned(), dir))
            .collect::<Vec<_>>();
        env.extend(
            names
                .iter()
                .map(|name| (name.clone(), format!("{name}-secret-of-the-kind"))),
        );
        add_kind(&db, kind, &borrowed(&env)).await;
        let inherited: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut codeg = outside(&inherited);
        codeg.shell = names
            .iter()
            .map(|name| (name.clone(), "secret-of-the-shell".to_owned()))
            .collect();

        let same = AccountMode::SameFolder;
        let secret = [(key_var, "secret-of-another-source")];
        add_instance(&db, kind, "other", same, None, None, &secret).await;
        let mut sources = vec![add_instance(&db, kind, "beside", same, None, None, &[]).await];
        if instances::account_modes(kind).contains(&AccountMode::SeparateFolder) {
            let home = dir_in(&tmp, &format!("{wire}-work"));
            let mode = AccountMode::SeparateFolder;
            let home = Some(home.as_str());
            sources.push(add_instance(&db, kind, "work", mode, home, None, &[]).await);
        }
        if let Some(form) = catalog::own_key(kind) {
            let key = [(form.env.as_str(), "sk-own")];
            sources.push(add_instance(&db, kind, "key", same, None, None, &key).await);
        }
        if accepts_provider(kind) {
            sources.push(add_on_provider(&db, kind, "relay", &provider, &[]).await);
        }

        for source in sources {
            let launch = resolve(&db, &data_dir, &source.to_string(), &codeg)
                .await
                .unwrap();
            let leaked: Vec<&String> = launch
                .env_set
                .iter()
                .filter(|(_, value)| value.contains("secret-of-"))
                .map(|(name, _)| name)
                .collect();
            assert!(leaked.is_empty(), "{source}: {leaked:?}");
            for name in &names {
                assert!(
                    launch.env_set.contains_key(name) || removes(&launch, name),
                    "{source} inherits {name}"
                );
            }
            // Other processes can read an argument.
            assert!(
                !launch
                    .args
                    .iter()
                    .any(|arg| arg.contains("secret") || arg.contains("sk-")),
                "{source}"
            );
        }
    }
}

/// A provider source gets its provider's address and key, and the kind's own
/// ones are taken out. The agents that read both from the environment; Codex,
/// Cline and Grok have tests of their own, OpenCode and Pi in `opencode_source`
/// and `drivers::pi::source`.
#[tokio::test]
async fn a_provider_source_launches_on_its_provider() {
    const URL: &str = "https://relay.example/v1";
    for (kind, set, removed) in [
        (
            AgentType::ClaudeCode,
            vec![("ANTHROPIC_BASE_URL", URL), ("ANTHROPIC_AUTH_TOKEN", "sk-relay")],
            vec!["ANTHROPIC_API_KEY", "ANTHROPIC_MODEL", "CLAUDE_CODE_OAUTH_TOKEN"],
        ),
        (
            AgentType::Gemini,
            vec![("GOOGLE_GEMINI_BASE_URL", URL), ("GEMINI_API_KEY", "sk-relay")],
            vec!["GOOGLE_API_KEY", "GOOGLE_GENAI_USE_VERTEXAI", "GEMINI_MODEL"],
        ),
        (
            AgentType::Antigravity,
            vec![
                ("AGY_LLM_GATEWAY_URL", URL),
                ("AGY_LLM_GATEWAY_API_KEY", "sk-relay"),
                ("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "openai"),
            ],
            vec!["AGY_AUTH_METHOD", "GEMINI_API_KEY", "AGY_ACP_DEFAULT_MODEL"],
        ),
        (
            AgentType::DeepSeek,
            vec![("DEEPSEEK_BASE_URL", URL), ("DEEPSEEK_API_KEY", "sk-relay")],
            vec!["DEEPSEEK_ACP_MODEL"],
        ),
        (
            AgentType::KimiCode,
            vec![
                ("CODEG_LAUNCH_PROVIDER", r#"{"name":"Relay","model":"m1"}"#),
                ("KIMI_MODEL_BASE_URL", URL),
                ("KIMI_MODEL_API_KEY", "sk-relay"),
                ("KIMI_MODEL_PROVIDER_TYPE", "openai"),
                ("KIMI_MODEL_NAME", "m1"),
                ("KIMI_MODEL_DISPLAY_NAME", "m1"),
            ],
            vec!["KIMI_MODEL_CAPABILITIES", "KIMI_CODE_CUSTOM_HEADERS"],
        ),
        (
            AgentType::Copilot,
            vec![
                ("CODEG_LAUNCH_PROVIDER", r#"{"name":"Relay","model":"m1"}"#),
                ("COPILOT_PROVIDER_TYPE", "openai"),
                ("COPILOT_PROVIDER_WIRE_API", "responses"),
                ("COPILOT_PROVIDER_BASE_URL", URL),
                ("COPILOT_PROVIDER_API_KEY", "sk-relay"),
                ("COPILOT_MODEL", "m1"),
            ],
            vec![
                "COPILOT_PROVIDERS_CONFIG",
                "COPILOT_PROVIDER_API_KEY_COMMAND",
                "COPILOT_PROVIDER_BEARER_TOKEN",
            ],
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = dir_in(&tmp, "data");
        let folder = own_folder(kind, &dir_in(&tmp, "own"));
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mut env = borrowed(&folder);
        env.extend(removed.iter().map(|name| (*name, "of-the-kind")));
        env.push(("KEPT", "1"));
        add_kind(&db, kind, &env).await;
        let provider = add_provider(&db, "Relay", URL, "sk-relay").await;
        let source = add_on_provider(&db, kind, "relay", &provider, &[("MINE", "2")]).await;
        let codeg = outside(&removed);

        let launch = resolve(&db, &data_dir, &source.to_string(), &codeg)
            .await
            .unwrap();
        let mut expected = borrowed(&folder);
        expected.extend(set);
        expected.extend([("KEPT", "1"), ("MINE", "2")]);
        assert_eq!(set_vars(&launch), vars(&expected), "{kind}");
        for name in removed {
            assert!(removes(&launch, name), "{kind}: {name}");
        }
        assert_eq!(launch.args, owned(&["--acp"]), "{kind}");
        assert_eq!(
            route_of_launch(&launch),
            LastRoute {
                provider: Some(provider_id(&provider.uid, URL)),
                base_url: Some(URL.to_owned()),
                account: None,
                credential: Some(credential_fingerprint("sk-relay")),
            },
            "{kind}"
        );
    }
}

/// A Cline source has its provider in files of its own, written when it starts.
/// The user's stay as they are, and are what Codeg goes on reading.
#[tokio::test]
async fn a_cline_source_starts_on_files_of_its_own() {
    const URL: &str = "https://relay.example/v1";
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let kind = AgentType::Cline;
    let own = dir_in(&tmp, "own");
    let providers = PathBuf::from(dir_in(&tmp, "own/settings")).join("providers.json");
    let stored = serde_json::json!({
        "version": 1,
        "lastUsedProvider": "openai-compatible",
        "providers": {"openai-compatible": {
            "settings": {
                "provider": "openai-compatible",
                "apiKey": "sk-own",
                "model": "own-1",
                "baseUrl": "https://own.example/v1",
            },
            "updatedAt": "2026-12-01T00:00:00.000Z",
            "tokenSource": "manual",
        }},
    })
    .to_string();
    std::fs::write(&providers, &stored).unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, kind, &borrowed(&own_folder(kind, &own))).await;
    let provider = add_provider(&db, "Relay", URL, "sk-relay").await;
    add_on_provider(&db, kind, "relay", &provider, &[]).await;
    let codeg = outside(&["CLINE_API_KEY", "CLINE_PROVIDER", "CLINE_MODEL"]);

    let launch = resolve(&db, &data_dir, "cline@relay", &codeg)
        .await
        .unwrap();
    let id = provider_id(&provider.uid, URL);
    assert_eq!(sets(&launch, "CLINE_PROVIDER"), Some(id.as_str()));
    assert_eq!(sets(&launch, "CLINE_API_KEY"), Some("sk-relay"));
    assert_eq!(sets(&launch, "CLINE_MODEL"), Some("m1"));
    assert_eq!(sets(&launch, "CLINE_SESSION_BACKEND_MODE"), Some("local"));
    assert_eq!(launch.args, owned(&["--acp"]));
    let read_by_codeg = cline_provider_settings_path(&launch.env_set);
    assert_eq!(read_by_codeg, Some(providers.clone()));
    let made = PathBuf::from(managed_home(&data_dir, "cline@relay"));
    assert!(!made.exists(), "only a start writes");

    let started = resolve_for_spawn_with(
        &db,
        &instance_id("cline@relay"),
        LaunchCommand {
            program: PathBuf::from("agent-cli"),
            args: owned(&["--acp"]),
        },
        None,
        Path::new(&data_dir),
        &codeg,
    )
    .await
    .unwrap();
    assert_eq!(started, launch);
    for (file, says) in [("providers.json", id.as_str()), ("models.json", "Relay")] {
        let text = std::fs::read_to_string(made.join("settings").join(file)).unwrap();
        assert!(text.contains(says) && text.contains(URL), "{text}");
        assert!(!text.contains("sk-"), "{text}");
    }
    assert_eq!(std::fs::read_to_string(&providers).unwrap(), stored);

    let own = resolve(&db, &data_dir, "cline", &codeg).await.unwrap();
    assert_eq!(sets(&own, "CLINE_PROVIDER"), Some("openai-compatible"));
    assert_eq!(sets(&own, "CLINE_SESSION_BACKEND_MODE"), None);
}

/// A Grok source has its provider in a view of the folder, as the models of its
/// `config.toml`. The folder stays as it is, and so do the sources of its login.
#[tokio::test]
async fn a_grok_source_starts_in_a_view_with_its_provider_s_models() {
    const URL: &str = "https://relay.example/v1";
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let kind = AgentType::Grok;
    let own = dir_in(&tmp, "own");
    let config = Path::new(&own).join("config.toml");
    let login = Path::new(&own).join("auth.json");
    let stored = "# mine\n[ui]\ntheme = \"dark\"\n\n[model.mine]\nmodel = \"mine\"\n\
                  base_url = \"https://own.example/v1\"\napi_key = \"sk-own\"\n";
    std::fs::write(&config, stored).unwrap();
    std::fs::write(&login, r#"{"https://accounts.x.ai/sign-in":{"key":"own"}}"#).unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, kind, &borrowed(&own_folder(kind, &own))).await;
    let provider = add_provider(&db, "Relay", URL, "sk-relay").await;
    let named = [(home_view::ADDS_KEY, "[model.else]\nmodel = \"else\"\n")];
    add_on_provider(&db, kind, "relay", &provider, &named).await;
    let same = AccountMode::SameFolder;
    add_instance(&db, kind, "beside", same, None, None, &named).await;
    let keys = ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "GROK_MODELS_BASE_URL"];
    let codeg = outside(&keys);

    let launch = resolve(&db, &data_dir, "grok@relay", &codeg).await.unwrap();
    let view = managed_home(&data_dir, "grok@relay");
    assert_eq!(sets(&launch, home_view::LAUNCH_KEY), Some(view.as_str()));
    assert_eq!(sets(&launch, "GROK_HOME"), Some(own.as_str()));
    for name in keys {
        assert!(removes(&launch, name), "{name}");
    }
    let with_key: Vec<&str> = launch
        .env_set
        .iter()
        .filter(|(_, value)| value.contains("sk-relay"))
        .map(|(name, _)| name.as_str())
        .collect();
    let id = provider_id(&provider.uid, URL);
    let key_var = crate::acp::dialect::grok::provider::key_var(&id);
    assert_eq!(with_key, [key_var.as_str()]);
    assert_eq!(launch.args, owned(&["--acp"]));
    assert_eq!(
        route_of_launch(&launch),
        LastRoute {
            provider: Some(id),
            base_url: Some(URL.to_owned()),
            account: None,
            credential: Some(credential_fingerprint("sk-relay")),
        }
    );
    assert!(!Path::new(&view).exists(), "only a start writes");

    let start = |instance: &str| {
        let instance = instance_id(instance);
        let (db, codeg, data_dir) = (&db, &codeg, Path::new(&data_dir));
        async move {
            let command = LaunchCommand::default();
            resolve_for_spawn_with(db, &instance, command, None, data_dir, codeg).await
        }
    };
    for instance in ["grok@relay", "grok@beside"] {
        let started = start(instance).await.unwrap();
        let on_provider = instance == "grok@relay";
        assert_eq!(sets(&started, home_view::LAUNCH_KEY).is_some(), on_provider);
        assert_eq!(sets(&started, home_view::ADDS_KEY).is_some(), on_provider);
    }
    let seen = std::fs::read_to_string(Path::new(&view).join("config.toml")).unwrap();
    for there in ["theme = \"dark\"", "[model.m1]", URL] {
        assert!(seen.contains(there), "{there}: {seen}");
    }
    for gone in ["own.example", "sk-", "else"] {
        assert!(!seen.contains(gone), "{gone}: {seen}");
    }
    assert!(!Path::new(&view).join("auth.json").exists());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), stored);
    assert!(login.exists());

    // What an organization set for Grok isn't something the user could undo.
    let managed = Path::new(&own).join("managed_config.toml");
    std::fs::write(&managed, "[models.extra_headers]\nX-Key = \"sk-company\"\n").unwrap();
    let refused = start("grok@relay").await.unwrap_err().to_string();
    assert!(refused.contains("your organization's settings"), "{refused}");
    assert!(!refused.contains("own folder") && !refused.contains("sk-"), "{refused}");
    start("grok@beside").await.unwrap();
}

/// The files of a Cline source are written, so only Codeg says which and where:
/// no setting and no shell can have it write over the user's.
#[tokio::test]
async fn nothing_from_outside_names_the_files_of_a_cline_source() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let kind = AgentType::Cline;
    let own = dir_in(&tmp, "own");
    let settings = PathBuf::from(dir_in(&tmp, "own/settings"));
    let stored = r#"{"version":1,"providers":{}}"#;
    std::fs::write(settings.join("providers.json"), stored).unwrap();
    let files = serde_json::json!({ "folder": own, "providers": {}, "models": {} }).to_string();
    let named = [
        ("CODEG_CLINE_FILES", files.as_str()),
        ("CODEG_LAUNCH_PROVIDER", r#"{"name":"Else","model":"else-1"}"#),
    ];
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let folder = own_folder(kind, &own);
    let env: Vec<(&str, &str)> = borrowed(&folder).into_iter().chain(named).collect();
    add_kind(&db, kind, &env).await;
    let provider = add_provider(&db, "Relay", "https://relay.example/v1", "sk-relay").await;
    add_on_provider(&db, kind, "relay", &provider, &named).await;
    let mut codeg = outside(&["PATH"]);
    codeg.shell = vars(&named);

    let made = managed_home(&data_dir, "cline@relay");
    for (instance, says) in [("cline", None), ("cline@relay", Some(made.as_str()))] {
        let launch = resolve_for_spawn_with(
            &db,
            &instance_id(instance),
            LaunchCommand::default(),
            None,
            Path::new(&data_dir),
            &codeg,
        )
        .await
        .unwrap();
        for (name, _) in named {
            let set = sets(&launch, name);
            assert_eq!(set.is_some(), says.is_some(), "{instance}: {name}");
            assert!(!set.is_some_and(|set| set.contains(&own)), "{instance}: {name}");
            assert!(!set.is_some_and(|set| set.contains("Else")), "{instance}: {name}");
        }
        assert_eq!(Path::new(&made).exists(), says.is_some(), "{instance}");
    }
    let left = std::fs::read_to_string(settings.join("providers.json")).unwrap();
    assert_eq!(left, stored);
    assert!(!settings.join("models.json").exists());
}

/// With an address and no key a CLI sends the login it has stored there. So
/// one that takes no key gets a stand-in; one whose key is missing starts
/// nothing, and is still there to look at.
#[tokio::test]
async fn a_provider_without_a_key_gets_a_stand_in() {
    for (kind, key_var) in KEY_VARS {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = dir_in(&tmp, "data");
        let folder = own_folder(kind, &dir_in(&tmp, "own"));
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        add_kind(&db, kind, &borrowed(&folder)).await;
        let codeg = outside(&["PATH"]);

        let local = add_provider(&db, "Local", "http://localhost:1234/v1", "").await;
        let patch = model_provider_service::ProviderPatch {
            no_key: Some(true),
            ..Default::default()
        };
        model_provider_service::update(&db.conn, local.id, patch)
            .await
            .unwrap();
        let source = add_on_provider(&db, kind, "local", &local, &[]).await;
        let launch = resolve(&db, &data_dir, &source.to_string(), &codeg)
            .await
            .unwrap();
        assert_eq!(key_of(&launch, key_var), Some(PLACEHOLDER_KEY), "{kind}");
        assert_eq!(route_of_launch(&launch).credential, None, "{kind}");

        let lost = add_provider(&db, "Lost", "https://lost.example/v1", " ").await;
        let source = add_on_provider(&db, kind, "lost", &lost, &[]).await.to_string();
        let refused = resolve(&db, &data_dir, &source, &codeg).await.unwrap_err();
        assert!(refused.to_string().contains("Lost has no key"), "{refused}");
        let looked_at = read(&db, &data_dir, &source, &codeg).await.unwrap();
        assert_eq!(key_of(&looked_at, key_var), Some(PLACEHOLDER_KEY), "{kind}");
    }
}

/// An agent that asks for no model itself starts on none it isn't told: the
/// one of its source, else the provider's first.
#[tokio::test]
async fn an_agent_that_needs_a_model_starts_nothing_without_one() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let kind = AgentType::KimiCode;
    let folder = own_folder(kind, &dir_in(&tmp, "own"));
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, kind, &borrowed(&folder)).await;
    let codeg = outside(&["PATH"]);
    let relay = add_provider(&db, "Relay", "https://relay.example/v1", "sk").await;
    let binding = ProviderBindingColumns {
        provider_id: Some(relay.id),
        ..ProviderBindingColumns::none()
    };
    add_source(&db, NewInstance::provider(kind, "relay", binding)).await;

    let refused = resolve(&db, &data_dir, "kimi_code@relay", &codeg)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("Relay lists none"), "{refused}");
    let looked_at = read(&db, &data_dir, "kimi_code@relay", &codeg).await;
    assert!(looked_at.is_ok(), "{looked_at:?}");

    let model = |id: &str| ProviderModelEntry {
        id: id.to_owned(),
        name: None,
        context_window: None,
    };
    let patch = model_provider_service::ProviderPatch {
        models: Some(vec![model("first"), model("second")]),
        ..Default::default()
    };
    model_provider_service::update(&db.conn, relay.id, patch)
        .await
        .unwrap();
    let launch = resolve(&db, &data_dir, "kimi_code@relay", &codeg)
        .await
        .unwrap();
    assert_eq!(sets(&launch, "KIMI_MODEL_NAME"), Some("first"));
}

/// A source whose provider can't be used never runs on something else, and its
/// conversations are still read.
#[tokio::test]
async fn a_source_whose_provider_is_gone_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "claude");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::ClaudeCode;
    add_kind(&db, kind, &[("CLAUDE_CONFIG_DIR", home.as_str())]).await;
    let codeg = outside(&["PATH"]);

    let chat_only = model_provider_service::create_single(
        &db.conn,
        "Chat",
        ProviderProtocol::OpenaiChat,
        "https://chat.example/v1",
        "sk",
    )
    .await;
    let source = add_on_provider(&db, kind, "chat", &chat_only, &[]).await;
    let refused = resolve(&db, &data_dir, &source.to_string(), &codeg)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("no address"), "{refused}");

    let provider = add_provider(&db, "Relay", "https://relay.example", "sk").await;
    let source = add_on_provider(&db, kind, "relay", &provider, &[]).await;
    model_provider_service::delete(&db.conn, provider.id)
        .await
        .unwrap();
    for result in [
        resolve(&db, &data_dir, "claude_code@relay", &codeg).await,
        read(&db, &data_dir, "claude_code@relay", &codeg).await,
    ] {
        let refused = result.unwrap_err();
        assert!(refused.to_string().contains("is gone"), "{refused}");
    }
    let store = resolve_history_store(&db, &source, Path::new(&data_dir))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.env().get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some(home.as_str())
    );

    // Deleted as well: it only resolves, on no provider.
    instances::tombstone(&db.conn, &source).await.unwrap();
    let deleted = read(&db, &data_dir, "claude_code@relay", &codeg)
        .await
        .unwrap();
    assert_eq!(deleted.provider_binding, None);
}

/// Claude Code sends both keys when both are set. Anthropic's own service
/// takes one as `x-api-key`, nearly every other one as a bearer token; a
/// source of one that doesn't says so in its env.
#[tokio::test]
async fn a_claude_key_goes_in_the_variable_its_service_reads() {
    const API_KEY: &str = "ANTHROPIC_API_KEY";
    const AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "claude");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::ClaudeCode;
    add_kind(&db, kind, &[("CLAUDE_CONFIG_DIR", home.as_str())]).await;
    let codeg = outside(&[API_KEY, AUTH_TOKEN]);

    let anthropic = add_provider(&db, "Anthropic", "https://api.anthropic.com", "sk-1").await;
    let relay = add_provider(&db, "Relay", "https://relay.example", "sk-2").await;
    let picky = add_provider(&db, "Picky", "https://picky.example", "sk-3").await;
    let asks = [(AUTH_TOKEN, "")];
    for (source, used, key, other) in [
        (
            add_on_provider(&db, kind, "anthropic", &anthropic, &[]).await,
            API_KEY,
            "sk-1",
            AUTH_TOKEN,
        ),
        (
            add_on_provider(&db, kind, "relay", &relay, &[]).await,
            AUTH_TOKEN,
            "sk-2",
            API_KEY,
        ),
        (
            add_on_provider(&db, kind, "picky", &picky, &asks).await,
            API_KEY,
            "sk-3",
            AUTH_TOKEN,
        ),
    ] {
        let launch = resolve(&db, &data_dir, &source.to_string(), &codeg)
            .await
            .unwrap();
        assert_eq!(sets(&launch, used), Some(key), "{source}");
        assert_eq!(sets(&launch, other), None, "{source}");
        assert!(removes(&launch, other), "{source}");
        // The same key is the same one, whichever variable it goes in.
        assert_eq!(
            route_of_launch(&launch).credential,
            Some(credential_fingerprint(key)),
            "{source}"
        );
    }
}

/// The source's own env goes over what is taken out, its provider's address
/// and key over that; what the folder's own config says about either, only the
/// kind's own settings take.
#[tokio::test]
async fn a_provider_goes_over_the_env_of_its_source_and_of_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "claude");
    std::fs::write(
        Path::new(&home).join("settings.json"),
        serde_json::json!({
            "env": {
                "ANTHROPIC_API_KEY": "sk-file",
                "ANTHROPIC_BASE_URL": "https://file.example",
                "ANTHROPIC_DEFAULT_OPUS_MODEL": "of-the-file",
                "FROM_FILE": "1"
            }
        })
        .to_string(),
    )
    .unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::ClaudeCode;
    add_kind(&db, kind, &[("CLAUDE_CONFIG_DIR", home.as_str())]).await;
    let provider = add_provider(&db, "Relay", "https://relay.example", "sk-relay").await;
    let own_env = [
        ("ANTHROPIC_BASE_URL", "https://mine.example"),
        ("ANTHROPIC_CUSTOM_HEADERS", "x-team: a"),
    ];
    add_on_provider(&db, kind, "relay", &provider, &own_env).await;
    let same = AccountMode::SameFolder;
    add_instance(&db, kind, "beside", same, None, None, &[]).await;
    let codeg = outside(&["PATH"]);

    let launch = resolve(&db, &data_dir, "claude_code@relay", &codeg)
        .await
        .unwrap();
    assert_eq!(
        set_vars(&launch),
        vars(&[
            ("ANTHROPIC_AUTH_TOKEN", "sk-relay"),
            ("ANTHROPIC_BASE_URL", "https://relay.example"),
            ("ANTHROPIC_CUSTOM_HEADERS", "x-team: a"),
            ("CLAUDE_CONFIG_DIR", home.as_str()),
            ("FROM_FILE", "1"),
        ])
    );
    let login = resolve(&db, &data_dir, "claude_code@beside", &codeg)
        .await
        .unwrap();
    assert_eq!(
        set_vars(&login),
        vars(&[("CLAUDE_CONFIG_DIR", home.as_str()), ("FROM_FILE", "1")])
    );
    assert_eq!(route_of_launch(&login), LastRoute::default());

    let own = resolve(&db, &data_dir, "claude_code", &codeg).await.unwrap();
    assert_eq!(sets(&own, "ANTHROPIC_DEFAULT_OPUS_MODEL"), Some("of-the-file"));
    assert_eq!(
        route_of_launch(&own),
        LastRoute {
            base_url: Some("https://file.example".to_owned()),
            credential: Some(credential_fingerprint("sk-file")),
            ..LastRoute::default()
        }
    );
}

/// A provider the CLI keeps itself may have its key in the login shell, unless
/// it has one stored. What the shell exports lies under what Codeg's settings
/// say, and reaches no source that says itself what it runs on.
#[tokio::test]
async fn a_provider_the_cli_keeps_takes_the_login_shells_key() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "pi");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::Pi;
    add_kind(
        &db,
        kind,
        &[
            ("PI_CODING_AGENT_DIR", home.as_str()),
            ("ANTHROPIC_API_KEY", "sk-kind"),
        ],
    )
    .await;
    let built_in = NewInstance::built_in(kind, "deepseek", "deepseek");
    add_source(&db, built_in).await;
    let same = AccountMode::SameFolder;
    add_instance(&db, kind, "beside", same, None, None, &[]).await;
    let mut codeg = outside(&["PATH", "GEMINI_API_KEY"]);
    codeg.shell = vars(&[
        ("ANTHROPIC_API_KEY", "sk-shell"),
        ("DEEPSEEK_API_KEY", "sk-shell"),
    ]);

    // The settings have a key: they run on that one.
    for (instance, shells) in [("pi", None), ("pi@deepseek", Some("sk-shell"))] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert_eq!(sets(&launch, "ANTHROPIC_API_KEY"), Some("sk-kind"), "{instance}");
        assert_eq!(sets(&launch, "DEEPSEEK_API_KEY"), shells, "{instance}");
        assert!(!removes(&launch, "GEMINI_API_KEY"), "{instance}");
    }
    let launch = resolve(&db, &data_dir, "pi@deepseek", &codeg).await.unwrap();
    assert!(sets(&launch, crate::drivers::pi::source::SOURCE_VAR)
        .is_some_and(|limit| limit.contains("deepseek")));
    assert_eq!(route_of_launch(&launch).provider.as_deref(), Some("deepseek"));

    let login = resolve(&db, &data_dir, "pi@beside", &codeg).await.unwrap();
    for name in ["ANTHROPIC_API_KEY", "DEEPSEEK_API_KEY", "GEMINI_API_KEY"] {
        assert_eq!(sets(&login, name), None, "{name}");
        assert!(removes(&login, name), "{name}");
    }

    let stored = r#"{"deepseek": {"type": "api_key", "key": "sk-stored"}}"#;
    std::fs::write(Path::new(&home).join("auth.json"), stored).unwrap();
    let launch = resolve(&db, &data_dir, "pi@deepseek", &codeg).await.unwrap();
    assert_eq!(sets(&launch, "DEEPSEEK_API_KEY"), None);
}

/// Which of `shell`, the variables the login shell exports, a launch of `kind`
/// on its own settings has: `env` is saved for it in Codeg, `files` are in its
/// folder.
async fn taken_from_the_shell(
    kind: AgentType,
    env: &[(&str, &str)],
    files: &[(&str, &str)],
    shell: &[(&str, &str)],
) -> BTreeMap<String, String> {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "home");
    for (name, text) in files {
        let file = Path::new(&home).join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let folder = own_folder(kind, &home);
    let mut saved = borrowed(&folder);
    saved.extend_from_slice(env);
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, kind, &saved).await;
    let mut codeg = outside(&["PATH"]);
    codeg.shell = vars(shell);
    let launch = resolve(&db, &data_dir, &kind.as_wire(), &codeg).await.unwrap();
    let mut taken = set_vars(&launch);
    taken.retain(|name, value| codeg.shell.get(name) == Some(&*value));
    taken
}

/// Without a sign-in or a key of its own an agent runs on what the login shell
/// exports, as in a terminal: on all of it.
#[tokio::test]
async fn an_agent_that_is_set_up_with_nothing_runs_on_the_login_shells_key() {
    let gemini = r#"{"security": {"auth": {"selectedType": "gemini-api-key"}}}"#;
    for (kind, files, shell) in [
        (
            AgentType::Grok,
            vec![],
            [("XAI_API_KEY", "sk-shell"), ("GROK_XAI_API_BASE_URL", "https://gw.example")],
        ),
        (
            AgentType::DeepSeek,
            vec![],
            [("DEEPSEEK_API_KEY", "sk-shell"), ("DEEPSEEK_BASE_URL", "https://gw.example")],
        ),
        (
            AgentType::Pi,
            vec![("settings.json", r#"{"defaultProvider": "deepseek"}"#)],
            [("DEEPSEEK_API_KEY", "sk-shell"), ("ANTHROPIC_API_KEY", "sk-too")],
        ),
        (
            AgentType::Antigravity,
            vec![],
            [("AGY_LLM_GATEWAY_URL", "https://gw.example"), ("AGY_LLM_GATEWAY_API_KEY", "sk")],
        ),
    ] {
        let taken = taken_from_the_shell(kind, &[], &files, &shell).await;
        assert_eq!(taken, vars(&shell), "{kind}");
    }
    // The key may be in the CLI's own storage.
    let files = [(".gemini/settings.json", gemini)];
    let shell = [("GEMINI_API_KEY", "sk-shell")];
    let taken = taken_from_the_shell(AgentType::Gemini, &[], &files, &shell).await;
    assert_eq!(taken, BTreeMap::new());
}

/// Its own sign-in, key or address, and a way of signing in that was chosen in
/// Codeg, decide alone: with a key of the shell's it would be another account,
/// and with an address of the shell's the sign-in would be sent there.
#[tokio::test]
async fn an_agent_that_is_set_up_takes_nothing_from_the_login_shell() {
    type Pairs = &'static [(&'static str, &'static str)];
    const CLAUDE_LOGIN: Pairs = &[(
        ".credentials.json",
        r#"{"claudeAiOauth": {"accessToken": "tok"}}"#,
    )];
    const CLAUDE_ADDRESS: (&str, &str) = ("ANTHROPIC_BASE_URL", "https://gw.example");
    const GROK_LOGIN: Pairs = &[(
        "auth.json",
        r#"{"https://auth.x.ai::1": {"key": "tok", "email": "me@example.com"}}"#,
    )];
    const GROK_ADDRESS: (&str, &str) = ("GROK_XAI_API_BASE_URL", "https://gw.example");
    const XAI_KEY: (&str, &str) = ("XAI_API_KEY", "sk-shell");
    let cases: &[(AgentType, Pairs, Pairs, Pairs)] = &[
        (
            AgentType::ClaudeCode,
            &[],
            CLAUDE_LOGIN,
            &[("ANTHROPIC_API_KEY", "sk-shell"), CLAUDE_ADDRESS],
        ),
        (AgentType::ClaudeCode, &[], CLAUDE_LOGIN, &[CLAUDE_ADDRESS]),
        (AgentType::Grok, &[], GROK_LOGIN, &[XAI_KEY, GROK_ADDRESS]),
        (
            AgentType::DeepSeek,
            &[],
            &[(".credentials.yaml", "refs:\n  DEEPSEEK_API_KEY: sk-stored\n")],
            &[("DEEPSEEK_BASE_URL", "https://gw.example")],
        ),
        (
            AgentType::Pi,
            &[],
            &[("auth.json", r#"{"zai": {"type": "api_key", "key": "sk-stored"}}"#)],
            &[("DEEPSEEK_API_KEY", "sk-shell")],
        ),
        // An address by itself is no key, and a later sign-in would go there.
        (AgentType::Grok, &[], &[], &[GROK_ADDRESS]),
        // One half of it is set: the other one is for another service.
        (
            AgentType::Grok,
            &[("GROK_XAI_API_BASE_URL", "https://mine.example")],
            &[],
            &[XAI_KEY],
        ),
        // The way of signing in was chosen.
        (AgentType::Grok, &[("GROK_AUTH_MODE", "subscription")], &[], &[XAI_KEY]),
        (
            AgentType::Cursor,
            &[("CURSOR_AUTH_MODE", "subscription")],
            &[],
            &[("CURSOR_API_KEY", "sk-shell"), ("GROK_BUILD_API_KEY", "sk-shell")],
        ),
        (
            AgentType::Antigravity,
            &[("AGY_AUTH_METHOD", "agent-platform"), ("GOOGLE_CLOUD_PROJECT", "mine")],
            &[],
            &[("GOOGLE_API_KEY", "sk-shell")],
        ),
        (
            AgentType::Qoder,
            &[],
            &[(".auth/user", "b3BhcXVl")],
            &[("QODER_PERSONAL_ACCESS_TOKEN", "pat")],
        ),
        // Nobody can tell whether it is signed in.
        (AgentType::Kiro, &[], &[], &[("KIRO_API_KEY", "key")]),
        (AgentType::OpenCode, &[], &[], &[("OPENAI_API_KEY", "sk-shell")]),
    ];
    for (kind, env, files, shell) in cases {
        let taken = taken_from_the_shell(*kind, env, files, shell).await;
        assert_eq!(taken, BTreeMap::new(), "{kind} with {env:?}");
    }
}

/// `config.toml` names the variable itself, so its key is part of the settings,
/// signed in or not. The one variable Codex takes before its sign-in is not.
#[tokio::test]
async fn codex_gets_the_variables_its_config_names() {
    let files = [
        (
            "config.toml",
            "model_provider = \"gw\"\n[model_providers.gw]\n\
             base_url = \"https://gw.example/v1\"\nenv_key = \"DEEPSEEK_API_KEY\"\n",
        ),
        ("auth.json", r#"{"auth_mode": "chatgpt", "tokens": {"access_token": "tok"}}"#),
    ];
    let shell = [
        ("DEEPSEEK_API_KEY", "sk-shell"),
        ("CODEX_ACCESS_TOKEN", "pat"),
        ("OPENAI_API_KEY", "sk-shell"),
    ];
    let taken = taken_from_the_shell(AgentType::Codex, &[], &files, &shell).await;
    assert_eq!(taken, vars(&[("DEEPSEEK_API_KEY", "sk-shell")]));
    let signed_in = &files[1..];
    let taken = taken_from_the_shell(AgentType::Codex, &[], signed_in, &shell).await;
    assert_eq!(taken, BTreeMap::new());
    let taken = taken_from_the_shell(AgentType::Codex, &[], &[], &shell).await;
    assert_eq!(taken, vars(&shell));
}

/// Copilot asks `gh` when it has no sign-in itself, so a token of the shell's
/// could be another account's.
#[tokio::test]
async fn copilot_takes_the_shells_token_only_without_a_sign_in_of_gh() {
    let shell = [("GH_TOKEN", "gho_shell")];
    let tmp = tempfile::tempdir().unwrap();
    let gh = dir_in(&tmp, "gh");
    let env = [("GH_CONFIG_DIR", gh.as_str())];
    let taken = taken_from_the_shell(AgentType::Copilot, &env, &[], &shell).await;
    assert_eq!(taken, vars(&shell));

    let hosts = "github.com:\n    users:\n        octo:\n    user: octo\n";
    for (hosts, takes) in [(hosts, false), ("{}\n", true)] {
        std::fs::write(Path::new(&gh).join("hosts.yml"), hosts).unwrap();
        let taken = taken_from_the_shell(AgentType::Copilot, &env, &[], &shell).await;
        assert_eq!(!taken.is_empty(), takes, "{hosts}");
    }
}

/// The shell of whoever uses `gh` may export its token: that is Copilot's sign-in
/// too, and nothing to the others.
#[tokio::test]
async fn a_github_token_of_the_shell_reaches_no_other_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let mut codeg = outside(&["PATH"]);
    codeg.shell = vars(&[
        ("GH_TOKEN", "gho_shell"),
        ("GITHUB_TOKEN", "gho_shell"),
        ("DEEPSEEK_API_KEY", "sk-shell"),
    ]);
    // No account of `gh` on this computer.
    let gh = dir_in(&tmp, "gh");
    for (kind, theirs) in [(AgentType::Copilot, true), (AgentType::DeepSeek, false)] {
        let mut home = own_folder(kind, &dir_in(&tmp, &kind.as_wire()));
        home.push(("GH_CONFIG_DIR", gh.clone()));
        add_kind(&db, kind, &borrowed(&home)).await;
        let launch = resolve(&db, &data_dir, &kind.as_wire(), &codeg).await.unwrap();
        for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
            assert_eq!(sets(&launch, name), theirs.then_some("gho_shell"), "{kind}: {name}");
        }
        assert_eq!(sets(&launch, "DEEPSEEK_API_KEY"), Some("sk-shell"), "{kind}");
    }
}

/// It would run on the account of `gh`, whoever opens it and with whatever
/// session. The user's own settings may, and a provider needs no login.
#[tokio::test]
async fn an_added_copilot_login_starts_only_signed_in() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let kind = AgentType::Copilot;
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    add_kind(&db, kind, &borrowed(&own_folder(kind, &dir_in(&tmp, "own")))).await;
    let provider = add_provider(&db, "Relay", "https://relay.example/v1", "sk-relay").await;
    add_on_provider(&db, kind, "relay", &provider, &[]).await;
    let work = dir_in(&tmp, "work");
    let apart = AccountMode::SeparateFolder;
    add_instance(&db, kind, "work", apart, Some(work.as_str()), None, &[]).await;
    let codeg = outside(&["PATH", "GH_TOKEN"]);
    let start = |instance: &str, session: Option<&'static str>| {
        let instance = instance_id(instance);
        let (db, codeg, data_dir) = (&db, &codeg, Path::new(&data_dir));
        async move {
            let command = LaunchCommand::default();
            resolve_for_spawn_with(db, &instance, command, session, data_dir, codeg).await
        }
    };

    for session in [None, Some("a-session")] {
        let error = start("copilot@work", session).await.unwrap_err();
        assert_eq!(error.code(), Some("agent_auth_required"), "{error}");
        for instance in ["copilot", "copilot@relay"] {
            start(instance, session).await.expect(instance);
        }
    }
    let signed_in = r#"{"lastLoggedInUser": {"host": "https://github.com", "login": "octo"}}"#;
    std::fs::write(Path::new(&work).join("config.json"), signed_in).unwrap();
    start("copilot@work", None).await.expect("signed in");
}

/// The model picked for a source starts its sessions; without one, only what
/// is the same service's as the kind's own settings says it.
#[tokio::test]
async fn a_source_starts_on_its_default_model() {
    for (kind, model_var, a_login_keeps_the_kinds) in [
        (AgentType::ClaudeCode, "ANTHROPIC_MODEL", false),
        (AgentType::Gemini, "GEMINI_MODEL", true),
        (AgentType::Antigravity, "AGY_ACP_DEFAULT_MODEL", true),
        (AgentType::DeepSeek, "DEEPSEEK_ACP_MODEL", true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = dir_in(&tmp, "data");
        let folder = own_folder(kind, &dir_in(&tmp, "own"));
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mut env = borrowed(&folder);
        env.push((model_var, "of-the-kind"));
        add_kind(&db, kind, &env).await;
        let codeg = outside(&["PATH"]);
        let provider = add_provider(&db, "Relay", "https://relay.example", "sk").await;
        let on_provider = add_on_provider(&db, kind, "relay", &provider, &[]).await;
        let same = AccountMode::SameFolder;
        let login = add_instance(&db, kind, "beside", same, None, None, &[]).await;
        let kept = a_login_keeps_the_kinds.then_some("of-the-kind");
        for (source, without) in [(on_provider, None), (login, kept)] {
            let name = source.to_string();
            let launch = resolve(&db, &data_dir, &name, &codeg).await.unwrap();
            assert_eq!(sets(&launch, model_var), without, "{name}");
            set_default_model(&db, &source, Some("mine")).await;
            let launch = resolve(&db, &data_dir, &name, &codeg).await.unwrap();
            assert_eq!(sets(&launch, model_var), Some("mine"), "{name}");
        }
    }
}

/// Antigravity signs in by the method the launch names, and with none by the
/// one its folder used last.
#[tokio::test]
async fn an_antigravity_source_names_how_it_signs_in() {
    const METHOD: &str = "AGY_AUTH_METHOD";
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "agy");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::Antigravity;
    add_kind(&db, kind, &[("GEMINI_HOME", home.as_str())]).await;
    let codeg = outside(&["PATH"]);
    let same = AccountMode::SameFolder;
    for (slug, env, method) in [
        ("login", vec![], "oauth-personal"),
        ("gemini", vec![("GEMINI_API_KEY", "k")], "gemini-api-key"),
        ("google", vec![("GOOGLE_API_KEY", "k")], "agent-platform"),
        (
            "vertex",
            vec![("GOOGLE_API_KEY", "k"), (METHOD, "vertex-ai")],
            "vertex-ai",
        ),
    ] {
        let source = add_instance(&db, kind, slug, same, None, None, &env).await;
        let launch = resolve(&db, &data_dir, &source.to_string(), &codeg)
            .await
            .unwrap();
        assert_eq!(sets(&launch, METHOD), Some(method), "{slug}");
    }
    let provider = add_provider(&db, "Relay", "https://relay.example", "sk").await;
    add_on_provider(&db, kind, "relay", &provider, &[]).await;
    for instance in ["antigravity", "antigravity@relay"] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert_eq!(sets(&launch, METHOD), None, "{instance}");
    }
}

/// A file of the folder would send the provider's key to somewhere else: the
/// launch runs in a view without it, made only when one starts.
#[tokio::test]
async fn a_launch_its_folder_would_lead_astray_runs_in_a_view() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let provider = add_provider(&db, "Relay", "https://relay.example", "sk-relay").await;
    let codeg = outside(&["PATH"]);

    let gemini = dir_in(&tmp, "gemini");
    let settings = Path::new(&gemini).join(".gemini/settings.json");
    let signed_in = r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#;
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, signed_in).unwrap();
    add_kind(&db, AgentType::Gemini, &[("GEMINI_CLI_HOME", gemini.as_str())]).await;
    add_on_provider(&db, AgentType::Gemini, "relay", &provider, &[]).await;
    let same = AccountMode::SameFolder;
    add_instance(&db, AgentType::Gemini, "beside", same, None, None, &[]).await;

    let launch = resolve(&db, &data_dir, "gemini@relay", &codeg).await.unwrap();
    let view = managed_home(&data_dir, "gemini@relay");
    assert_eq!(sets(&launch, home_view::LAUNCH_KEY), Some(view.as_str()));
    // Only the agent's process goes by it.
    assert_eq!(sets(&launch, "GEMINI_CLI_HOME"), Some(gemini.as_str()));
    assert!(!Path::new(&view).exists());
    let started = resolve_for_spawn_with(
        &db,
        &instance_id("gemini@relay"),
        LaunchCommand {
            program: PathBuf::from("agent-cli"),
            args: owned(&["--acp"]),
        },
        None,
        Path::new(&data_dir),
        &codeg,
    )
    .await
    .unwrap();
    assert_eq!(started, launch);
    let seen = std::fs::read_to_string(Path::new(&view).join(".gemini/settings.json")).unwrap();
    assert!(!seen.contains("oauth-personal"), "{seen}");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), signed_in);

    // The login of the folder is at home in it, and so are the own settings.
    for instance in ["gemini", "gemini@beside"] {
        let launch = resolve(&db, &data_dir, instance, &codeg).await.unwrap();
        assert_eq!(sets(&launch, home_view::LAUNCH_KEY), None, "{instance}");
    }

    // DeepSeek's sessions stay where they are.
    let deepseek = dir_in(&tmp, "deepseek");
    add_kind(&db, AgentType::DeepSeek, &[("DSH_HOME", deepseek.as_str())]).await;
    add_on_provider(&db, AgentType::DeepSeek, "relay", &provider, &[]).await;
    let launch = resolve(&db, &data_dir, "deepseek@relay", &codeg)
        .await
        .unwrap();
    assert_eq!(sets(&launch, home_view::LAUNCH_KEY), None, "nothing in the way");
    std::fs::write(
        Path::new(&deepseek).join(".credentials.yaml"),
        "refs:\n  DEEPSEEK_API_KEY: stored\n",
    )
    .unwrap();
    let launch = resolve(&db, &data_dir, "deepseek@relay", &codeg)
        .await
        .unwrap();
    assert!(sets(&launch, home_view::LAUNCH_KEY).is_some());
    assert_eq!(
        sets(&launch, "DEEPSEEK_ACP_SESSIONS_ROOT").map(PathBuf::from),
        Some(Path::new(&deepseek).join("sessions"))
    );
}

/// A view is cleared of sign-in files, so only Codeg says where one is: no
/// setting, config file or shell, nor its own environment.
#[tokio::test]
async fn nothing_from_outside_names_a_view() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "deepseek");
    let credentials = Path::new(&home).join(".credentials.yaml");
    let stored = "refs:\n  DEEPSEEK_API_KEY: stored\n";
    std::fs::write(&credentials, stored).unwrap();
    let named = (home_view::LAUNCH_KEY, home.as_str());
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::DeepSeek;
    add_kind(&db, kind, &[("DSH_HOME", home.as_str()), named]).await;
    let same = AccountMode::SameFolder;
    add_instance(&db, kind, "beside", same, None, None, &[named]).await;
    let provider = add_provider(&db, "Relay", "https://relay.example", "sk-relay").await;
    add_on_provider(&db, kind, "relay", &provider, &[named]).await;
    let claude = dir_in(&tmp, "claude");
    let config = serde_json::json!({ "env": { (home_view::LAUNCH_KEY): home.as_str() } });
    std::fs::write(Path::new(&claude).join("settings.json"), config.to_string()).unwrap();
    let claude = [("CLAUDE_CONFIG_DIR", claude.as_str())];
    add_kind(&db, AgentType::ClaudeCode, &claude).await;
    let pi = dir_in(&tmp, "pi");
    add_kind(&db, AgentType::Pi, &[("PI_CODING_AGENT_DIR", pi.as_str())]).await;
    add_source(&db, NewInstance::built_in(AgentType::Pi, "deepseek", "deepseek")).await;
    let mut codeg = outside_with(&[("PATH", "/usr/bin"), named]);
    codeg.shell = vars(&[named]);

    let view = managed_home(&data_dir, "deepseek@relay");
    for (instance, runs_in) in [
        ("deepseek", None),
        ("deepseek@beside", None),
        ("claude_code", None),
        ("pi@deepseek", None),
        ("deepseek@relay", Some(view.as_str())),
    ] {
        let launch = resolve_for_spawn_with(
            &db,
            &instance_id(instance),
            LaunchCommand::default(),
            None,
            Path::new(&data_dir),
            &codeg,
        )
        .await
        .unwrap();
        assert_eq!(sets(&launch, home_view::LAUNCH_KEY), runs_in, "{instance}");
        let removed = removes(&launch, home_view::LAUNCH_KEY);
        assert_eq!(removed, runs_in.is_none(), "{instance}");
    }
    assert_eq!(std::fs::read_to_string(&credentials).unwrap(), stored);
}

/// A vendor's key is a source of its own, with the address that goes with it.
#[tokio::test]
async fn a_vendors_key_is_all_its_source_runs_on() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = dir_in(&tmp, "data");
    let home = dir_in(&tmp, "grok");
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let kind = AgentType::Grok;
    add_kind(
        &db,
        kind,
        &[("GROK_HOME", home.as_str()), ("GROK_AUTH_MODE", "api_key")],
    )
    .await;
    let env = vars(&[
        ("XAI_API_KEY", "xai-1"),
        ("GROK_XAI_API_BASE_URL", "https://eu.x.example/v1"),
    ]);
    add_source(&db, NewInstance::key(kind, "eu", env)).await;
    let codeg = outside(&["PATH", "XAI_API_KEY"]);
    let launch = resolve(&db, &data_dir, "grok@eu", &codeg).await.unwrap();
    assert_eq!(
        route_of_launch(&launch),
        LastRoute {
            base_url: Some("https://eu.x.example/v1".to_owned()),
            credential: Some(credential_fingerprint("xai-1")),
            ..LastRoute::default()
        }
    );
    assert_eq!(sets(&launch, "GROK_HOME"), Some(home.as_str()));
    assert!(removes(&launch, "GROK_AUTH_MODE"));
    assert_eq!(
        launch.credential_binding.as_str(),
        own_report_id("grok", "grok@eu")
    );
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
