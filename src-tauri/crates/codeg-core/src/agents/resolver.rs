//! Instance → [`ResolvedLaunch`] (DESIGN §5, §5A, §16.2, §16.8): the one
//! resolution every spawn of an agent CLI goes through, and that sign-in,
//! usage reads, the settings page and option probes read too.
//!
//! It overlays the instance on its kind:
//!
//! - **The default instance** (`"<kind>"`) is the kind's `agent_setting` row
//!   as it always was: its env, its provider binding, its home as the kind's
//!   env and Codeg's own environment name it (so the default Claude instance
//!   leaves `CLAUDE_CONFIG_DIR` unset). Nothing is set or removed for it but
//!   `CLAUDE_SECURESTORAGE_CONFIG_DIR` (below) and, when it is the base of a
//!   Codex shadow home, its provider routing (below).
//! - **An added instance** (`"<kind>@<slug>"`, an `agent_instance` row) runs in
//!   its own home through the kind's own home variable (`CLAUDE_CONFIG_DIR`,
//!   `CODEX_HOME`, `PI_CODING_AGENT_DIR`, …: the catalog's `home_vars`): the
//!   folder the user typed, exactly as stored, or one Codeg makes under the
//!   data dir ([`managed_home_dir`]). A preset runs in the home of the
//!   instance it shares with; on the default instance's, its home selectors
//!   (home and store variables, `HOME`, `USERPROFILE`) are the default
//!   instance's, verbatim: the kind env's, set or unset, and what the env
//!   funnel makes of them from the same config file. Otherwise the home is
//!   the resolver's alone: no env (the kind's, the instance's, the agent's
//!   own config file) sets its variables, the variables that would move it
//!   or a store in it (the catalog's `store_vars`), or `HOME`, in any
//!   spelling. A home is never mirrored, and an added instance never falls
//!   back to the default directory: a later root's variable that would
//!   outrank its home is removed. It inherits the kind's env without the
//!   credential and routing variables, lays its own env, keyring secrets and
//!   provider binding over it, and its child never inherits a credential or
//!   routing variable of its kind from Codeg ([`credential_removals`], the
//!   kind's credential slots); what its own configuration sets still
//!   applies, since removal runs before `env_set`.
//! - **Shared history** (§5A): a Codex shadow home runs with
//!   `CODEX_SQLITE_HOME` at its base and its login kept in a file; a Pi
//!   account sharing sessions points `PI_CODING_AGENT_SESSION_DIR` and
//!   `--session-dir` at the session directory the instance it shares with
//!   really uses, resolved from that instance's own env; one kept under each
//!   workspace can't be shared, and the resolution says so. Every member of a
//!   Codex shadow group, its base included, picks its own model provider on
//!   argv (its bound one, else OpenAI's under a Codeg id, or the built-in one
//!   where managed policy allows only that) and takes none from the env or
//!   the shared `config.toml`; a bound one that can't be resolved or used
//!   fails the resolution rather than fall back. Every Codex launch defines
//!   those providers, so a thread one of them started resumes after the
//!   group or the binding is gone, and a member those of the threads from
//!   before the group ([`route_codex_launch`]).
//!   Making and maintaining the shadow's links is `agents::shadow_home`'s.
//! - **Claude Code never gets `CLAUDE_SECURESTORAGE_CONFIG_DIR`**: it renames
//!   the keychain item (`usage_limits/sources/claude.rs`), so it is removed
//!   from every Claude launch, the default one included.
//!
//! Name, colour, backup order and the other things that don't reach the
//! process never enter the resolution, so editing them leaves it equal and
//! no live session restarts (§16.8).
//!
//! The resolver reads no file and no environment: what it needs from outside
//! comes through [`LaunchEnvironment`] (Codeg's inherited variable names, where
//! a kind's directories are, keyring secrets, Codex's managed policy), so
//! tests drive it with fixtures.
//! `codeg_acp::commands::acp::resolve_launch_for_instance` runs it: [`plan`],
//! then the env funnel over [`InstancePlan::setting`], then [`split_env`],
//! [`route_codex_launch`] and [`assemble`] with the credential binding, which
//! must equal the usage report id and so comes from `usage_limits`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AccountMode, AgentInstanceId, CredentialBinding, ProviderBinding, ResolvedLaunch,
};

use crate::agents::catalog::{self, Protocol};
use crate::db::entities::{agent_instance, agent_setting};
use crate::db::service::agent_instance_service::parse_account_mode;
use crate::models::agent::AgentType;

/// Where the homes Codeg makes for added instances live, under the data dir.
pub const AGENT_HOMES_DIR: &str = "agent-homes";

/// Claude Code's credential variables: any one of them outranks the login in
/// its config dir. `usage_limits::ownership` reads a set one as "not the
/// subscription", in this order; an added instance never inherits them.
pub const CLAUDE_KEY_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// The ways a host hands Claude Code a credential other than in a variable
/// of its own (§16.2): a file descriptor to read it from, a session's access
/// token. An added instance never inherits them.
pub const CLAUDE_TOKEN_HANDOFF_VARS: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
];

/// Switches that send Claude Code to a cloud provider instead of its login;
/// `usage_limits::ownership` reads a switched-on one as "not the subscription".
pub const CLAUDE_PROVIDER_SWITCH_VARS: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// Claude Code's other credential and routing variables (§5, §16.2; orca's
/// private-key inventory, R11e M4). `ANTHROPIC_CUSTOM_HEADERS` can carry a
/// credential.
pub const CLAUDE_ROUTE_VARS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_CONFIG_DIR",
    "CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
    "AWS_BEARER_TOKEN_BEDROCK",
];

/// Prefixes under which every Claude Code variable is a credential or a route
/// (§16.2): the OAuth token family and the provider switches.
pub const CLAUDE_CREDENTIAL_PREFIXES: &[&str] = &["CLAUDE_CODE_OAUTH_", "CLAUDE_CODE_USE_"];

/// Renames the keychain item Claude Code keeps its login under: never set,
/// always removed (§5).
pub const CLAUDE_SECURE_STORAGE_VAR: &str = "CLAUDE_SECURESTORAGE_CONFIG_DIR";

/// Codex's variables that outrank a ChatGPT login; `usage_limits::ownership`
/// reads a set one as "not the subscription", in this order.
pub const CODEX_KEY_VARS: &[&str] = &["CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "OPENAI_BASE_URL"];

/// OpenAI's API key. Codex ignores a lone one for a ChatGPT login, so usage
/// ownership doesn't count it, but an added Codex instance never inherits it.
pub const CODEX_OPENAI_KEY_VAR: &str = "OPENAI_API_KEY";

/// The provider selectors codex-acp reads at launch (`usage_limits::ownership`
/// reads them one by one); removed from every added Claude or Codex instance.
pub const PROVIDER_SELECTOR_VARS: &[&str] = &["MODEL_PROVIDER", "CODEX_CONFIG"];

/// Where Codex keeps its databases; a shadow home points it at its base
/// (§5A), any other added Codex home never inherits it.
pub const CODEX_SQLITE_HOME_VAR: &str = "CODEX_SQLITE_HOME";

/// Gemini CLI's credential and routing variables: what
/// `usage_limits::sources::gemini` tells a Google sign-in from a key, Vertex,
/// Code Assist on another endpoint or a gateway by.
pub const GEMINI_CREDENTIAL_VARS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "GOOGLE_GENAI_USE_GCA",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_CLOUD_ACCESS_TOKEN",
    "CODE_ASSIST_ENDPOINT",
];

/// Antigravity's: its gateway, the auth method Codeg's panel records, and the
/// Google keys its API-key methods read (`usage_limits::ownership`).
pub const ANTIGRAVITY_CREDENTIAL_VARS: &[&str] = &[
    "AGY_LLM_GATEWAY_URL",
    "AGY_LLM_GATEWAY_API_KEY",
    "AGY_AUTH_METHOD",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

/// Kimi Code's: the `KIMI_MODEL_*` provider family and the endpoints of its
/// sign-in (`usage_limits::sources::kimi`).
pub const KIMI_CREDENTIAL_VARS: &[&str] = &[
    "KIMI_MODEL_NAME",
    "KIMI_MODEL_BASE_URL",
    "KIMI_MODEL_API_KEY",
    "KIMI_CODE_BASE_URL",
    "KIMI_CODE_OAUTH_HOST",
    "KIMI_OAUTH_HOST",
];

/// Grok's: its keys, its endpoints, where its login file is, and the auth mode
/// Codeg's panel records (`usage_limits::sources::grok`).
pub const GROK_CREDENTIAL_VARS: &[&str] = &[
    "XAI_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "GROK_XAI_API_BASE_URL",
    "GROK_CLI_CHAT_PROXY_BASE_URL",
    "GROK_AUTH_PATH",
    "GROK_AUTH",
    "GROK_AUTH_MODE",
];

/// Cursor's: its token and keys (`GROK_BUILD_API_KEY` is the one cursor-agent
/// reads first, `acp::connection::CURSOR_GROK_API_KEY_ENV`), its endpoints and
/// the auth mode Codeg's panel records (`usage_limits::sources::cursor`).
pub const CURSOR_CREDENTIAL_VARS: &[&str] = &[
    "CURSOR_AUTH_TOKEN",
    "CURSOR_API_KEY",
    "GROK_BUILD_API_KEY",
    "CURSOR_API_ENDPOINT",
    "CURSOR_API_BASE_URL",
    "CURSOR_AUTH_MODE",
];

/// The provider credentials Pi reads from the environment when its
/// `auth.json` has no login for the provider (Pi 1.10 `docs/providers.md`).
pub const PI_PROVIDER_KEY_VARS: &[&str] = &[
    "AI_GATEWAY_API_KEY",
    "ANT_LING_API_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_OAUTH_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "ANTHROPIC_SERVICE_ACCOUNT_ID",
    "ANTHROPIC_ORGANIZATION_ID",
    "ANTHROPIC_WORKSPACE_ID",
    "AWS_BEARER_TOKEN_BEDROCK",
    "AZURE_OPENAI_API_KEY",
    "AZURE_OPENAI_BASE_URL",
    "AZURE_OPENAI_RESOURCE_NAME",
    "BASETEN_API_KEY",
    "CEREBRAS_API_KEY",
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_GATEWAY_ID",
    "COPILOT_GITHUB_TOKEN",
    "DEEPSEEK_API_KEY",
    "FIREWORKS_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_CLOUD_API_KEY",
    "GROQ_API_KEY",
    "HF_TOKEN",
    "KIMI_API_KEY",
    "META_API_KEY",
    "MINIMAX_API_KEY",
    "MINIMAX_CN_API_KEY",
    "MISTRAL_API_KEY",
    "MOONSHOT_API_KEY",
    "NVIDIA_API_KEY",
    "OPENAI_API_KEY",
    "OPENCODE_API_KEY",
    "OPENROUTER_API_KEY",
    "QWEN_TOKEN_PLAN_API_KEY",
    "QWEN_TOKEN_PLAN_CN_API_KEY",
    "QWEN_TOKEN_PLAN_TEAM_API_KEY",
    "QWEN_TOKEN_PLAN_TEAM_CN_API_KEY",
    "QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY",
    "QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY",
    "RADIUS_API_KEY",
    "TOGETHER_API_KEY",
    "TYPESAFE_API_KEY",
    "XAI_API_KEY",
    "XIAOMI_API_KEY",
    "XIAOMI_TOKEN_PLAN_CN_API_KEY",
    "XIAOMI_TOKEN_PLAN_AMS_API_KEY",
    "XIAOMI_TOKEN_PLAN_SGP_API_KEY",
    "ZAI_API_KEY",
    "ZAI_CODING_CN_API_KEY",
];

/// OpenCode's inline credentials: `OPENCODE_AUTH_CONTENT` replaces its
/// `auth.json` (stored logins included) and `OPENCODE_API_KEY` is the Go key
/// when that holds none (`usage_limits::sources::opencode`).
pub const OPENCODE_CREDENTIAL_VARS: &[&str] = &["OPENCODE_AUTH_CONTENT", "OPENCODE_API_KEY"];

/// The provider keys and endpoints Hermes reads from its `.env` and the
/// environment: every `key_env_var` and `base_url_env_var` of Codeg's Hermes
/// provider table (`commands::acp::config_paths_hermes::HERMES_PROVIDERS`,
/// after Hermes' `hermes_cli/auth.py` registry), which a test keeps in step.
pub const HERMES_CREDENTIAL_VARS: &[&str] = &[
    "AI_GATEWAY_API_KEY",
    "AI_GATEWAY_BASE_URL",
    "ALIBABA_CODING_PLAN_API_KEY",
    "ALIBABA_CODING_PLAN_BASE_URL",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "ARCEEAI_API_KEY",
    "ARCEE_BASE_URL",
    "AZURE_FOUNDRY_API_KEY",
    "AZURE_FOUNDRY_BASE_URL",
    "COPILOT_API_BASE_URL",
    "COPILOT_GITHUB_TOKEN",
    "DASHSCOPE_API_KEY",
    "DASHSCOPE_BASE_URL",
    "DEEPSEEK_API_KEY",
    "DEEPSEEK_BASE_URL",
    "GEMINI_BASE_URL",
    "GLM_API_KEY",
    "GLM_BASE_URL",
    "GMI_API_KEY",
    "GMI_BASE_URL",
    "GOOGLE_API_KEY",
    "HF_BASE_URL",
    "HF_TOKEN",
    "KILOCODE_API_KEY",
    "KILOCODE_BASE_URL",
    "KIMI_API_KEY",
    "KIMI_BASE_URL",
    "KIMI_CN_API_KEY",
    "LM_API_KEY",
    "LM_BASE_URL",
    "MINIMAX_API_KEY",
    "MINIMAX_BASE_URL",
    "MINIMAX_CN_API_KEY",
    "MINIMAX_CN_BASE_URL",
    "NOVITA_API_KEY",
    "NOVITA_BASE_URL",
    "NVIDIA_API_KEY",
    "NVIDIA_BASE_URL",
    "OLLAMA_API_KEY",
    "OLLAMA_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENCODE_GO_API_KEY",
    "OPENCODE_GO_BASE_URL",
    "OPENCODE_ZEN_API_KEY",
    "OPENCODE_ZEN_BASE_URL",
    "OPENROUTER_API_KEY",
    "OPENROUTER_BASE_URL",
    "STEPFUN_API_KEY",
    "STEPFUN_BASE_URL",
    "TOKENHUB_API_KEY",
    "TOKENHUB_BASE_URL",
    "XAI_API_KEY",
    "XAI_BASE_URL",
    "XIAOMI_API_KEY",
    "XIAOMI_BASE_URL",
];

/// The account's home directory as a child reads it. An added instance never
/// takes one from an env (§5): its home is its home variable's, and `HOME`
/// stays Codeg's.
pub const ACCOUNT_HOME_VARS: &[&str] = &["HOME", "USERPROFILE"];

/// The routing a member of a Codex shadow group never takes from an env: the
/// provider it picks on argv is the one it uses (§5A).
pub const CODEX_GROUP_ROUTE_VARS: &[&str] =
    &["OPENAI_BASE_URL", "OPENAI_API_KEY", "MODEL_PROVIDER"];

/// Codex's built-in provider: what usage ownership takes for OpenAI's own,
/// so a member on [`CODEX_OPENAI_PROVIDER_ID`] reads as on it, and what an
/// unbound member picks where managed policy doesn't allow that one.
pub const CODEX_BUILT_IN_PROVIDER: &str = "openai";

/// The provider an unbound member of a Codex shadow group runs on (§5A):
/// OpenAI's, under an id of Codeg's. Not the built-in `openai`, which a
/// shared `config.toml`'s top-level `openai_base_url` moves to another
/// endpoint (Codex builds it from that URL); a provider of its own it can't.
/// Its name is the built-in's, which Codex tells OpenAI by (`is_openai`:
/// ChatGPT backend routes, rate limits), and it names no `base_url`, so Codex
/// picks the endpoint as for the built-in: ChatGPT's Codex backend for a
/// ChatGPT login, `https://api.openai.com/v1` for a key
/// (`ModelProviderInfo::to_api_provider`).
pub const CODEX_OPENAI_PROVIDER_ID: &str = "codeg-openai";
const CODEX_OPENAI_PROVIDER_NAME: &str = "OpenAI";

/// The provider Codeg writes into the default account's `config.toml` when
/// that account is bound to a model provider and in no shadow group
/// (`codeg_acp`'s `codex_catalog_commit::CODEG_PROVIDER`): what its threads
/// from outside a group name.
pub const CODEX_CONFIG_PROVIDER_ID: &str = "codeg";

/// codex-acp's JSON config, merged over every thread it starts: a group
/// member keeps it without the provider keys in [`CODEX_CONFIG_ROUTE_KEYS`].
const CODEX_CONFIG_VAR: &str = "CODEX_CONFIG";
const CODEX_CONFIG_ROUTE_KEYS: &[&str] = &["model_provider", "model_providers", "openai_base_url"];

/// Every `ANTHROPIC_*` variable is a credential or a route except the model
/// choices, which carry this in their name.
const ANTHROPIC_PREFIX: &str = "ANTHROPIC_";
const ANTHROPIC_KEPT_FRAGMENT: &str = "MODEL";
const CLAUDE_CODE_PREFIX: &str = "CLAUDE_CODE_";
const FILE_DESCRIPTOR_SUFFIX: &str = "_FILE_DESCRIPTOR";

const PI_SESSION_DIR_FLAG: &str = "--session-dir";

/// What the resolver reads from outside it. Production reads Codeg's own
/// process environment, the agents' directory rules and the keyring
/// (`codeg_acp::commands::acp`); tests hand in fixtures.
pub trait LaunchEnvironment: Send + Sync {
    /// The names of the variables Codeg's own process has: what a child
    /// inherits unless the launch removes it.
    fn inherited_names(&self) -> Vec<String>;

    /// Whether variable names compare case-insensitively (Windows).
    fn case_insensitive(&self) -> bool;

    /// The directory root `root` of `kind` (the catalog's `home_vars[root]`)
    /// resolves to for a child launched with `overlay` laid over Codeg's
    /// environment (an empty value: the variable is removed; names compare as
    /// [`Self::case_insensitive`] says), or why it is no one directory.
    fn root_dir(
        &self,
        kind: AgentType,
        root: usize,
        overlay: &BTreeMap<String, String>,
    ) -> Result<PathBuf, RootDirError>;

    /// The keyring secret stored under `id`, if there is one.
    fn secret(&self, id: &str) -> Option<String>;

    /// The model providers Codex's managed policy allows
    /// (`allowed_model_providers` in its managed `requirements.toml`), read
    /// where Codex reads it; `None` when no policy lists them.
    fn codex_allowed_model_providers(&self) -> Option<Vec<String>>;
}

/// Why a directory root of an agent is no one directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootDirError {
    /// Nothing locates it (no home directory to put it under).
    Unlocatable,
    /// The agent puts it under each session's workspace; the value says what
    /// makes it so (Pi's `sessionDir` in `settings.json`, a relative
    /// variable).
    PerWorkspace(String),
}

/// The rows an instance is resolved from.
#[derive(Debug, Clone, Copy)]
pub struct InstanceRows<'a> {
    /// The kind's `agent_setting` row (its default instance), when it has one.
    pub kind_row: Option<&'a agent_setting::Model>,
    /// The kind's added instances, deleted ones included: a preset may lead
    /// to one, a deleted instance still resolves (its history is read), and
    /// the default instance may be the base of a Codex shadow home.
    pub added: &'a [agent_instance::Model],
}

/// Whether an instance may launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Enabled,
    /// The agent itself is turned off in its settings.
    KindDisabled,
    /// The added instance is turned off.
    InstanceDisabled,
    /// The added instance was deleted (a tombstone).
    Removed,
}

/// An instance overlaid on its kind, before the env funnel runs. Its `Debug`
/// shows env names only: the setting's env holds secrets.
#[derive(Clone, PartialEq)]
pub struct InstancePlan {
    pub instance: AgentInstanceId,
    /// What the env funnel reads (`env_json`, `model_provider_*`): the kind
    /// row itself for the default instance, else the kind row with the
    /// instance's env (its home variables included) and provider binding laid
    /// over it. `None` only for a default instance whose kind has no row.
    pub setting: Option<agent_setting::Model>,
    pub availability: Availability,
    /// The home variables an added instance's launch sets, as resolved:
    /// whatever else the env funnel reads never replaces them.
    pub home_set: BTreeMap<String, String>,
    /// Inherited variables removed so the instance never reads another
    /// home's directories; never set either.
    pub home_remove: Vec<String>,
    /// More home and store variables nothing but `home_set` names: a preset
    /// on the default instance's home leaves the ones its kind doesn't set
    /// unset.
    pub home_fixed: Vec<String>,
    /// The instance runs in the default instance's home (a preset on it,
    /// directly or through other presets): its home selectors are the
    /// default instance's, the kind env's verbatim and then whatever the env
    /// funnel makes of them over the same config file, so [`split_env`]
    /// keeps them as the funnel leaves them.
    pub owner_home: bool,
    /// The kind's credential slots the env funnel fills (its key and endpoint
    /// variables): an added instance never inherits them from Codeg.
    pub credential_slots: Vec<String>,
    /// A member of a Codex shadow group (§5A): a shadow home, the base a live
    /// shadow shares, or a preset on either. [`route_codex_launch`] picks its
    /// provider. The caller, who reads the files, clears it for a base bound
    /// to no provider whose own `config.toml` routes it.
    pub codex_group: bool,
    /// The model provider [`CODEX_CONFIG_PROVIDER_ID`] stands for here: the
    /// one the default account is bound to, for a member of its shadow group,
    /// whose shared `config.toml` no longer defines it.
    pub codex_config_provider: Option<i32>,
    /// Arguments the instance adds after the caller's.
    pub args: Vec<String>,
}

impl fmt::Debug for InstancePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstancePlan")
            .field("instance", &self.instance)
            .field("setting", &self.setting.as_ref().map(SettingNames))
            .field("availability", &self.availability)
            .field("home_set", &self.home_set)
            .field("home_remove", &self.home_remove)
            .field("home_fixed", &self.home_fixed)
            .field("owner_home", &self.owner_home)
            .field("credential_slots", &self.credential_slots)
            .field("codex_group", &self.codex_group)
            .field("codex_config_provider", &self.codex_config_provider)
            .field("args", &self.args)
            .finish()
    }
}

/// A settings row as a log line shows it: its env by name only.
struct SettingNames<'a>(&'a agent_setting::Model);

impl fmt::Debug for SettingNames<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<String> = self
            .0
            .env_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, serde_json::Value>>(raw).ok())
            .map(|env| env.into_keys().collect())
            .unwrap_or_default();
        f.debug_struct("Setting")
            .field("agent_type", &self.0.agent_type)
            .field("enabled", &self.0.enabled)
            .field("env", &env)
            .field("model_provider_id", &self.0.model_provider_id)
            .finish_non_exhaustive()
    }
}

/// The executable an instance's CLI runs and its arguments, as the caller
/// resolved them (the registry, the runtime store); the resolver appends the
/// instance's own. Empty for a caller that only wants the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// A launch's environment: what the child gets set on top of Codeg's, and
/// what it doesn't inherit. Removal runs before `env_set`, and a name the
/// launch sets is never also in `env_remove`. Its `Debug` shows names only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    pub env_set: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
}

impl fmt::Debug for LaunchEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchEnv")
            .field("env_set", &self.env_set.keys().collect::<Vec<_>>())
            .field("env_remove", &self.env_remove)
            .finish()
    }
}

impl LaunchEnv {
    /// The single-map form the spawn layer takes (`acp::agent_process`): an
    /// empty value removes the variable.
    pub fn to_runtime_env(&self) -> BTreeMap<String, String> {
        runtime_env(&self.env_set, &self.env_remove)
    }
}

/// The single-map form of `env_set` and `env_remove` (an empty value removes
/// the variable, `acp::agent_process`).
pub fn runtime_env(
    env_set: &BTreeMap<String, String>,
    env_remove: &[String],
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = env_remove
        .iter()
        .map(|name| (name.clone(), String::new()))
        .collect();
    env.extend(
        env_set
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    env
}

/// A Codeg provider row as a Codex launch defines it (§5A): its id, its
/// endpoint Codex talks and its key. What a member of a Codex shadow group is
/// bound to, and each row every Codex launch defines.
#[derive(Clone, Copy)]
pub struct CodexProviderRoute<'a> {
    pub provider_id: i32,
    pub base_url: &'a str,
    pub api_key: &'a str,
}

// Hand-written so the key never reaches a log line.
impl fmt::Debug for CodexProviderRoute<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexProviderRoute")
            .field("provider_id", &self.provider_id)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("agent instance {0} does not exist")]
    NotFound(AgentInstanceId),
    #[error("agent instance {instance} has an account mode this version doesn't know: {mode:?}")]
    UnknownMode {
        instance: AgentInstanceId,
        mode: String,
    },
    #[error("agent instance {instance} shares with {target:?}, not an account of the same agent")]
    BadShareTarget {
        instance: AgentInstanceId,
        target: String,
    },
    #[error("agent instance {0} shares with an account that leads back to it")]
    Cycle(AgentInstanceId),
    #[error("{kind} has no home variable, so its account {instance} can only be a preset")]
    NoHomeVar {
        instance: AgentInstanceId,
        kind: String,
    },
    #[error("{kind} can't share history, so its account {instance} can't either")]
    ShareUnsupported {
        instance: AgentInstanceId,
        kind: String,
    },
    #[error("cannot locate the directory of {0} from its environment")]
    HomeUnlocatable(AgentInstanceId),
    #[error("the shadow home {dir} of {instance} is the Codex home it shares with")]
    ShadowIsBase {
        instance: AgentInstanceId,
        dir: String,
    },
    #[error(
        "{instance} is bound to model provider {provider_id}, which can't be resolved (deleted, \
         no endpoint the agent talks, or unreadable); it doesn't fall back to OpenAI"
    )]
    BoundProviderUnavailable {
        instance: AgentInstanceId,
        provider_id: i32,
    },
    #[error(
        "{instance} is bound to model provider {provider_id}, which Codex can't use: {reason}; \
         it doesn't fall back to OpenAI"
    )]
    BoundProviderUnusable {
        instance: AgentInstanceId,
        provider_id: i32,
        reason: &'static str,
    },
    #[error(
        "{instance} can't share the history of {target}: {target} keeps it under each \
         workspace ({why}), not in one directory to share"
    )]
    SharedHistoryPerWorkspace {
        instance: AgentInstanceId,
        target: AgentInstanceId,
        why: String,
    },
}

/// The home Codeg makes for an added instance that names none:
/// `<data_dir>/agent-homes/<kind>@<slug>` (`agent_instance.home_dir`).
pub fn managed_home_dir(data_dir: &Path, instance: &AgentInstanceId) -> PathBuf {
    data_dir.join(AGENT_HOMES_DIR).join(instance.to_string())
}

/// The id a member of a Codex shadow group defines the provider it is bound
/// to under: one per Codeg provider row, apart from the `codeg` table older
/// Codeg wrote into the shared `config.toml`.
pub fn codex_provider_id(provider_id: i32) -> String {
    format!("codeg-provider-{provider_id}")
}

/// The variable the key of a Codeg provider row travels in on a Codex
/// launch (`model_providers.<id>.env_key`): one per row, since every launch
/// defines every row ([`route_codex_launch`]); never on argv, and never the
/// login in the account's own `auth.json`.
pub fn codex_provider_key_var(provider_id: i32) -> String {
    format!("CODEG_PROVIDER_{provider_id}_API_KEY")
}

fn same_name(a: &str, b: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// `value` as a TOML string, for a `-c key=value` override.
fn toml_string(value: &str) -> String {
    serde_json::Value::String(value.to_owned()).to_string()
}

/// `-c key=value` for `kind`'s CLI when the catalog lets Codeg pass `key`
/// (`config_override_keys`, §16.3); nothing otherwise.
fn config_override(kind: AgentType, key: &str, value: &str) -> Vec<String> {
    match catalog::record(kind) {
        Some(record) if record.allows_config_override(key) => {
            vec!["-c".to_owned(), format!("{key}={value}")]
        }
        _ => Vec::new(),
    }
}

/// Whether `name` is one of `kind`'s credential or routing variables (§5,
/// §16.2), which an added instance neither inherits from its kind nor from
/// Codeg. For Claude Code the rule is prefix-based: the named lists, the
/// OAuth token and provider-switch families, any `CLAUDE_CODE_*` file
/// descriptor, and every `ANTHROPIC_*` variable but the model choices. Names
/// compare case-insensitively when `case_insensitive` (Windows).
pub fn is_credential_var(kind: AgentType, name: &str, case_insensitive: bool) -> bool {
    let name: Cow<'_, str> = if case_insensitive {
        Cow::Owned(name.to_ascii_uppercase())
    } else {
        Cow::Borrowed(name)
    };
    let name: &str = &name;
    let named = named_credential_vars(kind)
        .iter()
        .any(|list| list.contains(&name));
    match kind {
        AgentType::ClaudeCode => {
            named
                || CLAUDE_CREDENTIAL_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                || (name.starts_with(CLAUDE_CODE_PREFIX) && name.ends_with(FILE_DESCRIPTOR_SUFFIX))
                || (name.starts_with(ANTHROPIC_PREFIX) && !name.contains(ANTHROPIC_KEPT_FRAGMENT))
        }
        _ => named,
    }
}

/// The variables an added instance of `kind` never inherits (§5, §16.2): the
/// kind's named credential and routing variables, plus every inherited name
/// the prefix rule of [`is_credential_var`] matches (spelled as inherited).
/// Sorted, without repeats; empty for a kind with no such variables. The
/// kind's credential slots come on top ([`InstancePlan::credential_slots`]).
pub fn credential_removals(
    kind: AgentType,
    inherited: &[String],
    case_insensitive: bool,
) -> Vec<String> {
    let named = named_credential_vars(kind);
    if named.is_empty() {
        return Vec::new();
    }
    let mut out: BTreeSet<String> = named
        .iter()
        .flat_map(|list| list.iter())
        .map(|name| (*name).to_owned())
        .collect();
    out.extend(
        inherited
            .iter()
            .filter(|name| is_credential_var(kind, name, case_insensitive))
            .cloned(),
    );
    out.into_iter().collect()
}

const CLAUDE_NAMED_VARS: &[&[&str]] = &[
    CLAUDE_KEY_VARS,
    CLAUDE_TOKEN_HANDOFF_VARS,
    CLAUDE_PROVIDER_SWITCH_VARS,
    CLAUDE_ROUTE_VARS,
    PROVIDER_SELECTOR_VARS,
];
const CODEX_NAMED_VARS: &[&[&str]] = &[
    CODEX_KEY_VARS,
    &[CODEX_OPENAI_KEY_VAR],
    PROVIDER_SELECTOR_VARS,
];

/// `kind`'s credential and routing variables by name: the ones its CLI reads
/// and `usage_limits` tells a login from a key or a gateway by. The catalog
/// has no such fact, so the list is per kind here.
fn named_credential_vars(kind: AgentType) -> &'static [&'static [&'static str]] {
    match kind {
        AgentType::ClaudeCode => CLAUDE_NAMED_VARS,
        AgentType::Codex => CODEX_NAMED_VARS,
        AgentType::Gemini => &[GEMINI_CREDENTIAL_VARS],
        AgentType::Antigravity => &[ANTIGRAVITY_CREDENTIAL_VARS],
        AgentType::KimiCode => &[KIMI_CREDENTIAL_VARS],
        AgentType::Grok => &[GROK_CREDENTIAL_VARS],
        AgentType::Cursor => &[CURSOR_CREDENTIAL_VARS],
        AgentType::Pi => &[PI_PROVIDER_KEY_VARS],
        AgentType::OpenCode => &[OPENCODE_CREDENTIAL_VARS],
        AgentType::Hermes => &[HERMES_CREDENTIAL_VARS],
        _ => &[],
    }
}

/// The variable `kind`'s launches never get, whatever sets it.
fn never_set_var(kind: AgentType) -> Option<&'static str> {
    (kind == AgentType::ClaudeCode).then_some(CLAUDE_SECURE_STORAGE_VAR)
}

/// An env map as `agent_setting.env_json` / `agent_instance.env_json` store
/// it; JSON that doesn't parse contributes nothing, as at launch.
fn stored_env(raw: Option<&str>, what: &str, id: &str) -> BTreeMap<String, String> {
    let Some(raw) = raw else {
        return BTreeMap::new();
    };
    serde_json::from_str(raw).unwrap_or_else(|error| {
        tracing::warn!(target: "codeg_lib::agents::resolver",
            %id,
            %error,
            "agent instance: unreadable {what} read as none"
        );
        BTreeMap::new()
    })
}

fn kind_env(kind: AgentType, kind_row: Option<&agent_setting::Model>) -> BTreeMap<String, String> {
    stored_env(
        kind_row.and_then(|row| row.env_json.as_deref()),
        "agent env",
        &kind.as_wire(),
    )
}

/// The row a kind without a settings row launches from: empty and enabled,
/// as the env funnel takes a missing row.
fn bare_setting(kind: AgentType) -> agent_setting::Model {
    agent_setting::Model {
        id: 0,
        agent_type: serde_json::to_string(&kind).unwrap_or_default(),
        registry_id: String::new(),
        enabled: true,
        sort_order: 0,
        installed_version: None,
        env_json: None,
        model_provider_id: None,
        model_provider_protocol: None,
        model_provider_model: None,
        created_at: DateTime::<Utc>::UNIX_EPOCH,
        updated_at: DateTime::<Utc>::UNIX_EPOCH,
        use_as_backup: false,
        backup_order: 0,
    }
}

/// Where an instance's home is and what its launch adds for it.
#[derive(Debug, Default)]
struct HomePlan {
    /// The home is the kind's own (the default instance's, reached through
    /// presets): the kind's env names it.
    kind_home: bool,
    /// The home variables the launch sets: for the kind's own home, the ones
    /// the kind's env sets, as it names them.
    set: BTreeMap<String, String>,
    /// Variables removed so the home is never left for another directory.
    remove: Vec<String>,
    /// More variables only `set` may name: for the kind's own home, every
    /// home and store variable of the kind, so one the kind leaves unset
    /// stays unset (inherited, as for the default instance) rather than
    /// redirected.
    fixed: Vec<String>,
    args: Vec<String>,
    /// A Codex shadow home.
    codex_shadow: bool,
}

struct Ctx<'a> {
    kind: AgentType,
    rows: InstanceRows<'a>,
    data_dir: &'a Path,
    env: &'a dyn LaunchEnvironment,
}

impl Ctx<'_> {
    fn row(&self, id: &AgentInstanceId) -> Result<&agent_instance::Model, ResolveError> {
        let key = id.to_string();
        self.rows
            .added
            .iter()
            .find(|row| row.id == key)
            .ok_or_else(|| ResolveError::NotFound(id.clone()))
    }

    fn kind_wire(&self) -> String {
        self.kind.as_wire().into_owned()
    }

    fn record(&self) -> Option<&'static catalog::AgentRecord> {
        catalog::record(self.kind)
    }

    /// The instance a preset or a shared history leads to; the kind's
    /// default one when none is named.
    fn share_target(
        &self,
        id: &AgentInstanceId,
        row: &agent_instance::Model,
    ) -> Result<AgentInstanceId, ResolveError> {
        let Some(raw) = row.share_with.as_deref() else {
            return Ok(AgentInstanceId::default_for(self.kind));
        };
        let bad = || ResolveError::BadShareTarget {
            instance: id.clone(),
            target: raw.to_owned(),
        };
        let target: AgentInstanceId = raw.parse().map_err(|_| bad())?;
        if target.kind() != self.kind || target == *id {
            return Err(bad());
        }
        Ok(target)
    }

    /// The instance whose own home `id` runs in: itself for a separate
    /// folder, the default instance for the kind's own home, followed through
    /// presets; for a shadow home, the base it shares. `None` when the rows
    /// lead nowhere (a cycle, a missing or foreign target).
    fn home_owner(
        &self,
        id: &AgentInstanceId,
        seen: &mut Vec<AgentInstanceId>,
    ) -> Option<AgentInstanceId> {
        if id.is_default() {
            return Some(id.clone());
        }
        if seen.contains(id) {
            return None;
        }
        seen.push(id.clone());
        let row = self.row(id).ok()?;
        match parse_account_mode(&row.account_mode)? {
            AccountMode::SeparateFolder => Some(id.clone()),
            AccountMode::Preset | AccountMode::ShareHistory => {
                let target = self.share_target(id, row).ok()?;
                self.home_owner(&target, seen)
            }
        }
    }

    /// Whether `owner`'s home is the base of a Codex shadow home that is
    /// still there (§5A): a shadow not deleted shares it.
    fn is_codex_group_base(&self, owner: &AgentInstanceId) -> bool {
        if self.record().map(|record| record.protocol) != Some(Protocol::NativeCodex) {
            return false;
        }
        self.rows.added.iter().any(|row| {
            row.removed_at.is_none()
                && matches!(
                    parse_account_mode(&row.account_mode),
                    Some(AccountMode::ShareHistory)
                )
                && row
                    .id
                    .parse::<AgentInstanceId>()
                    .ok()
                    .and_then(|shadow| self.home_owner(&shadow, &mut Vec::new()))
                    .as_ref()
                    == Some(owner)
        })
    }

    /// The added instance's own folder: its home variable and the directory,
    /// exactly as stored, else the one Codeg makes for it.
    fn own_folder(
        &self,
        id: &AgentInstanceId,
        row: &agent_instance::Model,
    ) -> Result<(String, String), ResolveError> {
        let var = self
            .record()
            .and_then(|record| record.instance_home_var())
            .ok_or_else(|| ResolveError::NoHomeVar {
                instance: id.clone(),
                kind: self.kind_wire(),
            })?;
        let dir = match &row.home_dir {
            Some(dir) => dir.clone(),
            None => managed_home_dir(self.data_dir, id)
                .to_string_lossy()
                .into_owned(),
        };
        Ok((var.to_owned(), dir))
    }

    /// The variables of the kind's later roots that outrank the ones `set`
    /// sets: left inherited, they would move that root out of the home; and
    /// the kind's store variables `set` doesn't set, which would move a store
    /// out of it (a Codex database, Qoder's directory name).
    fn outranking(&self, set: &BTreeMap<String, String>) -> Vec<String> {
        let Some(record) = self.record() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for vars in record.home_vars.iter().skip(1) {
            if let Some(at) = vars.iter().position(|var| set.contains_key(var)) {
                out.extend(vars[..at].iter().cloned());
            }
        }
        out.extend(
            record
                .store_vars
                .iter()
                .filter(|var| !set.contains_key(*var))
                .cloned(),
        );
        out
    }

    /// The env `target`'s directories are resolved under, complete: the
    /// kind's env for the kind's own home (Codeg's own environment comes on
    /// top, as for the default instance's launch; a preset on it runs with
    /// the same selectors, [`Self::kind_home_plan`]), else the home variables
    /// `target`'s launch sets and, empty, the ones it removes, so nothing
    /// inherited moves a directory that launch doesn't move.
    fn home_overlay(
        &self,
        target: &AgentInstanceId,
        seen: &mut Vec<AgentInstanceId>,
    ) -> Result<BTreeMap<String, String>, ResolveError> {
        if target.is_default() {
            return Ok(kind_env(self.kind, self.rows.kind_row));
        }
        let plan = self.home_plan(target, seen)?;
        if plan.kind_home {
            return Ok(kind_env(self.kind, self.rows.kind_row));
        }
        let mut overlay: BTreeMap<String, String> = plan
            .remove
            .into_iter()
            .map(|name| (name, String::new()))
            .collect();
        overlay.extend(plan.set);
        Ok(overlay)
    }

    /// The default instance's home, as a preset on it runs in it: the
    /// default instance's home selectors (the kind's home and store
    /// variables, `HOME` and `USERPROFILE`) exactly as the kind's env has
    /// them, set or unset, in its spelling; no other env names one.
    fn kind_home_plan(&self) -> HomePlan {
        let fixed: Vec<String> = self
            .record()
            .map(|record| {
                record
                    .home_vars
                    .iter()
                    .flatten()
                    .chain(&record.store_vars)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
            .into_iter()
            .chain(ACCOUNT_HOME_VARS.iter().map(|var| (*var).to_owned()))
            .collect();
        let case_insensitive = self.env.case_insensitive();
        let set = kind_env(self.kind, self.rows.kind_row)
            .into_iter()
            .filter(|(name, _)| fixed.iter().any(|var| same_name(name, var, case_insensitive)))
            .collect();
        HomePlan {
            kind_home: true,
            set,
            fixed,
            ..HomePlan::default()
        }
    }

    fn home_plan(
        &self,
        id: &AgentInstanceId,
        seen: &mut Vec<AgentInstanceId>,
    ) -> Result<HomePlan, ResolveError> {
        if seen.contains(id) {
            return Err(ResolveError::Cycle(id.clone()));
        }
        seen.push(id.clone());
        let row = self.row(id)?;
        let mode =
            parse_account_mode(&row.account_mode).ok_or_else(|| ResolveError::UnknownMode {
                instance: id.clone(),
                mode: row.account_mode.clone(),
            })?;
        match mode {
            AccountMode::SeparateFolder => {
                let (var, dir) = self.own_folder(id, row)?;
                let set = BTreeMap::from([(var, dir)]);
                let remove = self.outranking(&set);
                Ok(HomePlan {
                    set,
                    remove,
                    ..HomePlan::default()
                })
            }
            AccountMode::ShareHistory => self.shared_history_home(id, row, seen),
            AccountMode::Preset => {
                let target = self.share_target(id, row)?;
                if target.is_default() {
                    return Ok(self.kind_home_plan());
                }
                self.home_plan(&target, seen)
            }
        }
    }

    /// §5A: a Codex shadow home over its base, or a Pi home whose sessions
    /// are another instance's.
    fn shared_history_home(
        &self,
        id: &AgentInstanceId,
        row: &agent_instance::Model,
        seen: &mut Vec<AgentInstanceId>,
    ) -> Result<HomePlan, ResolveError> {
        let unsupported = || ResolveError::ShareUnsupported {
            instance: id.clone(),
            kind: self.kind_wire(),
        };
        let record = self.record().ok_or_else(unsupported)?;
        let (var, dir) = self.own_folder(id, row)?;
        let target = self.share_target(id, row)?;
        let overlay = self.home_overlay(&target, seen)?;
        let case_insensitive = self.env.case_insensitive();
        let shared_dir = |root: usize| match self.env.root_dir(self.kind, root, &overlay) {
            Ok(dir) => Ok(dir),
            Err(RootDirError::Unlocatable) => Err(ResolveError::HomeUnlocatable(target.clone())),
            Err(RootDirError::PerWorkspace(why)) => Err(ResolveError::SharedHistoryPerWorkspace {
                instance: id.clone(),
                target: target.clone(),
                why,
            }),
        };
        let mut set = BTreeMap::from([(var, dir.clone())]);
        let mut plan = HomePlan::default();
        match record.protocol {
            Protocol::NativeCodex => {
                // A shadow of a shadow shares the same base.
                let named = overlay
                    .iter()
                    .rev()
                    .find(|(name, _)| same_name(name, CODEX_SQLITE_HOME_VAR, case_insensitive))
                    .map(|(_, value)| value.as_str())
                    .filter(|value| !value.is_empty());
                let base = match named {
                    Some(base) if Path::new(base).is_absolute() => PathBuf::from(base),
                    Some(base) => {
                        return Err(ResolveError::SharedHistoryPerWorkspace {
                            instance: id.clone(),
                            target: target.clone(),
                            why: format!("{CODEX_SQLITE_HOME_VAR}={base} is a relative path"),
                        });
                    }
                    None => shared_dir(0)?,
                };
                if base == Path::new(&dir) {
                    return Err(ResolveError::ShadowIsBase {
                        instance: id.clone(),
                        dir,
                    });
                }
                set.insert(
                    CODEX_SQLITE_HOME_VAR.to_owned(),
                    base.to_string_lossy().into_owned(),
                );
                plan.args = config_override(
                    self.kind,
                    "cli_auth_credentials_store",
                    &toml_string("file"),
                );
                plan.codex_shadow = true;
            }
            Protocol::NativePi => {
                let sessions_var = record
                    .home_vars
                    .get(1)
                    .and_then(|vars| vars.first())
                    .ok_or_else(unsupported)?;
                let sessions = shared_dir(1)?.to_string_lossy().into_owned();
                set.insert(sessions_var.clone(), sessions.clone());
                plan.args = vec![PI_SESSION_DIR_FLAG.to_owned(), sessions];
            }
            Protocol::NativeClaude | Protocol::Acp => return Err(unsupported()),
        }
        plan.remove = self.outranking(&set);
        plan.set = set;
        Ok(plan)
    }
}

/// Overlay `instance` on its kind (see the module docs). `kind_secret_vars`
/// are the kind's credential slots the env funnel fills (its key and endpoint
/// variables), which an added instance doesn't inherit from the kind's env or
/// from Codeg either.
pub fn plan(
    instance: &AgentInstanceId,
    rows: InstanceRows<'_>,
    data_dir: &Path,
    kind_secret_vars: &[&str],
    env: &dyn LaunchEnvironment,
) -> Result<InstancePlan, ResolveError> {
    let kind = instance.kind();
    let kind_enabled = rows.kind_row.is_none_or(|row| row.enabled);
    let ctx = Ctx {
        kind,
        rows,
        data_dir,
        env,
    };
    let config_provider = rows.kind_row.and_then(|row| row.model_provider_id);
    if instance.is_default() {
        let codex_group = ctx.is_codex_group_base(instance);
        return Ok(InstancePlan {
            instance: instance.clone(),
            setting: rows.kind_row.cloned(),
            availability: if kind_enabled {
                Availability::Enabled
            } else {
                Availability::KindDisabled
            },
            home_set: BTreeMap::new(),
            home_remove: Vec::new(),
            home_fixed: Vec::new(),
            owner_home: false,
            credential_slots: Vec::new(),
            codex_group,
            codex_config_provider: config_provider.filter(|_| codex_group),
            args: Vec::new(),
        });
    }

    let row = ctx.row(instance)?;
    let home = ctx.home_plan(instance, &mut Vec::new())?;
    let owner = ctx.home_owner(instance, &mut Vec::new());
    let codex_group = home.codex_shadow
        || owner
            .as_ref()
            .is_some_and(|owner| ctx.is_codex_group_base(owner));
    let on_default = owner.is_some_and(|owner| owner.is_default());
    let case_insensitive = env.case_insensitive();

    // The kind's env without its credentials and routes; then the instance's
    // own env and secrets; none of them naming the home, what would move it,
    // or `HOME`, in any spelling; the home last, as stored.
    let mut overlay: BTreeMap<String, String> = kind_env(kind, rows.kind_row)
        .into_iter()
        .filter(|(name, _)| {
            !is_credential_var(kind, name, case_insensitive)
                && !kind_secret_vars
                    .iter()
                    .any(|secret| same_name(name, secret, case_insensitive))
        })
        .collect();
    overlay.extend(stored_env(row.env_json.as_deref(), "env", &row.id));
    for (name, id) in stored_env(row.secret_refs_json.as_deref(), "secret refs", &row.id) {
        match env.secret(&id) {
            Some(value) => {
                overlay.insert(name, value);
            }
            None => {
                tracing::warn!(target: "codeg_lib::agents::resolver",
                    instance = %instance,
                    variable = %name,
                    "agent instance: a secret it names is not in the keyring; launched without it"
                );
            }
        }
    }
    let fixed = fixed_home_names(&home.set, &home.remove, &home.fixed);
    overlay.retain(|name, _| !fixed.iter().any(|var| same_name(name, var, case_insensitive)));
    overlay.extend(home.set.clone());

    let mut setting = rows
        .kind_row
        .cloned()
        .unwrap_or_else(|| bare_setting(kind));
    setting.env_json = if overlay.is_empty() {
        None
    } else {
        serde_json::to_string(&overlay).ok()
    };
    setting.model_provider_id = row.model_provider_id;
    setting.model_provider_protocol = row.model_provider_protocol.clone();
    setting.model_provider_model = row.model_provider_model.clone();

    let availability = if row.removed_at.is_some() {
        Availability::Removed
    } else if !kind_enabled {
        Availability::KindDisabled
    } else if !row.enabled {
        Availability::InstanceDisabled
    } else {
        Availability::Enabled
    };
    Ok(InstancePlan {
        instance: instance.clone(),
        setting: Some(setting),
        availability,
        home_set: home.set,
        home_remove: home.remove,
        home_fixed: home.fixed,
        owner_home: home.kind_home,
        credential_slots: kind_secret_vars
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        codex_group,
        codex_config_provider: config_provider.filter(|_| codex_group && on_default),
        args: home.args,
    })
}

/// The names only the resolver sets for an added instance: its home
/// variables, the ones that would move its home or a store in it, and the
/// account's home directory.
fn fixed_home_names(
    set: &BTreeMap<String, String>,
    remove: &[String],
    fixed: &[String],
) -> Vec<String> {
    set.keys()
        .chain(remove)
        .chain(fixed)
        .cloned()
        .chain(ACCOUNT_HOME_VARS.iter().map(|name| (*name).to_owned()))
        .collect()
}

/// Split the env funnel's single-map output (an empty value removes the
/// variable) into what the child gets set and what it doesn't inherit, and
/// add the removals the instance needs: its home's, the variable Claude Code
/// never gets, and, for an added instance, every credential and routing
/// variable of its kind ([`credential_removals`], its credential slots). An
/// added instance's home is the resolver's: whatever the funnel read (the
/// agent's own config file included) never sets its home variables, the
/// variables that would move it or `HOME`, in any spelling. On the default
/// instance's home ([`InstancePlan::owner_home`]) they are the default
/// instance's: the funnel's, as it left them, which it made from the kind
/// env's ones and the same config file the default instance's launch reads.
pub fn split_env(
    plan: &InstancePlan,
    runtime_env: BTreeMap<String, String>,
    env: &dyn LaunchEnvironment,
) -> LaunchEnv {
    let kind = plan.instance.kind();
    let case_insensitive = env.case_insensitive();
    let mut env_set = BTreeMap::new();
    let mut remove = BTreeSet::new();
    for (name, value) in runtime_env {
        if value.is_empty() {
            remove.insert(name);
        } else {
            env_set.insert(name, value);
        }
    }
    let mut fixed: Vec<String> = never_set_var(kind).map(str::to_owned).into_iter().collect();
    let own_home = !plan.instance.is_default() && !plan.owner_home;
    if own_home {
        fixed.extend(fixed_home_names(
            &plan.home_set,
            &plan.home_remove,
            &plan.home_fixed,
        ));
    }
    env_set.retain(|name: &String, _| {
        !fixed
            .iter()
            .any(|var| same_name(name, var, case_insensitive))
    });
    if own_home {
        env_set.extend(
            plan.home_set
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
    }
    remove.extend(plan.home_remove.iter().cloned());
    if let Some(var) = never_set_var(kind) {
        remove.insert(var.to_owned());
    }
    if !plan.instance.is_default() {
        remove.extend(credential_removals(
            kind,
            &env.inherited_names(),
            case_insensitive,
        ));
        remove.extend(plan.credential_slots.iter().cloned());
    }
    LaunchEnv {
        env_remove: without_set_names(remove, &env_set, case_insensitive),
        env_set,
    }
}

/// `remove` without the names `env_set` sets: removal runs before `env_set`,
/// so a name the launch sets is not also removed; on Windows not in another
/// spelling either, which the spawn layer would apply after the set one.
fn without_set_names(
    remove: BTreeSet<String>,
    env_set: &BTreeMap<String, String>,
    case_insensitive: bool,
) -> Vec<String> {
    remove
        .into_iter()
        .filter(|name| {
            !env_set
                .keys()
                .any(|set| same_name(set, name, case_insensitive))
        })
        .collect()
}

/// The model providers of a Codex launch, overriding whatever routing the
/// shared `config.toml` holds (§5A).
///
/// Every Codex launch defines OpenAI's under [`CODEX_OPENAI_PROVIDER_ID`] and
/// each Codeg provider row Codex can talk to (`providers`, and `route`) under
/// [`codex_provider_id`], with its key, when it has one, in
/// [`codex_provider_key_var`]; a row it can't use (a key no variable can
/// hold, an id no variable name can carry) is left out:
/// definitions only, so a thread one of them started stays resumable after
/// its account leaves the shadow group, the group dissolves or the binding
/// moves (Codex refuses to resume a thread whose provider it has no
/// definition of, `modelProviderNotConfigured`). A row that's deleted is no
/// longer defined, and its threads no longer resume.
///
/// A member of the default account's group also defines
/// [`CODEX_CONFIG_PROVIDER_ID`] as the row that account is bound to
/// (`InstancePlan::codex_config_provider`), with the row's own key: the
/// threads from before the group name it, and the shared `config.toml` lost
/// its definition when the group was made.
///
/// A member of a Codex shadow group (a shadow home, the base a live shadow
/// shares, a preset on either) also picks its provider (`-c
/// model_provider=<id>`): bound to `route`, that row's; unbound, OpenAI's
/// under [`CODEX_OPENAI_PROVIDER_ID`], which the file's `openai_base_url`
/// can't move, unless Codex's managed policy lists the providers allowed and
/// leaves that one out (the policy then strips the file's provider
/// definitions and `openai_base_url` itself), when it's the built-in
/// [`CODEX_BUILT_IN_PROVIDER`]. The env routing never reaches a member:
/// [`CODEX_GROUP_ROUTE_VARS`], a `CODEX_CONFIG` Codeg's own environment hands
/// down (removed), the provider keys of one its launch sets. A member whose
/// settings bind it to a provider that `route` doesn't resolve (deleted, no
/// endpoint it talks, unreadable), or to one Codex can't use, is refused: it
/// never falls back to OpenAI. A deleted member, which launches nothing any
/// more, still names the provider that is gone: its threads are of no other.
/// A base bound to no provider whose own `config.toml` routes it comes here
/// as in no group (`InstancePlan::codex_group`), and its file decides.
///
/// Only the keys the catalog lets Codeg pass go on argv
/// (`config_override_keys`, §16.3). Nothing changes for another kind. Runs
/// after [`split_env`], before [`assemble`].
///
/// For the Codex driver (D2): resuming a thread must never send a
/// per-thread `modelProvider` override. A resumed thread keeps the provider
/// it was started on, which every launch defines; the process default picked
/// here only applies to new threads, and Codex refuses an override that
/// differs from the thread's own provider.
pub fn route_codex_launch<'a>(
    plan: &mut InstancePlan,
    launch_env: &mut LaunchEnv,
    route: Option<CodexProviderRoute<'a>>,
    providers: &[CodexProviderRoute<'a>],
    env: &dyn LaunchEnvironment,
) -> Result<(), ResolveError> {
    let kind = plan.instance.kind();
    if catalog::record(kind).map(|record| record.protocol) != Some(Protocol::NativeCodex) {
        return Ok(());
    }
    let bound_id = plan
        .setting
        .as_ref()
        .and_then(|setting| setting.model_provider_id);
    let removed = plan.availability == Availability::Removed;
    if let (true, Some(provider_id), None, false) =
        (plan.codex_group, bound_id, route.as_ref(), removed)
    {
        return Err(ResolveError::BoundProviderUnavailable {
            instance: plan.instance.clone(),
            provider_id,
        });
    }
    if let (true, Some(route)) = (plan.codex_group, route.as_ref()) {
        if let Some(reason) = unusable_provider(route) {
            return Err(ResolveError::BoundProviderUnusable {
                instance: plan.instance.clone(),
                provider_id: route.provider_id,
                reason,
            });
        }
    }
    let case_insensitive = env.case_insensitive();
    let mut remove: BTreeSet<String> = std::mem::take(&mut launch_env.env_remove)
        .into_iter()
        .collect();
    if plan.codex_group {
        without_env_routing(launch_env, &mut remove, env);
    }

    let mut overrides: Vec<(String, String)> = Vec::new();
    let openai = |field: &str| format!("model_providers.{CODEX_OPENAI_PROVIDER_ID}.{field}");
    overrides.push((openai("name"), toml_string(CODEX_OPENAI_PROVIDER_NAME)));
    overrides.push((openai("wire_api"), toml_string("responses")));
    // Its own login, as on the built-in.
    overrides.push((openai("requires_openai_auth"), "true".to_owned()));
    let mut defined = BTreeSet::new();
    for provider in providers.iter().chain(route.as_ref()) {
        // A row Codex can't use is left out, never failing another launch.
        if unusable_provider(provider).is_some() || !defined.insert(provider.provider_id) {
            continue;
        }
        let keyed = !provider.api_key.trim().is_empty();
        let var = codex_provider_key_var(provider.provider_id);
        let mut ids = vec![codex_provider_id(provider.provider_id)];
        if plan.codex_config_provider == Some(provider.provider_id) {
            ids.push(CODEX_CONFIG_PROVIDER_ID.to_owned());
        }
        for id in ids {
            let key = |field: &str| format!("model_providers.{id}.{field}");
            overrides.push((key("name"), toml_string(&id)));
            overrides.push((key("base_url"), toml_string(provider.base_url)));
            overrides.push((key("wire_api"), toml_string("responses")));
            // Never the login in the account's `auth.json`, sent to another
            // endpoint: the key, when there is one, is the provider's own.
            overrides.push((key("requires_openai_auth"), "false".to_owned()));
            if keyed {
                overrides.push((key("env_key"), toml_string(&var)));
            }
        }
        if keyed {
            launch_env
                .env_set
                .retain(|name, _| !same_name(name, &var, case_insensitive));
            launch_env.env_set.insert(var, provider.api_key.to_owned());
        }
    }

    if plan.codex_group {
        let picked = match route.map(|route| route.provider_id).or(bound_id) {
            Some(provider_id) => codex_provider_id(provider_id),
            None => match env.codex_allowed_model_providers() {
                Some(allowed) if !allowed.iter().any(|id| id == CODEX_OPENAI_PROVIDER_ID) => {
                    CODEX_BUILT_IN_PROVIDER.to_owned()
                }
                _ => CODEX_OPENAI_PROVIDER_ID.to_owned(),
            },
        };
        overrides.push(("model_provider".to_owned(), toml_string(&picked)));
    }
    for (key, value) in overrides {
        plan.args.extend(config_override(kind, &key, &value));
    }
    launch_env.env_remove = without_set_names(remove, &launch_env.env_set, case_insensitive);
    Ok(())
}

/// The longest value a Windows environment variable holds, in UTF-16 units.
const MAX_ENV_VALUE_UNITS: usize = 32_767;

/// Why Codex can't use `provider` as a launch defines it, if it can't: a
/// key that can't be a variable's value, or an id that makes no variable
/// name ([`codex_provider_key_var`]). A row with no key (a local gateway that
/// takes none) is usable: it's defined without a key variable.
fn unusable_provider(provider: &CodexProviderRoute<'_>) -> Option<&'static str> {
    let key = provider.api_key;
    if provider.provider_id < 0 {
        Some("its id makes no environment variable name")
    } else if key.contains('\0') || key.encode_utf16().count() > MAX_ENV_VALUE_UNITS {
        Some("its API key can't be an environment variable's value")
    } else {
        None
    }
}

/// A Codex shadow group member's launch without the routing an env would
/// give it: [`CODEX_GROUP_ROUTE_VARS`] neither set nor inherited, a set
/// `CODEX_CONFIG` without its provider keys, an inherited one removed.
fn without_env_routing(
    launch_env: &mut LaunchEnv,
    remove: &mut BTreeSet<String>,
    env: &dyn LaunchEnvironment,
) {
    let case_insensitive = env.case_insensitive();
    launch_env.env_set.retain(|name, _| {
        !CODEX_GROUP_ROUTE_VARS
            .iter()
            .any(|var| same_name(name, var, case_insensitive))
    });
    remove.extend(CODEX_GROUP_ROUTE_VARS.iter().map(|var| (*var).to_owned()));

    let configs: Vec<String> = launch_env
        .env_set
        .keys()
        .filter(|name| same_name(name, CODEX_CONFIG_VAR, case_insensitive))
        .cloned()
        .collect();
    for name in configs {
        match without_route_keys(&launch_env.env_set[&name]) {
            Some(Some(kept)) => {
                launch_env.env_set.insert(name, kept);
            }
            Some(None) => {
                launch_env.env_set.remove(&name);
                remove.insert(name);
            }
            // Not a JSON object: codex-acp refuses it at startup, as written.
            None => {}
        }
    }
    // One Codeg's own environment hands down: removed whole, as the
    // resolver never sees its value (a set one above wins over it).
    remove.extend(
        env.inherited_names()
            .into_iter()
            .filter(|name| same_name(name, CODEX_CONFIG_VAR, case_insensitive)),
    );
}

/// A `CODEX_CONFIG` value without its provider keys: `Some(Some(_))` with what
/// is left, `Some(None)` when nothing is, `None` when it isn't a JSON object.
fn without_route_keys(raw: &str) -> Option<Option<String>> {
    let serde_json::Value::Object(mut config) =
        serde_json::from_str::<serde_json::Value>(raw.trim()).ok()?
    else {
        return None;
    };
    for key in CODEX_CONFIG_ROUTE_KEYS {
        config.remove(*key);
    }
    Some((!config.is_empty()).then(|| serde_json::Value::Object(config).to_string()))
}

/// The effective directory of each of `kind`'s roots, keyed by the root's
/// first variable, for a child launched with `runtime_env`; a root that
/// can't be located is left out.
pub fn home_dirs(
    kind: AgentType,
    runtime_env: &BTreeMap<String, String>,
    env: &dyn LaunchEnvironment,
) -> BTreeMap<String, PathBuf> {
    let Some(record) = catalog::record(kind) else {
        return BTreeMap::new();
    };
    record
        .home_vars
        .iter()
        .enumerate()
        .filter_map(|(root, vars)| {
            Some((
                vars.first()?.clone(),
                env.root_dir(kind, root, runtime_env).ok()?,
            ))
        })
        .collect()
}

/// The finished resolution: the caller's command with the instance's
/// arguments after it, the launch env, and the directories it names.
pub fn assemble(
    plan: &InstancePlan,
    command: LaunchCommand,
    launch_env: LaunchEnv,
    env: &dyn LaunchEnvironment,
    credential_binding: CredentialBinding,
    provider_binding: Option<ProviderBinding>,
) -> ResolvedLaunch {
    let home = home_dirs(plan.instance.kind(), &launch_env.to_runtime_env(), env);
    let mut args = command.args;
    args.extend(plan.args.iter().cloned());
    ResolvedLaunch {
        instance: plan.instance.clone(),
        program: command.program,
        args,
        env_set: launch_env.env_set,
        env_remove: launch_env.env_remove,
        home,
        credential_binding,
        provider_binding,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No real environment: the inherited variables, the case rule and the
    /// directories are the fixture's. A root resolves to its first variable
    /// as the overlay sets it (an empty value removes it) or Codeg's
    /// environment has it, else the fixture's default for the kind; a later
    /// root to `sessions` under the first, as the production rule does.
    struct Fixture {
        inherited: BTreeMap<String, String>,
        case_insensitive: bool,
        defaults: BTreeMap<String, PathBuf>,
        secrets: BTreeMap<String, String>,
        allowed_providers: Option<Vec<String>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                inherited: BTreeMap::new(),
                case_insensitive: false,
                defaults: BTreeMap::from([
                    ("claude_code".to_owned(), PathBuf::from("/fixture/home/.claude")),
                    ("codex".to_owned(), PathBuf::from("/fixture/home/.codex")),
                    ("pi".to_owned(), PathBuf::from("/fixture/home/.pi/agent")),
                ]),
                secrets: BTreeMap::new(),
                allowed_providers: None,
            }
        }

        /// Codeg's own environment has `names`, with a value of no meaning.
        fn inheriting(self, names: &[&str]) -> Self {
            let pairs: Vec<(&str, &str)> = names.iter().map(|name| (*name, "inherited")).collect();
            self.inheriting_values(&pairs)
        }

        fn inheriting_values(mut self, pairs: &[(&str, &str)]) -> Self {
            self.inherited.extend(
                pairs
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
            );
            self
        }
    }

    impl LaunchEnvironment for Fixture {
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
            let var = catalog::record(kind)
                .and_then(|record| record.home_vars.get(root)?.first())
                .ok_or(RootDirError::Unlocatable)?;
            let value = overlay.get(var).or_else(|| self.inherited.get(var));
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                return Ok(PathBuf::from(value));
            }
            if root == 0 {
                self.defaults
                    .get(&*kind.as_wire())
                    .cloned()
                    .ok_or(RootDirError::Unlocatable)
            } else {
                Ok(self.root_dir(kind, 0, overlay)?.join("sessions"))
            }
        }

        fn secret(&self, id: &str) -> Option<String> {
            self.secrets.get(id).cloned()
        }

        fn codex_allowed_model_providers(&self) -> Option<Vec<String>> {
            self.allowed_providers.clone()
        }
    }

    fn kind_row(kind: AgentType, env: &[(&str, &str)]) -> agent_setting::Model {
        let env: BTreeMap<&str, &str> = env.iter().copied().collect();
        agent_setting::Model {
            env_json: (!env.is_empty()).then(|| serde_json::to_string(&env).unwrap()),
            enabled: true,
            ..bare_setting(kind)
        }
    }

    fn row(id: &str, mode: &str, home: Option<&str>, share: Option<&str>) -> agent_instance::Model {
        let parsed: AgentInstanceId = id.parse().unwrap();
        agent_instance::Model {
            id: id.to_owned(),
            agent_type: parsed.kind().as_wire().into_owned(),
            slug: parsed.slug().unwrap().to_owned(),
            name: "Work".to_owned(),
            color: None,
            account_mode: mode.to_owned(),
            home_dir: home.map(str::to_owned),
            share_with: share.map(str::to_owned),
            env_json: None,
            secret_refs_json: None,
            model_provider_id: None,
            model_provider_protocol: None,
            model_provider_model: None,
            enabled: true,
            use_as_backup: true,
            backup_order: 1,
            defaults_json: None,
            favorite_models_json: None,
            instance_pinned_default: false,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
            removed_at: None,
        }
    }

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().unwrap()
    }

    fn env_of(plan: &InstancePlan) -> BTreeMap<String, String> {
        stored_env(
            plan.setting.as_ref().and_then(|s| s.env_json.as_deref()),
            "env",
            "test",
        )
    }

    fn data_dir() -> PathBuf {
        PathBuf::from("/fixture/data")
    }

    fn plan_of(
        instance: &str,
        kind: &agent_setting::Model,
        added: &[agent_instance::Model],
        fixture: &Fixture,
    ) -> Result<InstancePlan, ResolveError> {
        plan(
            &id(instance),
            InstanceRows {
                kind_row: Some(kind),
                added,
            },
            &data_dir(),
            &[],
            fixture,
        )
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// `path` (written `/a/b`) made absolute on this platform: Windows
    /// wants a drive.
    fn abs(path: &str) -> String {
        if cfg!(windows) {
            format!("C:{}", path.replace('/', "\\"))
        } else {
            path.to_owned()
        }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// `sessions` under `dir`, as `Path::join` spells it on this platform.
    fn sessions_of(dir: &str) -> String {
        Path::new(dir).join("sessions").to_string_lossy().into_owned()
    }

    #[test]
    fn the_default_instance_is_its_kind_row_as_it_was() {
        let fixture = Fixture::new().inheriting(&["ANTHROPIC_API_KEY", "PATH"]);
        let kind = kind_row(
            AgentType::ClaudeCode,
            &[("ANTHROPIC_API_KEY", "sk-kind"), ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "8000")],
        );
        let plan = plan_of("claude_code", &kind, &[], &fixture).unwrap();
        assert_eq!(plan.setting.as_ref(), Some(&kind));
        assert_eq!(plan.availability, Availability::Enabled);
        assert!(plan.home_remove.is_empty() && plan.args.is_empty());
        assert!(plan.home_set.is_empty() && plan.credential_slots.is_empty());
        assert!(!plan.codex_group);

        let env = split_env(
            &plan,
            BTreeMap::from([
                ("ANTHROPIC_API_KEY".to_owned(), "sk-kind".to_owned()),
                ("CLINE_PROVIDER".to_owned(), String::new()),
                (CLAUDE_SECURE_STORAGE_VAR.to_owned(), "/somewhere".to_owned()),
            ]),
            &fixture,
        );
        // The default Claude leaves CLAUDE_CONFIG_DIR unset, keeps what Codeg
        // and its kind give it, and only loses the keychain renamer.
        assert_eq!(
            env.env_set,
            BTreeMap::from([("ANTHROPIC_API_KEY".to_owned(), "sk-kind".to_owned())])
        );
        assert_eq!(
            env.env_remove,
            strings(&[CLAUDE_SECURE_STORAGE_VAR, "CLINE_PROVIDER"])
        );

        let disabled = agent_setting::Model {
            enabled: false,
            ..kind
        };
        let plan = plan_of("claude_code", &disabled, &[], &fixture).unwrap();
        assert_eq!(plan.availability, Availability::KindDisabled);
    }

    #[test]
    fn a_kind_without_a_row_launches_its_default_as_before() {
        let plan = plan(
            &id("codex"),
            InstanceRows {
                kind_row: None,
                added: &[],
            },
            &data_dir(),
            &[],
            &Fixture::new(),
        )
        .unwrap();
        assert_eq!(plan.setting, None);
        assert_eq!(plan.availability, Availability::Enabled);
        assert!(!plan.codex_group);
    }

    #[test]
    fn a_separate_folder_runs_in_the_kinds_own_home_variable() {
        let fixture = Fixture::new();
        for (kind, instance, var) in [
            (AgentType::ClaudeCode, "claude_code@work", "CLAUDE_CONFIG_DIR"),
            (AgentType::Codex, "codex@work", "CODEX_HOME"),
            (AgentType::Pi, "pi@work", "PI_CODING_AGENT_DIR"),
            (AgentType::Gemini, "gemini@work", "GEMINI_CLI_HOME"),
            (AgentType::Grok, "grok@work", "GROK_HOME"),
        ] {
            let setting = kind_row(kind, &[]);
            // Codeg's own folder under the data dir when none is named …
            let managed = plan_of(
                instance,
                &setting,
                &[row(instance, "separate_folder", None, None)],
                &fixture,
            )
            .unwrap();
            let expected = data_dir()
                .join("agent-homes")
                .join(instance)
                .to_string_lossy()
                .into_owned();
            assert_eq!(
                env_of(&managed).get(var).map(String::as_str),
                Some(expected.as_str()),
                "{instance}"
            );
            assert_eq!(managed.home_set, map(&[(var, expected.as_str())]));
            // … else the typed folder exactly as stored, never resolved.
            let typed = "/Volumes/Work Disk/My Agent Home ";
            let typed_plan = plan_of(
                instance,
                &setting,
                &[row(instance, "separate_folder", Some(typed), None)],
                &fixture,
            )
            .unwrap();
            assert_eq!(
                env_of(&typed_plan).get(var).map(String::as_str),
                Some(typed)
            );
            assert!(!env_of(&typed_plan).contains_key("HOME"), "{instance}");
        }
    }

    #[test]
    fn a_separate_home_never_falls_back_to_the_default_directories() {
        let fixture = Fixture::new();
        let pi = kind_row(
            AgentType::Pi,
            &[("PI_CODING_AGENT_SESSION_DIR", "/fixture/home/.pi/agent/sessions")],
        );
        let plan = plan_of(
            "pi@solo",
            &pi,
            &[row("pi@solo", "separate_folder", Some("/work/pi"), None)],
            &fixture,
        )
        .unwrap();
        assert_eq!(plan.home_remove, strings(&["PI_CODING_AGENT_SESSION_DIR"]));
        assert!(!env_of(&plan).contains_key("PI_CODING_AGENT_SESSION_DIR"));
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert!(env
            .env_remove
            .contains(&"PI_CODING_AGENT_SESSION_DIR".to_owned()));

        let codex = kind_row(AgentType::Codex, &[]);
        let plan = plan_of(
            "codex@solo",
            &codex,
            &[row("codex@solo", "separate_folder", Some("/work/codex"), None)],
            &fixture,
        )
        .unwrap();
        assert_eq!(plan.home_remove, strings(&[CODEX_SQLITE_HOME_VAR]));
    }

    #[test]
    fn an_added_instance_inherits_its_kinds_env_without_credentials() {
        let mut fixture = Fixture::new();
        fixture
            .secrets
            .insert("agent-instance:claude_code@work:token".to_owned(), "tok-secret".to_owned());
        let kind = kind_row(
            AgentType::ClaudeCode,
            &[
                ("ANTHROPIC_API_KEY", "sk-kind"),
                ("ANTHROPIC_BASE_URL", "https://gw.example"),
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
                ("ANTHROPIC_MODEL", "opus"),
                ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "8000"),
                ("GEMINI_API_KEY", "kept-for-claude"),
            ],
        );
        let mut work = row("claude_code@work", "separate_folder", Some("/work/claude"), None);
        work.env_json =
            Some(r#"{"DISABLE_AUTOUPDATER":"1","CLAUDE_CONFIG_DIR":"/ignored"}"#.to_owned());
        work.secret_refs_json = Some(
            r#"{"ANTHROPIC_AUTH_TOKEN":"agent-instance:claude_code@work:token","X":"gone"}"#
                .to_owned(),
        );
        let plan = plan(
            &id("claude_code@work"),
            InstanceRows {
                kind_row: Some(&kind),
                added: &[work],
            },
            &data_dir(),
            &["GEMINI_API_KEY"],
            &fixture,
        )
        .unwrap();
        assert_eq!(
            env_of(&plan),
            BTreeMap::from([
                ("ANTHROPIC_AUTH_TOKEN".to_owned(), "tok-secret".to_owned()),
                ("ANTHROPIC_MODEL".to_owned(), "opus".to_owned()),
                ("CLAUDE_CODE_MAX_OUTPUT_TOKENS".to_owned(), "8000".to_owned()),
                // Its home as stored wins over a home its own env names.
                ("CLAUDE_CONFIG_DIR".to_owned(), "/work/claude".to_owned()),
                ("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned()),
            ])
        );
        assert_eq!(plan.credential_slots, strings(&["GEMINI_API_KEY"]));
    }

    #[test]
    fn claude_credential_removal_is_prefix_based() {
        let inherited = strings(&[
            "PATH",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_FOUNDRY_API_KEY",
            "ANTHROPIC_VERTEX_PROJECT_ID",
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "CLAUDE_CODE_USE_MANTLE",
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_SOMETHING_FILE_DESCRIPTOR",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            "OPENAI_API_KEY",
        ]);
        let removed = credential_removals(AgentType::ClaudeCode, &inherited, false);
        for name in CLAUDE_KEY_VARS
            .iter()
            .chain(CLAUDE_TOKEN_HANDOFF_VARS)
            .chain(CLAUDE_PROVIDER_SWITCH_VARS)
            .chain(CLAUDE_ROUTE_VARS)
            .chain(PROVIDER_SELECTOR_VARS)
            .chain(&[
                "ANTHROPIC_FOUNDRY_API_KEY",
                "ANTHROPIC_VERTEX_PROJECT_ID",
                "CLAUDE_CODE_USE_MANTLE",
                "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
                "CLAUDE_CODE_SOMETHING_FILE_DESCRIPTOR",
                "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
                "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
                "ANTHROPIC_PROFILE",
            ])
        {
            assert!(removed.contains(&(*name).to_owned()), "{name} must go");
        }
        for name in [
            "PATH",
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            "OPENAI_API_KEY",
            CLAUDE_SECURE_STORAGE_VAR,
        ] {
            assert!(!removed.contains(&name.to_owned()), "{name} must stay");
        }
        let mut sorted = removed.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(removed, sorted);

        let codex = credential_removals(AgentType::Codex, &inherited, false);
        assert_eq!(
            codex,
            strings(&[
                "CODEX_ACCESS_TOKEN",
                "CODEX_API_KEY",
                "CODEX_CONFIG",
                "MODEL_PROVIDER",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL",
            ])
        );
        // A kind whose CLI reads no credential variable Codeg knows of.
        assert!(credential_removals(AgentType::OpenClaw, &inherited, false).is_empty());
    }

    #[test]
    fn every_kind_with_credential_variables_names_them() {
        let inherited = strings(&["PATH", "HOME", "RUST_LOG"]);
        let cases: [(AgentType, &[&str]); 8] = [
            (
                AgentType::Gemini,
                &[
                    "GEMINI_API_KEY",
                    "GOOGLE_API_KEY",
                    "GOOGLE_GEMINI_BASE_URL",
                    "GOOGLE_CLOUD_ACCESS_TOKEN",
                    "CODE_ASSIST_ENDPOINT",
                ],
            ),
            (
                AgentType::Antigravity,
                &["AGY_LLM_GATEWAY_URL", "AGY_LLM_GATEWAY_API_KEY", "GEMINI_API_KEY"],
            ),
            (
                AgentType::KimiCode,
                &["KIMI_MODEL_API_KEY", "KIMI_MODEL_BASE_URL", "KIMI_CODE_BASE_URL"],
            ),
            (
                AgentType::Grok,
                &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "GROK_AUTH_PATH"],
            ),
            (
                AgentType::Cursor,
                &["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN", "GROK_BUILD_API_KEY"],
            ),
            (
                AgentType::Pi,
                &[
                    "ANTHROPIC_API_KEY",
                    "OPENAI_API_KEY",
                    "XAI_API_KEY",
                    "OPENROUTER_API_KEY",
                    "GOOGLE_CLOUD_API_KEY",
                    "QWEN_TOKEN_PLAN_API_KEY",
                    "QWEN_TOKEN_PLAN_CN_API_KEY",
                ],
            ),
            (
                AgentType::OpenCode,
                &["OPENCODE_AUTH_CONTENT", "OPENCODE_API_KEY"],
            ),
            (
                AgentType::Hermes,
                &["OPENROUTER_API_KEY", "OPENROUTER_BASE_URL", "ANTHROPIC_API_KEY"],
            ),
        ];
        for (kind, names) in cases {
            let removed = credential_removals(kind, &inherited, false);
            for name in names {
                assert!(removed.contains(&(*name).to_owned()), "{kind}: {name}");
                assert!(is_credential_var(kind, name, false), "{kind}: {name}");
            }
            for name in &inherited {
                assert!(!removed.contains(name), "{kind}: {name}");
            }
        }
    }

    #[test]
    fn an_added_instance_of_any_kind_inherits_no_credential() {
        // OpenCode keeps one home, so its accounts are presets.
        let cases: [(AgentType, &str, &str, &[&str]); 8] = [
            (
                AgentType::Gemini,
                "gemini@work",
                "separate_folder",
                &["GEMINI_API_KEY", "GOOGLE_GEMINI_BASE_URL"],
            ),
            (
                AgentType::Grok,
                "grok@work",
                "separate_folder",
                &["XAI_API_KEY", "GROK_AUTH_PATH"],
            ),
            (
                AgentType::KimiCode,
                "kimi_code@work",
                "separate_folder",
                &["KIMI_MODEL_API_KEY"],
            ),
            (AgentType::Cursor, "cursor@work", "separate_folder", &["CURSOR_API_KEY"]),
            (
                AgentType::Antigravity,
                "antigravity@work",
                "separate_folder",
                &["AGY_LLM_GATEWAY_API_KEY"],
            ),
            (
                AgentType::Pi,
                "pi@work",
                "separate_folder",
                &["ANTHROPIC_API_KEY", "GOOGLE_CLOUD_API_KEY", "QWEN_TOKEN_PLAN_API_KEY"],
            ),
            (
                AgentType::OpenCode,
                "open_code@work",
                "preset",
                &["OPENCODE_AUTH_CONTENT", "OPENCODE_API_KEY"],
            ),
            (
                AgentType::Hermes,
                "hermes@work",
                "separate_folder",
                &["OPENROUTER_API_KEY", "OPENROUTER_BASE_URL"],
            ),
        ];
        for (kind, instance, mode, names) in cases {
            let mut inherited = names.to_vec();
            inherited.push("PATH");
            let fixture = Fixture::new().inheriting(&inherited);
            let kind_vars: Vec<(&str, &str)> = names.iter().map(|name| (*name, "kind")).collect();
            let setting = kind_row(kind, &kind_vars);
            let home = (mode == "separate_folder").then_some("/work/x");
            let plan = plan_of(instance, &setting, &[row(instance, mode, home, None)], &fixture)
                .unwrap();
            let env = split_env(&plan, env_of(&plan), &fixture);
            for name in names {
                assert!(!env.env_set.contains_key(*name), "{instance}: {name} set");
                assert!(
                    env.env_remove.contains(&(*name).to_owned()),
                    "{instance}: {name} inherited"
                );
            }
            assert!(!env.env_remove.contains(&"PATH".to_owned()), "{instance}");

            // One the instance names itself is the one it gets.
            let mut own = row(instance, mode, home, None);
            own.env_json = Some(serde_json::to_string(&map(&[(names[0], "own")])).unwrap());
            let plan = plan_of(instance, &setting, &[own], &fixture).unwrap();
            let env = split_env(&plan, env_of(&plan), &fixture);
            assert_eq!(
                env.env_set.get(names[0]).map(String::as_str),
                Some("own"),
                "{instance}"
            );
            assert!(!env.env_remove.contains(&names[0].to_owned()), "{instance}");
        }
    }

    #[test]
    fn a_kinds_credential_slots_only_come_from_the_instance() {
        let mut fixture = Fixture::new().inheriting(&[
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_BASE_URL",
            "GEMINI_API_KEY",
        ]);
        fixture
            .secrets
            .insert("agent-instance:gemini@own:key".to_owned(), "own-key".to_owned());
        fn plan_with(
            instance: &str,
            kind: &agent_setting::Model,
            added: &[agent_instance::Model],
            slots: &[&str],
            fixture: &Fixture,
        ) -> InstancePlan {
            plan(
                &id(instance),
                InstanceRows {
                    kind_row: Some(kind),
                    added,
                },
                &data_dir(),
                slots,
                fixture,
            )
            .unwrap()
        }
        // A kind with no named list: its slots (the endpoint and key the
        // funnel fills) are never inherited, from its kind or from Codeg.
        let deepseek = kind_row(AgentType::DeepSeek, &[("DEEPSEEK_API_KEY", "sk-kind")]);
        let added = [row("deepseek@work", "separate_folder", Some("/work/dsh"), None)];
        let slots = ["DEEPSEEK_BASE_URL", "DEEPSEEK_API_KEY"];
        let plan = plan_with("deepseek@work", &deepseek, &added, &slots, &fixture);
        assert!(!env_of(&plan).contains_key("DEEPSEEK_API_KEY"));
        let env = split_env(&plan, env_of(&plan), &fixture);
        for slot in slots {
            assert!(env.env_remove.contains(&slot.to_owned()), "{slot}");
        }

        // Its own env and secrets still win; a secret missing from the
        // keyring leaves the variable removed, never Codeg's.
        let gemini = kind_row(AgentType::Gemini, &[]);
        let mut own = row("gemini@own", "separate_folder", Some("/work/g1"), None);
        own.secret_refs_json =
            Some(r#"{"GEMINI_API_KEY":"agent-instance:gemini@own:key"}"#.to_owned());
        let mut missing = row("gemini@missing", "separate_folder", Some("/work/g2"), None);
        missing.secret_refs_json =
            Some(r#"{"GEMINI_API_KEY":"agent-instance:gemini@missing:key"}"#.to_owned());
        let mut typed = row("gemini@typed", "separate_folder", Some("/work/g3"), None);
        typed.env_json = Some(r#"{"GOOGLE_GEMINI_BASE_URL":"https://gw.example"}"#.to_owned());
        let added = [own, missing, typed];

        let plan = plan_with("gemini@own", &gemini, &added, &[], &fixture);
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(
            env.env_set.get("GEMINI_API_KEY").map(String::as_str),
            Some("own-key")
        );
        assert!(!env.env_remove.contains(&"GEMINI_API_KEY".to_owned()));

        let plan = plan_with("gemini@missing", &gemini, &added, &[], &fixture);
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert!(!env.env_set.contains_key("GEMINI_API_KEY"));
        assert!(env.env_remove.contains(&"GEMINI_API_KEY".to_owned()));

        let plan = plan_with("gemini@typed", &gemini, &added, &[], &fixture);
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(
            env.env_set.get("GOOGLE_GEMINI_BASE_URL").map(String::as_str),
            Some("https://gw.example")
        );
        assert!(!env
            .env_remove
            .contains(&"GOOGLE_GEMINI_BASE_URL".to_owned()));
        assert!(env.env_remove.contains(&"GEMINI_API_KEY".to_owned()));
    }

    #[test]
    fn names_compare_case_insensitively_on_windows() {
        let inherited = strings(&[
            "anthropic_api_key",
            "Claude_Code_Use_Vertex",
            "Anthropic_Model",
        ]);
        let windows = credential_removals(AgentType::ClaudeCode, &inherited, true);
        assert!(windows.contains(&"anthropic_api_key".to_owned()));
        assert!(windows.contains(&"Claude_Code_Use_Vertex".to_owned()));
        assert!(!windows.contains(&"Anthropic_Model".to_owned()));
        let unix = credential_removals(AgentType::ClaudeCode, &inherited, false);
        assert!(!unix.iter().any(|name| inherited.contains(name)));

        // A name the launch sets is never removed, in any spelling.
        let mut fixture = Fixture::new().inheriting(&["anthropic_base_url", "anthropic_api_key"]);
        fixture.case_insensitive = true;
        let kind = kind_row(AgentType::ClaudeCode, &[]);
        let plan = plan_of(
            "claude_code@gw",
            &kind,
            &[row("claude_code@gw", "preset", None, None)],
            &fixture,
        )
        .unwrap();
        let env = split_env(
            &plan,
            BTreeMap::from([
                ("ANTHROPIC_BASE_URL".to_owned(), "https://gw.example".to_owned()),
                ("claude_securestorage_config_dir".to_owned(), "/x".to_owned()),
            ]),
            &fixture,
        );
        assert!(!env
            .env_remove
            .iter()
            .any(|name| name.eq_ignore_ascii_case("ANTHROPIC_BASE_URL")));
        assert!(env.env_remove.contains(&"anthropic_api_key".to_owned()));
        assert_eq!(
            env.env_set,
            BTreeMap::from([("ANTHROPIC_BASE_URL".to_owned(), "https://gw.example".to_owned())])
        );
    }

    #[test]
    fn an_added_instance_keeps_what_its_own_configuration_sets() {
        let fixture = Fixture::new().inheriting(&["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"]);
        let kind = kind_row(AgentType::ClaudeCode, &[]);
        let plan = plan_of(
            "claude_code@work",
            &kind,
            &[row("claude_code@work", "separate_folder", Some("/work/claude"), None)],
            &fixture,
        )
        .unwrap();
        // Its own settings file names a gateway: that applies, the inherited
        // key and Codeg's own gateway don't.
        let mut runtime = env_of(&plan);
        runtime.insert("ANTHROPIC_BASE_URL".to_owned(), "https://own.example".to_owned());
        let env = split_env(&plan, runtime, &fixture);
        assert_eq!(
            env.env_set.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://own.example")
        );
        assert!(!env.env_remove.contains(&"ANTHROPIC_BASE_URL".to_owned()));
        assert!(env.env_remove.contains(&"ANTHROPIC_API_KEY".to_owned()));
        assert!(env.env_remove.contains(&CLAUDE_SECURE_STORAGE_VAR.to_owned()));
    }

    #[test]
    fn an_added_home_is_the_resolvers_whatever_else_names_it() {
        let mut fixture = Fixture::new();
        fixture.case_insensitive = true;
        let kind = kind_row(
            AgentType::ClaudeCode,
            &[
                ("CLAUDE_CONFIG_DIR", "/kind/claude"),
                ("claude_config_dir", "/kind/lower"),
                ("HOME", "/kind/home"),
                ("DISABLE_AUTOUPDATER", "1"),
            ],
        );
        let mut work = row("claude_code@work", "separate_folder", Some("/work/claude"), None);
        work.env_json = Some(
            r#"{"Claude_Config_Dir":"/own/env","HOME":"/own/home","UserProfile":"C:\\own"}"#
                .to_owned(),
        );
        let plan = plan_of("claude_code@work", &kind, &[work], &fixture).unwrap();
        assert_eq!(
            env_of(&plan),
            map(&[
                ("CLAUDE_CONFIG_DIR", "/work/claude"),
                ("DISABLE_AUTOUPDATER", "1"),
            ])
        );

        // The agent's own config file names other homes (its `env` block):
        // the resolver's stands, in one spelling, and HOME stays Codeg's.
        let env = split_env(
            &plan,
            map(&[
                ("CLAUDE_CONFIG_DIR", "/native"),
                ("claude_config_dir", "/native/lower"),
                ("HOME", "/native/home"),
                ("DISABLE_AUTOUPDATER", "1"),
            ]),
            &fixture,
        );
        assert_eq!(
            env.env_set,
            map(&[
                ("CLAUDE_CONFIG_DIR", "/work/claude"),
                ("DISABLE_AUTOUPDATER", "1"),
            ])
        );
        assert!(!env.env_remove.iter().any(|name| {
            name.eq_ignore_ascii_case("HOME") || name.eq_ignore_ascii_case("CLAUDE_CONFIG_DIR")
        }));

        // What would move a Pi home's sessions out of it is never set either.
        let pi = kind_row(AgentType::Pi, &[]);
        let mut solo = row("pi@solo", "separate_folder", Some("/work/pi"), None);
        solo.env_json = Some(r#"{"PI_CODING_AGENT_SESSION_DIR":"/elsewhere"}"#.to_owned());
        let fixture = Fixture::new();
        let plan = plan_of("pi@solo", &pi, &[solo], &fixture).unwrap();
        assert!(!env_of(&plan).contains_key("PI_CODING_AGENT_SESSION_DIR"));
        let env = split_env(
            &plan,
            map(&[
                ("PI_CODING_AGENT_DIR", "/native"),
                ("PI_CODING_AGENT_SESSION_DIR", "/native/sessions"),
            ]),
            &fixture,
        );
        assert_eq!(env.env_set, map(&[("PI_CODING_AGENT_DIR", "/work/pi")]));
        assert!(env
            .env_remove
            .contains(&"PI_CODING_AGENT_SESSION_DIR".to_owned()));

        // The default instance is its kind row as it was.
        let plan = plan_of("claude_code", &kind, &[], &fixture).unwrap();
        let env = split_env(&plan, map(&[("HOME", "/kind/home")]), &fixture);
        assert_eq!(env.env_set, map(&[("HOME", "/kind/home")]));
    }

    #[test]
    fn a_history_kept_under_each_workspace_is_never_shared() {
        // The base's database is wherever a relative path puts it: under
        // each workspace, so no one directory for a shadow to share.
        let fixture = Fixture::new();
        let kind = kind_row(
            AgentType::Codex,
            &[("CODEX_HOME", "/base/codex"), (CODEX_SQLITE_HOME_VAR, "db")],
        );
        let shadow = [row("codex@shadow", "share_history", None, None)];
        let refused = plan_of("codex@shadow", &kind, &shadow, &fixture).unwrap_err();
        assert!(matches!(
            &refused,
            ResolveError::SharedHistoryPerWorkspace { why, .. } if why.contains("db")
        ));
        assert!(refused.to_string().contains("codex@shadow can't share the history of codex"));

        // Windows: the base's database in any spelling.
        let mut fixture = Fixture::new();
        fixture.case_insensitive = true;
        let (base_codex, base_db) = (abs("/base/codex"), abs("/base/db"));
        let kind = kind_row(
            AgentType::Codex,
            &[
                ("CODEX_HOME", base_codex.as_str()),
                ("codex_sqlite_home", base_db.as_str()),
            ],
        );
        let plan = plan_of("codex@shadow", &kind, &shadow, &fixture).unwrap();
        assert_eq!(
            plan.home_set.get(CODEX_SQLITE_HOME_VAR).map(String::as_str),
            Some(base_db.as_str())
        );

        // Of several spellings the last, the one the spawn applies, wins:
        // here the absolute one, so the relative one doesn't refuse.
        let kind = kind_row(
            AgentType::Codex,
            &[
                ("CODEX_HOME", base_codex.as_str()),
                ("Codex_Sqlite_Home", "relative"),
                ("codex_sqlite_home", base_db.as_str()),
            ],
        );
        let plan = plan_of("codex@shadow", &kind, &shadow, &fixture).unwrap();
        assert_eq!(
            plan.home_set.get(CODEX_SQLITE_HOME_VAR).map(String::as_str),
            Some(base_db.as_str())
        );
        // And the other way round, the relative one refuses.
        let kind = kind_row(
            AgentType::Codex,
            &[
                ("CODEX_HOME", base_codex.as_str()),
                ("Codex_Sqlite_Home", base_db.as_str()),
                ("codex_sqlite_home", "relative"),
            ],
        );
        assert!(matches!(
            plan_of("codex@shadow", &kind, &shadow, &fixture),
            Err(ResolveError::SharedHistoryPerWorkspace { why, .. }) if why.contains("relative")
        ));
    }

    #[test]
    fn a_codex_shadow_home_runs_over_its_base() {
        let fixture = Fixture::new();
        let base = abs("/base/codex");
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", base.as_str())]);
        let shadow = row("codex@shadow", "share_history", None, None);
        let plan = plan_of("codex@shadow", &kind, std::slice::from_ref(&shadow), &fixture).unwrap();
        let shadow_dir = data_dir().join("agent-homes").join("codex@shadow");
        assert_eq!(
            env_of(&plan),
            BTreeMap::from([
                ("CODEX_HOME".to_owned(), shadow_dir.to_string_lossy().into_owned()),
                (CODEX_SQLITE_HOME_VAR.to_owned(), base.clone()),
            ])
        );
        assert_eq!(
            plan.args,
            strings(&["-c", "cli_auth_credentials_store=\"file\""])
        );
        assert!(plan.codex_group);
        assert!(plan.home_remove.is_empty());

        // Bound to a provider: the binding rides the setting.
        let mut bound = shadow.clone();
        bound.model_provider_id = Some(7);
        let plan = plan_of("codex@shadow", &kind, &[bound], &fixture).unwrap();
        assert_eq!(
            plan.setting.as_ref().and_then(|s| s.model_provider_id),
            Some(7)
        );

        // A shadow of a shadow shares the first one's base.
        let second = row("codex@second", "share_history", None, Some("codex@shadow"));
        let plan = plan_of("codex@second", &kind, &[shadow.clone(), second], &fixture).unwrap();
        assert_eq!(
            env_of(&plan).get(CODEX_SQLITE_HOME_VAR).map(String::as_str),
            Some(base.as_str())
        );

        // A shadow that is its own base is refused.
        let same = row("codex@same", "share_history", Some(base.as_str()), None);
        assert!(matches!(
            plan_of("codex@same", &kind, &[same], &fixture),
            Err(ResolveError::ShadowIsBase { .. })
        ));
    }

    #[test]
    fn every_member_of_a_codex_group_knows_it() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let shadow = row("codex@shadow", "share_history", None, None);
        let added = [
            shadow.clone(),
            row("codex@solo", "separate_folder", Some("/work/solo"), None),
            row("codex@solo-shadow", "share_history", None, Some("codex@solo")),
            row("codex@gw", "preset", None, None),
            row("codex@solo-gw", "preset", None, Some("codex@solo")),
            row("codex@other", "separate_folder", Some("/work/other"), None),
        ];
        let group = |raw: &str, added: &[agent_instance::Model]| {
            plan_of(raw, &kind, added, &fixture).unwrap().codex_group
        };
        // The shadows, the bases they share (the kind's own home or a
        // separate folder), and the presets on a base.
        for raw in [
            "codex",
            "codex@shadow",
            "codex@solo",
            "codex@solo-shadow",
            "codex@gw",
            "codex@solo-gw",
        ] {
            assert!(group(raw, &added), "{raw}");
        }
        assert!(!group("codex@other", &added));

        // A deleted shadow leaves its base on its own.
        let mut gone = shadow;
        gone.removed_at = Some(DateTime::<Utc>::UNIX_EPOCH);
        assert!(!group("codex", std::slice::from_ref(&gone)));
        assert!(group("codex@shadow", &[gone]));

        // Pi shares sessions, not a provider table.
        let pi = kind_row(AgentType::Pi, &[]);
        let sharer = row("pi@sharer", "share_history", Some("/work/pi"), None);
        assert!(!plan_of("pi", &pi, std::slice::from_ref(&sharer), &fixture)
            .unwrap()
            .codex_group);
        assert!(!plan_of("pi@sharer", &pi, &[sharer], &fixture)
            .unwrap()
            .codex_group);
    }

    #[test]
    fn every_member_of_a_codex_group_picks_its_own_provider() {
        let fixture = Fixture::new().inheriting(&["OPENAI_BASE_URL", "PATH"]);
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let added = [
            row("codex@shadow", "share_history", None, None),
            row("codex@other", "separate_folder", Some("/work/other"), None),
        ];
        // What the funnel made of the shared config.toml and the bound
        // provider, and an inherited gateway.
        let stale = map(&[
            ("OPENAI_BASE_URL", "https://stale.example/v1"),
            ("OPENAI_API_KEY", "sk-stale"),
            ("MODEL_PROVIDER", "codeg"),
            ("CODEX_CONFIG", r#"{"model_provider":"codeg","hooks":{"a":1}}"#),
            ("RUST_LOG", "info"),
        ]);

        // On its login: OpenAI's provider under Codeg's id, no env routing at
        // all.
        let mut plan = plan_of("codex", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, stale.clone(), &fixture);
        route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
        assert_eq!(plan.args, on_openai());
        assert_eq!(
            env.env_set,
            map(&[("CODEX_CONFIG", r#"{"hooks":{"a":1}}"#), ("RUST_LOG", "info")])
        );
        for name in CODEX_GROUP_ROUTE_VARS {
            assert!(env.env_remove.contains(&(*name).to_owned()), "{name}");
        }

        // Bound: its provider defined and picked on argv, the key in the
        // provider's own variable.
        let mut plan = plan_of("codex@shadow", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, stale.clone(), &fixture);
        let route = CodexProviderRoute {
            provider_id: 7,
            base_url: "https://api.example.com/v1",
            api_key: "sk-bound",
        };
        route_codex_launch(&mut plan, &mut env, Some(route), &[route], &fixture).unwrap();
        let mut expected = strings(&["-c", "cli_auth_credentials_store=\"file\""]);
        expected.extend(openai_defined());
        expected.extend(provider_defined(7, "https://api.example.com/v1", true));
        expected.extend(strings(&["-c", "model_provider=\"codeg-provider-7\""]));
        assert_eq!(plan.args, expected);
        let key_var = codex_provider_key_var(7);
        assert_eq!(key_var, "CODEG_PROVIDER_7_API_KEY");
        assert_eq!(env.env_set.get(&key_var).map(String::as_str), Some("sk-bound"));
        assert!(!env.env_remove.contains(&key_var));
        assert!(!env.env_set.contains_key("OPENAI_API_KEY"));
        assert!(!env.env_set.contains_key("OPENAI_BASE_URL"));
        assert!(!plan.args.iter().any(|arg| arg.contains("sk-bound")));


        // Not in the group: the definitions only, its env as it was.
        let mut plan = plan_of("codex@other", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, stale, &fixture);
        let before = env.clone();
        route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
        assert_eq!(plan.args, openai_defined());
        assert_eq!(env, before);
    }

    /// OpenAI's provider under Codeg's id, as every Codex launch defines it.
    fn openai_defined() -> Vec<String> {
        strings(&[
            "-c",
            "model_providers.codeg-openai.name=\"OpenAI\"",
            "-c",
            "model_providers.codeg-openai.wire_api=\"responses\"",
            "-c",
            "model_providers.codeg-openai.requires_openai_auth=true",
        ])
    }

    /// A Codeg provider row as every Codex launch defines it.
    fn provider_defined(id: i32, base_url: &str, keyed: bool) -> Vec<String> {
        let provider = codex_provider_id(id);
        let mut args = vec![
            "-c".to_owned(),
            format!("model_providers.{provider}.name=\"{provider}\""),
            "-c".to_owned(),
            format!("model_providers.{provider}.base_url=\"{base_url}\""),
            "-c".to_owned(),
            format!("model_providers.{provider}.wire_api=\"responses\""),
            "-c".to_owned(),
            format!("model_providers.{provider}.requires_openai_auth=false"),
        ];
        if keyed {
            let var = codex_provider_key_var(id);
            args.push("-c".to_owned());
            args.push(format!("model_providers.{provider}.env_key=\"{var}\""));
        }
        args
    }

    /// The arguments an unbound Codex group member gets.
    fn on_openai() -> Vec<String> {
        let mut args = openai_defined();
        args.extend(strings(&["-c", "model_provider=\"codeg-openai\""]));
        args
    }

    #[test]
    fn a_thread_from_before_the_group_resumes_on_every_member_of_it() {
        // The default account ran on `codeg`, which its config.toml defined
        // until the group was made: each member of its group defines it, as
        // the provider that account is bound to.
        let fixture = Fixture::new();
        let mut kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        kind.model_provider_id = Some(7);
        let added = [
            row("codex@shadow", "share_history", None, None),
            row("codex@on-base", "preset", None, None),
            row("codex@solo", "separate_folder", Some("/work/solo"), None),
            row("codex@solo-shadow", "share_history", None, Some("codex@solo")),
        ];
        let rows = [
            CodexProviderRoute {
                provider_id: 7,
                base_url: "https://seven.example/v1",
                api_key: "sk-seven",
            },
            CodexProviderRoute {
                provider_id: 8,
                base_url: "https://eight.example/v1",
                api_key: "sk-eight",
            },
        ];
        let launch = |instance: &str, added: &[agent_instance::Model]| {
            let mut plan = plan_of(instance, &kind, added, &fixture).unwrap();
            let mut env = split_env(&plan, BTreeMap::new(), &fixture);
            let route = (instance == "codex").then_some(rows[0]);
            route_codex_launch(&mut plan, &mut env, route, &rows, &fixture).unwrap();
            assert_eq!(
                env.env_set.get(&codex_provider_key_var(7)).map(String::as_str),
                Some("sk-seven"),
                "{instance}"
            );
            plan.args
        };
        let codeg = strings(&[
            "-c",
            "model_providers.codeg.name=\"codeg\"",
            "-c",
            "model_providers.codeg.base_url=\"https://seven.example/v1\"",
            "-c",
            "model_providers.codeg.wire_api=\"responses\"",
            "-c",
            "model_providers.codeg.requires_openai_auth=false",
            "-c",
            "model_providers.codeg.env_key=\"CODEG_PROVIDER_7_API_KEY\"",
        ]);
        let mut expected = openai_defined();
        expected.extend(provider_defined(7, "https://seven.example/v1", true));
        expected.extend(codeg);
        expected.extend(provider_defined(8, "https://eight.example/v1", true));
        let pick = |id: &str| strings(&["-c", &format!("model_provider=\"{id}\"")]);
        for (instance, picked) in [
            ("codex", "codeg-provider-7"),
            ("codex@shadow", "codeg-openai"),
            ("codex@on-base", "codeg-openai"),
        ] {
            let mut args = expected.clone();
            args.extend(pick(picked));
            assert!(launch(instance, &added).ends_with(&args), "{instance}");
        }

        // Outside the default account's group the id is the file's.
        let defines = |args: Vec<String>| args.iter().any(|arg| arg.contains("providers.codeg."));
        assert!(!defines(launch("codex", &[])));
        assert!(!defines(launch("codex@solo", &added)));
        assert!(!defines(launch("codex@solo-shadow", &added)));
    }

    #[test]
    fn a_thread_codeg_started_resumes_after_the_group_is_gone() {
        // The base, its only shadow deleted, bound to nothing any more: it
        // picks nothing, but still defines OpenAI's provider under Codeg's id
        // and each provider row still there, a member's threads started on.
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let mut shadow = row("codex@shadow", "share_history", None, None);
        shadow.removed_at = Some(DateTime::<Utc>::UNIX_EPOCH);
        let added = [shadow];
        let rows = [
            CodexProviderRoute {
                provider_id: 7,
                base_url: "https://seven.example/v1",
                api_key: "sk-seven",
            },
            CodexProviderRoute {
                provider_id: 8,
                base_url: "https://eight.example/v1",
                api_key: "sk-eight",
            },
        ];
        let mut plan = plan_of("codex", &kind, &added, &fixture).unwrap();
        assert!(!plan.codex_group);
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        route_codex_launch(&mut plan, &mut env, None, &rows, &fixture).unwrap();
        let mut expected = openai_defined();
        expected.extend(provider_defined(7, "https://seven.example/v1", true));
        expected.extend(provider_defined(8, "https://eight.example/v1", true));
        assert_eq!(plan.args, expected);
        assert!(!plan.args.iter().any(|arg| arg.starts_with("model_provider=")));
        assert_eq!(
            env.env_set.get(&codex_provider_key_var(7)).map(String::as_str),
            Some("sk-seven")
        );

        // A deleted shadow alike: it still resolves, its history is read.
        let mut plan = plan_of("codex@shadow", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
        assert!(plan.args.ends_with(&on_openai()));

        // Another kind defines nothing.
        let claude = kind_row(AgentType::ClaudeCode, &[]);
        let mut plan = plan_of("claude_code", &claude, &[], &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        let before = env.clone();
        route_codex_launch(&mut plan, &mut env, None, &rows, &fixture).unwrap();
        assert!(plan.args.is_empty());
        assert_eq!(env, before);
    }

    #[test]
    fn managed_policy_without_codeg_openai_keeps_an_unbound_member_on_the_built_in() {
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let added = [row("codex@shadow", "share_history", None, None)];
        let mut fixture = Fixture::new();
        let launch = |fixture: &Fixture, route: Option<CodexProviderRoute<'static>>| {
            let mut plan = plan_of("codex", &kind, &added, fixture).unwrap();
            let mut env = split_env(&plan, BTreeMap::new(), fixture);
            route_codex_launch(&mut plan, &mut env, route, &[], fixture).unwrap();
            plan.args
        };

        // Only the built-in allowed: that one, Codex's own isolation (the
        // policy strips the file's provider definitions and
        // `openai_base_url`) standing in for Codeg's id.
        fixture.allowed_providers = Some(strings(&["openai"]));
        let mut expected = openai_defined();
        expected.extend(strings(&["-c", "model_provider=\"openai\""]));
        assert_eq!(launch(&fixture, None), expected);

        // A policy that allows Codeg's id, or none at all: that one.
        fixture.allowed_providers = Some(strings(&["openai", "codeg-openai"]));
        assert_eq!(launch(&fixture, None), on_openai());
        fixture.allowed_providers = None;
        assert_eq!(launch(&fixture, None), on_openai());

        // A bound member still picks its own: it never falls back to OpenAI.
        fixture.allowed_providers = Some(strings(&["openai"]));
        let route = CodexProviderRoute {
            provider_id: 7,
            base_url: "https://api.example.com/v1",
            api_key: "sk",
        };
        assert!(launch(&fixture, Some(route))
            .ends_with(&strings(&["-c", "model_provider=\"codeg-provider-7\""])));
    }

    #[test]
    fn a_provider_row_codex_cant_use_is_left_out_and_never_bound() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let added = [
            row("codex@shadow", "share_history", None, None),
            row("codex@other", "separate_folder", Some("/work/other"), None),
        ];
        let row_of = |provider_id: i32, api_key: &'static str| CodexProviderRoute {
            provider_id,
            base_url: "https://gw.example/v1",
            api_key,
        };
        let long = "k".repeat(MAX_ENV_VALUE_UNITS + 1);
        let long: &'static str = Box::leak(long.into_boxed_str());
        let rows = [
            row_of(7, "sk-seven"),
            row_of(8, " "),
            row_of(9, "sk\0nine"),
            row_of(10, long),
            row_of(-1, "sk-negative"),
        ];

        // The usable rows are defined, a keyless one (a local gateway) with
        // no key variable; the others are left out, never failing the launch.
        let mut plan = plan_of("codex@other", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        route_codex_launch(&mut plan, &mut env, Some(rows[2]), &rows, &fixture).unwrap();
        let mut expected = openai_defined();
        expected.extend(provider_defined(7, "https://gw.example/v1", true));
        expected.extend(provider_defined(8, "https://gw.example/v1", false));
        assert_eq!(plan.args, expected);
        let key_vars: Vec<&String> = env
            .env_set
            .keys()
            .filter(|name| name.starts_with("CODEG_PROVIDER_"))
            .collect();
        assert_eq!(key_vars, [&codex_provider_key_var(7)]);

        // A member bound to the keyless one runs on it, with no key.
        let mut plan = plan_of("codex@shadow", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        route_codex_launch(&mut plan, &mut env, Some(rows[1]), &rows, &fixture).unwrap();
        let mut expected = strings(&["-c", "cli_auth_credentials_store=\"file\""]);
        expected.extend(openai_defined());
        expected.extend(provider_defined(7, "https://gw.example/v1", true));
        expected.extend(provider_defined(8, "https://gw.example/v1", false));
        expected.extend(strings(&["-c", "model_provider=\"codeg-provider-8\""]));
        assert_eq!(plan.args, expected);
        assert!(!env.env_set.contains_key(&codex_provider_key_var(8)));

        // A member bound to an unusable one is refused, saying why.
        for (bad, reason) in [
            (rows[2], "its API key can't be an environment variable's value"),
            (rows[3], "its API key can't be an environment variable's value"),
            (rows[4], "its id makes no environment variable name"),
        ] {
            let mut plan = plan_of("codex@shadow", &kind, &added, &fixture).unwrap();
            let mut env = split_env(&plan, BTreeMap::new(), &fixture);
            let refused =
                route_codex_launch(&mut plan, &mut env, Some(bad), &rows, &fixture).unwrap_err();
            assert_eq!(
                refused,
                ResolveError::BoundProviderUnusable {
                    instance: id("codex@shadow"),
                    provider_id: bad.provider_id,
                    reason,
                }
            );
            assert!(refused.to_string().contains("doesn't fall back to OpenAI"));
        }
    }

    #[test]
    fn an_unbound_codex_member_is_on_openai_whatever_moves_the_built_in() {
        // Nothing on argv names the built-in `openai`, whose endpoint a shared
        // `openai_base_url` moves; nor a `base_url`, so Codex picks OpenAI's
        // endpoint by the login as for the built-in.
        let args = on_openai();
        assert!(!args.iter().any(|arg| arg.contains("model_provider=\"openai\"")));
        assert!(!args.iter().any(|arg| arg.contains("base_url")));

        // A `CODEX_CONFIG` Codeg's own environment hands down is removed for
        // a member, and left alone for an instance in no group.
        let fixture = Fixture::new().inheriting(&["CODEX_CONFIG", "PATH"]);
        let kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let shadow = row("codex@shadow", "share_history", None, None);
        for (instance, added) in [
            ("codex", std::slice::from_ref(&shadow)),
            ("codex@shadow", std::slice::from_ref(&shadow)),
        ] {
            let mut plan = plan_of(instance, &kind, added, &fixture).unwrap();
            let mut env = split_env(&plan, BTreeMap::new(), &fixture);
            route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
            assert!(env.env_remove.contains(&"CODEX_CONFIG".to_owned()), "{instance}");
        }
        let mut alone = plan_of("codex", &kind, &[], &fixture).unwrap();
        let mut env = split_env(&alone, BTreeMap::new(), &fixture);
        route_codex_launch(&mut alone, &mut env, None, &[], &fixture).unwrap();
        assert!(!env.env_remove.contains(&"CODEX_CONFIG".to_owned()));
        assert_eq!(alone.args, openai_defined());

        // On Windows, in the spelling Codeg has it; one the launch sets
        // itself is kept, without its provider keys.
        let mut fixture = Fixture::new().inheriting(&["Codex_Config"]);
        fixture.case_insensitive = true;
        let mut plan = plan_of("codex", &kind, std::slice::from_ref(&shadow), &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
        assert!(env.env_remove.contains(&"Codex_Config".to_owned()));
        let set = map(&[("CODEX_CONFIG", r#"{"model_provider":"x","hooks":{}}"#)]);
        let mut plan = plan_of("codex", &kind, std::slice::from_ref(&shadow), &fixture).unwrap();
        let mut env = split_env(&plan, set, &fixture);
        route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
        assert_eq!(
            env.env_set.get("CODEX_CONFIG").map(String::as_str),
            Some(r#"{"hooks":{}}"#)
        );
        assert!(!env
            .env_remove
            .iter()
            .any(|name| name.eq_ignore_ascii_case("CODEX_CONFIG")));
    }

    #[test]
    fn a_codex_member_bound_to_a_provider_it_cant_reach_is_refused() {
        let fixture = Fixture::new();
        let mut kind = kind_row(AgentType::Codex, &[("CODEX_HOME", "/base/codex")]);
        let mut bound = row("codex@bound", "share_history", None, None);
        bound.model_provider_id = Some(9);
        let added = [bound];
        let mut plan = plan_of("codex@bound", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        let refused = route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap_err();
        assert!(matches!(
            refused,
            ResolveError::BoundProviderUnavailable { provider_id: 9, .. }
        ));
        assert!(plan.args.iter().all(|arg| !arg.contains("model_provider")));

        // Deleted, it launches nothing, and says what its threads ran on.
        let mut removed = added.clone();
        removed[0].removed_at = Some(DateTime::<Utc>::UNIX_EPOCH);
        let mut plan = plan_of("codex@bound", &kind, &removed, &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        route_codex_launch(&mut plan, &mut env, None, &[], &fixture).unwrap();
        let named = strings(&["-c", "model_provider=\"codeg-provider-9\""]);
        assert!(plan.args.ends_with(&named));

        // The base, bound in its kind's settings, alike.
        kind.model_provider_id = Some(4);
        let mut plan = plan_of("codex", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        assert!(matches!(
            route_codex_launch(&mut plan, &mut env, None, &[], &fixture),
            Err(ResolveError::BoundProviderUnavailable { provider_id: 4, .. })
        ));

        // Outside a group a binding is the env funnel's alone.
        let mut plan = plan_of("codex", &kind, &[], &fixture).unwrap();
        let mut env = split_env(&plan, BTreeMap::new(), &fixture);
        assert!(route_codex_launch(&mut plan, &mut env, None, &[], &fixture).is_ok());
    }

    #[test]
    fn a_preset_on_the_default_home_is_never_moved_to_another() {
        let fixture = Fixture::new();
        let mut alt = row("claude_code@alt", "preset", None, None);
        alt.env_json =
            Some(r#"{"CLAUDE_CONFIG_DIR":"/other/claude","HOME":"/other"}"#.to_owned());
        let alt = [alt];
        // What its own config file's `env` block adds.
        let native = map(&[("CLAUDE_CONFIG_DIR", "/native"), ("DISABLE_AUTOUPDATER", "1")]);

        // The kind names the home: that one, whatever the preset's own env
        // names; and what the config file's `env` block makes of it is what
        // it makes of the default instance's.
        let kind = kind_row(AgentType::ClaudeCode, &[("CLAUDE_CONFIG_DIR", "/kind/claude")]);
        let plan = plan_of("claude_code@alt", &kind, &alt, &fixture).unwrap();
        assert_eq!(env_of(&plan), map(&[("CLAUDE_CONFIG_DIR", "/kind/claude")]));
        let mut runtime = env_of(&plan);
        runtime.extend(native.clone());
        let env = split_env(&plan, runtime.clone(), &fixture);
        let default_plan = plan_of("claude_code", &kind, &alt, &fixture).unwrap();
        assert_eq!(env.env_set, split_env(&default_plan, runtime, &fixture).env_set);
        assert_eq!(
            env.env_set,
            map(&[("CLAUDE_CONFIG_DIR", "/native"), ("DISABLE_AUTOUPDATER", "1")])
        );

        // The kind leaves it unset: unset still (Codeg's own, as for the
        // default instance), never the preset's own.
        let bare = kind_row(AgentType::ClaudeCode, &[]);
        let plan = plan_of("claude_code@alt", &bare, &alt, &fixture).unwrap();
        assert!(env_of(&plan).is_empty());
        assert!(plan.home_set.is_empty());
        assert_eq!(plan.home_fixed, strings(&["CLAUDE_CONFIG_DIR", "HOME", "USERPROFILE"]));
        let env = split_env(&plan, BTreeMap::new(), &fixture);
        assert!(env.env_set.is_empty());
        assert!(!env.env_remove.contains(&"CLAUDE_CONFIG_DIR".to_owned()));

        // A preset of a preset on it, and Codex, alike.
        let mut gw = row("codex@gw", "preset", None, None);
        gw.env_json = Some(r#"{"CODEX_HOME":"/other/codex"}"#.to_owned());
        let mut on_gw = row("codex@on-gw", "preset", None, Some("codex@gw"));
        on_gw.env_json = Some(r#"{"codex_home":"/other/codex"}"#.to_owned());
        let mut fixture = Fixture::new();
        fixture.case_insensitive = true;
        let codex = kind_row(AgentType::Codex, &[("CODEX_HOME", "/kind/codex")]);
        for instance in ["codex@gw", "codex@on-gw"] {
            let plan = plan_of(instance, &codex, &[gw.clone(), on_gw.clone()], &fixture).unwrap();
            assert_eq!(
                env_of(&plan),
                map(&[("CODEX_HOME", "/kind/codex")]),
                "{instance}"
            );
        }

        // Nor is a store in it: the default instance's database, never one
        // the preset's env names; one the shared config file's `env` table
        // names is the default instance's too, so it stays.
        let fixture = Fixture::new();
        let mut db = row("codex@db", "preset", None, None);
        db.env_json = Some(r#"{"CODEX_SQLITE_HOME":"/other/db"}"#.to_owned());
        let plan = plan_of("codex@db", &codex, &[db], &fixture).unwrap();
        assert_eq!(env_of(&plan), map(&[("CODEX_HOME", "/kind/codex")]));
        assert!(plan.home_fixed.contains(&CODEX_SQLITE_HOME_VAR.to_owned()));
        let mut runtime = env_of(&plan);
        runtime.insert(CODEX_SQLITE_HOME_VAR.to_owned(), "/native/db".to_owned());
        let env = split_env(&plan, runtime, &fixture);
        assert_eq!(
            env.env_set.get(CODEX_SQLITE_HOME_VAR).map(String::as_str),
            Some("/native/db")
        );
        // Qoder's profile under another name, alike.
        let qoder = kind_row(AgentType::Qoder, &[("QODER_CLI_HOME", "/kind/qoder")]);
        let mut renamed = row("qoder@renamed", "preset", None, None);
        renamed.env_json = Some(r#"{"QODER_CONFIG_DIR_NAME":".qalt"}"#.to_owned());
        let plan = plan_of("qoder@renamed", &qoder, &[renamed], &fixture).unwrap();
        assert_eq!(env_of(&plan), map(&[("QODER_CLI_HOME", "/kind/qoder")]));
        // A home of its own drops the name Codeg's environment has.
        let fixture = Fixture::new().inheriting(&["QODER_CONFIG_DIR_NAME"]);
        let own = row("qoder@own", "separate_folder", Some("/work/qoder"), None);
        let plan = plan_of("qoder@own", &qoder, &[own], &fixture).unwrap();
        assert_eq!(plan.home_remove, strings(&["QODER_CONFIG_DIR_NAME"]));
        let env = split_env(&plan, BTreeMap::new(), &fixture);
        assert!(env.env_remove.contains(&"QODER_CONFIG_DIR_NAME".to_owned()));
    }

    #[test]
    fn a_preset_on_the_default_home_takes_its_selectors_verbatim() {
        let fixture = Fixture::new();
        // The kind gives the default instance a `HOME` and a session dir
        // under it: the preset runs with both as the kind has them, `~` and
        // all, whatever its own env names.
        let pi = kind_row(
            AgentType::Pi,
            &[
                ("HOME", "/isolated"),
                ("PI_CODING_AGENT_SESSION_DIR", "~/sessions"),
                ("PI_SKIP_VERSION_CHECK", "1"),
            ],
        );
        let mut preset = row("pi@preset", "preset", None, None);
        preset.env_json = Some(
            r#"{"HOME":"/mine","PI_CODING_AGENT_DIR":"/mine/pi","PI_OFFLINE":"1"}"#.to_owned(),
        );
        let sharer = row("pi@sharer", "share_history", Some("/work/pi"), Some("pi@preset"));
        let added = [preset, sharer];
        let plan = plan_of("pi@preset", &pi, &added, &fixture).unwrap();
        assert!(plan.owner_home);
        assert_eq!(
            plan.home_set,
            map(&[("HOME", "/isolated"), ("PI_CODING_AGENT_SESSION_DIR", "~/sessions")])
        );
        assert_eq!(
            env_of(&plan),
            map(&[
                ("HOME", "/isolated"),
                ("PI_CODING_AGENT_SESSION_DIR", "~/sessions"),
                ("PI_OFFLINE", "1"),
                ("PI_SKIP_VERSION_CHECK", "1"),
            ])
        );
        // The funnel's output for them is the default instance's (the same
        // kind env and config file), kept as it is.
        let mut runtime = env_of(&plan);
        runtime.insert("PI_CODING_AGENT_DIR".to_owned(), "/from/config".to_owned());
        let preset_env = split_env(&plan, runtime.clone(), &fixture);
        let default_plan = plan_of("pi", &pi, &added, &fixture).unwrap();
        let default_env = split_env(&default_plan, runtime, &fixture);
        for var in ["HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
            assert_eq!(preset_env.env_set.get(var), default_env.env_set.get(var), "{var}");
        }
        // An account sharing the preset's history resolves the sessions
        // from that same env (the fixture takes a variable as it's named).
        let plan = plan_of("pi@sharer", &pi, &added, &fixture).unwrap();
        assert_eq!(plan.args, strings(&["--session-dir", "~/sessions"]));

        // The kind sets none: none is set, and none of the preset's own.
        let bare = kind_row(AgentType::Pi, &[]);
        let plan = plan_of("pi@preset", &bare, &added, &fixture).unwrap();
        assert!(plan.home_set.is_empty());
        assert_eq!(env_of(&plan), map(&[("PI_OFFLINE", "1")]));
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(env.env_set, map(&[("PI_OFFLINE", "1")]));
        assert!(!env
            .env_remove
            .iter()
            .any(|name| name == "HOME" || name.starts_with("PI_CODING_AGENT")));

        // Windows: in the kind's own spelling, which no other spelling in
        // the preset's env replaces.
        let mut fixture = Fixture::new();
        fixture.case_insensitive = true;
        let codex = kind_row(
            AgentType::Codex,
            &[("codex_home", "/kind/codex"), ("Home", "/kind/home")],
        );
        let mut gw = row("codex@gw", "preset", None, None);
        gw.env_json = Some(r#"{"CODEX_HOME":"/mine/codex","HOME":"/mine"}"#.to_owned());
        let plan = plan_of("codex@gw", &codex, &[gw], &fixture).unwrap();
        let verbatim = map(&[("Home", "/kind/home"), ("codex_home", "/kind/codex")]);
        assert_eq!(plan.home_set, verbatim);
        assert_eq!(env_of(&plan), verbatim);
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(env.env_set, verbatim);
    }

    #[test]
    fn a_codex_config_left_with_nothing_is_removed() {
        assert_eq!(
            without_route_keys(r#"{"model_provider":"x","model_providers":{}}"#),
            Some(None)
        );
        assert_eq!(
            without_route_keys(r#" {"thread_unload_delay_secs":60} "#),
            Some(Some(r#"{"thread_unload_delay_secs":60}"#.to_owned()))
        );
        assert_eq!(without_route_keys("not json"), None);
        assert_eq!(without_route_keys("[1]"), None);
    }

    #[test]
    fn a_pi_account_sharing_sessions_keeps_its_own_agent_dir() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Pi, &[]);
        let owner = row("pi@owner", "separate_folder", Some("/work/pi-owner"), None);
        let sharer = row(
            "pi@sharer",
            "share_history",
            Some("/work/pi-sharer"),
            Some("pi@owner"),
        );
        let plan = plan_of("pi@sharer", &kind, &[owner, sharer], &fixture).unwrap();
        let sessions = sessions_of("/work/pi-owner");
        assert_eq!(
            env_of(&plan),
            BTreeMap::from([
                ("PI_CODING_AGENT_DIR".to_owned(), "/work/pi-sharer".to_owned()),
                ("PI_CODING_AGENT_SESSION_DIR".to_owned(), sessions.clone()),
            ])
        );
        assert_eq!(plan.args, strings(&["--session-dir", &sessions]));
        assert!(plan.home_remove.is_empty());

        // Sharing with the default instance: its session dir as the kind
        // resolves it.
        let with_default = row("pi@d", "share_history", Some("/work/pi-d"), None);
        let plan = plan_of("pi@d", &kind, &[with_default], &fixture).unwrap();
        assert_eq!(
            plan.args,
            strings(&["--session-dir", &sessions_of("/fixture/home/.pi/agent")])
        );
    }

    #[test]
    fn a_pi_sharer_never_follows_a_session_dir_its_owner_doesnt_use() {
        // Codeg's own environment names a session dir: an added owner never
        // gets it, so its sharer doesn't either …
        let fixture =
            Fixture::new().inheriting_values(&[("PI_CODING_AGENT_SESSION_DIR", "/elsewhere")]);
        let kind = kind_row(AgentType::Pi, &[]);
        let owner = row("pi@owner", "separate_folder", Some("/work/pi-owner"), None);
        let sharer = row(
            "pi@sharer",
            "share_history",
            Some("/work/pi-sharer"),
            Some("pi@owner"),
        );
        let plan = plan_of("pi@sharer", &kind, &[owner, sharer], &fixture).unwrap();
        assert_eq!(
            plan.args,
            strings(&["--session-dir", &sessions_of("/work/pi-owner")])
        );
        // … while the default instance does use it, and so its sharer.
        let of_default = row("pi@d", "share_history", Some("/work/pi-d"), None);
        let plan = plan_of("pi@d", &kind, &[of_default], &fixture).unwrap();
        assert_eq!(plan.args, strings(&["--session-dir", "/elsewhere"]));
    }

    #[test]
    fn a_preset_runs_in_the_home_it_shares() {
        let fixture = Fixture::new();
        let kind = kind_row(
            AgentType::ClaudeCode,
            &[("CLAUDE_CONFIG_DIR", "/kind/claude"), ("ANTHROPIC_API_KEY", "sk")],
        );
        let work = row("claude_code@work", "separate_folder", Some("/work/claude"), None);
        let on_work = row("claude_code@gw", "preset", None, Some("claude_code@work"));
        let on_default = row("claude_code@alt", "preset", None, None);
        let added = [work, on_work, on_default];

        let plan = plan_of("claude_code@gw", &kind, &added, &fixture).unwrap();
        assert_eq!(
            env_of(&plan).get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/work/claude")
        );
        // On the default instance: the kind's own home, as the kind names it,
        // still without the kind's credentials.
        let plan = plan_of("claude_code@alt", &kind, &added, &fixture).unwrap();
        assert_eq!(
            env_of(&plan),
            BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), "/kind/claude".to_owned())])
        );
        assert_eq!(plan.home_set, map(&[("CLAUDE_CONFIG_DIR", "/kind/claude")]));

        // Kinds with no home variable take presets only.
        let claw = kind_row(AgentType::OpenClaw, &[]);
        let plan = plan_of(
            "open_claw@p",
            &claw,
            &[row("open_claw@p", "preset", None, None)],
            &fixture,
        )
        .unwrap();
        assert_eq!(plan.availability, Availability::Enabled);
        assert!(matches!(
            plan_of(
                "open_claw@s",
                &claw,
                &[row("open_claw@s", "separate_folder", None, None)],
                &fixture,
            ),
            Err(ResolveError::NoHomeVar { .. })
        ));
    }

    #[test]
    fn bad_rows_are_refused() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::ClaudeCode, &[]);
        let a = row("claude_code@a", "preset", None, Some("claude_code@b"));
        let b = row("claude_code@b", "preset", None, Some("claude_code@a"));
        assert!(matches!(
            plan_of("claude_code@a", &kind, &[a, b], &fixture),
            Err(ResolveError::Cycle(_))
        ));
        assert!(matches!(
            plan_of("claude_code@nope", &kind, &[], &fixture),
            Err(ResolveError::NotFound(_))
        ));
        let foreign = row("claude_code@f", "preset", None, Some("codex@x"));
        assert!(matches!(
            plan_of("claude_code@f", &kind, &[foreign], &fixture),
            Err(ResolveError::BadShareTarget { .. })
        ));
        let odd = row("claude_code@o", "mirror", None, None);
        assert!(matches!(
            plan_of("claude_code@o", &kind, &[odd], &fixture),
            Err(ResolveError::UnknownMode { .. })
        ));
        let shared = row("claude_code@s", "share_history", None, None);
        assert!(matches!(
            plan_of("claude_code@s", &kind, &[shared], &fixture),
            Err(ResolveError::ShareUnsupported { .. })
        ));
        // A Codex base with a shadow in a cycle still resolves; the cycle
        // only makes no group.
        let codex = kind_row(AgentType::Codex, &[]);
        let loop_a = row("codex@a", "share_history", None, Some("codex@b"));
        let loop_b = row("codex@b", "share_history", None, Some("codex@a"));
        let plan = plan_of("codex", &codex, &[loop_a, loop_b], &fixture).unwrap();
        assert!(!plan.codex_group);
    }

    #[test]
    fn availability_follows_the_instance_and_its_kind() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[]);
        let mut off = row("codex@off", "separate_folder", None, None);
        off.enabled = false;
        let mut gone = row("codex@gone", "separate_folder", None, None);
        gone.removed_at = Some(DateTime::<Utc>::UNIX_EPOCH);
        let added = [off, gone, row("codex@on", "separate_folder", None, None)];
        let availability = |raw: &str, kind: &agent_setting::Model| {
            plan_of(raw, kind, &added, &fixture).unwrap().availability
        };
        assert_eq!(availability("codex@on", &kind), Availability::Enabled);
        assert_eq!(availability("codex@off", &kind), Availability::InstanceDisabled);
        // A deleted one still resolves: its history is read from its home.
        assert_eq!(availability("codex@gone", &kind), Availability::Removed);
        let kind_off = agent_setting::Model {
            enabled: false,
            ..kind.clone()
        };
        assert_eq!(availability("codex@on", &kind_off), Availability::KindDisabled);
    }

    #[test]
    fn name_and_colour_never_reach_the_resolution() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[]);
        let before = row("codex@work", "separate_folder", Some("/work/codex"), None);
        let mut after = before.clone();
        after.name = "Renamed".to_owned();
        after.color = Some("#ff0000".to_owned());
        after.backup_order = 9;
        after.use_as_backup = false;
        assert_eq!(
            plan_of("codex@work", &kind, std::slice::from_ref(&before), &fixture).unwrap(),
            plan_of("codex@work", &kind, &[after], &fixture).unwrap()
        );
        let mut env_edit = before.clone();
        env_edit.env_json = Some(r#"{"RUST_LOG":"debug"}"#.to_owned());
        assert_ne!(
            plan_of("codex@work", &kind, &[before], &fixture).unwrap(),
            plan_of("codex@work", &kind, &[env_edit], &fixture).unwrap()
        );
    }

    #[test]
    fn debug_output_names_variables_but_shows_no_value() {
        let mut fixture = Fixture::new();
        fixture
            .secrets
            .insert("agent-instance:claude_code@work:token".to_owned(), "tok-secret".to_owned());
        let kind = kind_row(AgentType::ClaudeCode, &[("DISABLE_AUTOUPDATER", "kind-value")]);
        let mut work = row("claude_code@work", "separate_folder", Some("/work/claude"), None);
        work.secret_refs_json =
            Some(r#"{"ANTHROPIC_AUTH_TOKEN":"agent-instance:claude_code@work:token"}"#.to_owned());
        let plan = plan_of("claude_code@work", &kind, &[work], &fixture).unwrap();
        let shown = format!("{plan:?}");
        assert!(shown.contains("ANTHROPIC_AUTH_TOKEN"), "{shown}");
        assert!(!shown.contains("tok-secret"), "{shown}");
        assert!(!shown.contains("kind-value"), "{shown}");

        let env = split_env(&plan, env_of(&plan), &fixture);
        let shown = format!("{env:?}");
        assert!(shown.contains("ANTHROPIC_AUTH_TOKEN"), "{shown}");
        assert!(!shown.contains("tok-secret"), "{shown}");

        let route = CodexProviderRoute {
            provider_id: 7,
            base_url: "https://api.example.com/v1",
            api_key: "sk-route",
        };
        assert!(!format!("{route:?}").contains("sk-route"));
    }

    #[test]
    fn assemble_appends_the_instance_args_and_names_every_root() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Pi, &[]);
        let plan = plan_of(
            "pi@d",
            &kind,
            &[row("pi@d", "share_history", Some("/work/pi-d"), None)],
            &fixture,
        )
        .unwrap();
        let env = split_env(&plan, env_of(&plan), &fixture);
        let launch = assemble(
            &plan,
            LaunchCommand {
                program: PathBuf::from("/bin/pi"),
                args: strings(&["--mode", "rpc"]),
            },
            env,
            &fixture,
            CredentialBinding::new("pi:0123456789abcdef"),
            None,
        );
        let sessions = sessions_of("/fixture/home/.pi/agent");
        assert_eq!(
            launch.args,
            strings(&["--mode", "rpc", "--session-dir", &sessions])
        );
        assert_eq!(
            launch.home,
            BTreeMap::from([
                ("PI_CODING_AGENT_DIR".to_owned(), PathBuf::from("/work/pi-d")),
                (
                    "PI_CODING_AGENT_SESSION_DIR".to_owned(),
                    PathBuf::from(&sessions)
                ),
            ])
        );
        assert_eq!(launch.instance, id("pi@d"));
        // Its kind's provider keys Codeg doesn't have are removed all the same.
        assert!(launch
            .env_remove
            .iter()
            .all(|name| PI_PROVIDER_KEY_VARS.contains(&name.as_str())));
    }

    #[test]
    fn the_single_map_form_round_trips() {
        let env = LaunchEnv {
            env_set: BTreeMap::from([("A".to_owned(), "1".to_owned())]),
            env_remove: strings(&["B"]),
        };
        assert_eq!(
            env.to_runtime_env(),
            BTreeMap::from([
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), String::new()),
            ])
        );
    }
}
