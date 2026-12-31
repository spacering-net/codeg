//! Source → [`ResolvedLaunch`]: the one resolution every spawn of an agent CLI
//! goes through, and that sign-in, usage reads, the settings page and option
//! probes read too.
//!
//! It overlays the source on its kind:
//!
//! - **The kind's own settings** (`own`, the bare kind): the kind's
//!   `agent_setting` env, and its home as that env and Codeg's own environment
//!   name it (so Claude's leaves `CLAUDE_CONFIG_DIR` unset). Nothing is set or
//!   removed for it but `CLAUDE_SECURESTORAGE_CONFIG_DIR` (below): the CLI
//!   runs on what it is set up with, and on what only the login shell exports
//!   where that is nothing.
//! - **Any other source** (`"<kind>@<slug>"`) says itself what it runs on, so
//!   nothing left in a shared folder, the kind's env or Codeg's environment
//!   decides it. It inherits the kind's env without the credential, routing
//!   and Claude model variables, lays its own env and keyring secrets over it
//!   (a `provider` source's address and key are added by the env funnel, which
//!   reads [`InstancePlan::provider`]), and its child never inherits such a
//!   variable of its kind from Codeg ([`credential_removals`], the kind's
//!   credential slots); what the source itself sets still applies, since
//!   removal runs before `env_set`. A `built_in` one, a provider the CLI keeps
//!   itself, inherits them: that provider's key may be one of them.
//! - **Its folder** is its own through the kind's home variable
//!   (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, …: the
//!   catalog's `home_vars`): the one the user typed, exactly as stored, or one
//!   Codeg makes under the data dir ([`managed_home_dir`]). Then no env (the
//!   kind's, the source's, the agent's own config file) sets its variables,
//!   the variables that would move it or a store in it (the catalog's
//!   `store_vars`), or `HOME`, in any spelling; it is never mirrored, it never
//!   falls back to the default directory, and a later root's variable that
//!   would outrank it is removed. A `same_folder` source runs in another
//!   one's: in the kind's own, its home selectors (home and store variables,
//!   `HOME`, `USERPROFILE`) are the bare kind's, verbatim: the kind env's, set
//!   or unset, and what the env funnel makes of them from the same config
//!   file.
//! - **Shared history**: a Codex shadow home runs with `CODEX_SQLITE_HOME` at
//!   its base and its login kept in a file; a Pi account sharing sessions
//!   points `PI_CODING_AGENT_SESSION_DIR` and `--session-dir` at the session
//!   directory the source it shares with really uses, resolved from that
//!   source's own env; one kept under each workspace can't be shared, and the
//!   resolution says so. Making and maintaining the shadow's links is
//!   `agents::shadow_home`'s.
//! - **Codex takes its route on argv** ([`route_codex_launch`]): it reads no
//!   address or key from the environment, and a shared `config.toml` would
//!   decide otherwise.
//! - **Claude Code never gets `CLAUDE_SECURESTORAGE_CONFIG_DIR`**: it renames
//!   the keychain item (`usage_limits/sources/claude.rs`), so it is removed
//!   from every Claude launch.
//!
//! Name, colour, order and the other things that don't reach the process never
//! enter the resolution, so editing them leaves it equal and no live session
//! restarts.
//!
//! The resolver reads no file and no environment: what it needs from outside
//! comes through [`LaunchEnvironment`] (Codeg's inherited variable names, where
//! a kind's directories are, keyring secrets), so tests drive it with
//! fixtures. `codeg_acp::commands::acp::resolve_launch_for_instance` runs it:
//! [`plan`], then the env funnel over [`InstancePlan::setting`], then
//! [`split_env`], [`route_codex_launch`] and [`assemble`] with the credential
//! binding, which must equal the usage report id and so comes from
//! `usage_limits`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AccountMode, AgentInstanceId, CredentialBinding, ProviderBinding, ResolvedLaunch, SourceType,
};

use crate::agents::catalog::{self, Protocol, FOLDER_PLACEHOLDER};
use crate::db::entities::{agent_instance, agent_setting};
use crate::db::service::agent_instance_service::{parse_account_mode, source_type_of};
use crate::models::agent::AgentType;

/// Where the homes Codeg makes for sources live, under the data dir.
pub const AGENT_HOMES_DIR: &str = "agent-homes";

/// Claude Code's credential variables: any one of them outranks the login in
/// its config dir. `usage_limits::ownership` reads a set one as "not the
/// subscription", in this order; only the kind's own settings inherit them.
pub const CLAUDE_KEY_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// The ways a host hands Claude Code a credential other than in a variable
/// of its own: a file descriptor to read it from, a session's access
/// token. Only the kind's own settings inherit them.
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

/// Claude Code's other credential and routing variables.
/// `ANTHROPIC_CUSTOM_HEADERS` can carry a credential.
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

/// Every variable that decides where Claude Code sends requests, with what,
/// and which models it offers. The `env` of a settings file outranks the
/// process environment, so a source that isn't the kind's own settings has
/// each one it doesn't set itself blanked in the settings its launch passes
/// (`drivers::claude::launch`), and never takes one from the kind's env, a
/// config file or Codeg's environment. Shown on 2.1.280 and 2.1.352, with all
/// of them left over in the user's, the project's and the local settings.
pub const CLAUDE_ROUTED_VARS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_CUSTOM_HEADERS",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME",
    "ANTHROPIC_DEFAULT_FABLE_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_FABLE_MODEL_SUPPORTED_CAPABILITIES",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
    "ANTHROPIC_DEFAULT_OPUS_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_OPUS_MODEL_SUPPORTED_CAPABILITIES",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
    "ANTHROPIC_DEFAULT_SONNET_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_SONNET_MODEL_SUPPORTED_CAPABILITIES",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL_SUPPORTED_CAPABILITIES",
    "ANTHROPIC_CUSTOM_MODEL_OPTION",
    "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
    "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
    "ANTHROPIC_CUSTOM_MODEL_OPTION_SUPPORTED_CAPABILITIES",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL_FORCE",
    "CLAUDE_CODE_WORKFLOW_SUBAGENT_MODEL",
    "CLAUDE_CODE_AUTO_MODE_MODEL",
    "CLAUDE_CODE_BG_CLASSIFIER_MODEL",
    "CLAUDE_CODE_WEB_SEARCH_MODEL",
];

/// Prefixes under which every Claude Code variable is a credential or a
/// route: the OAuth token family and the provider switches.
pub const CLAUDE_CREDENTIAL_PREFIXES: &[&str] = &["CLAUDE_CODE_OAUTH_", "CLAUDE_CODE_USE_"];

/// Renames the keychain item Claude Code keeps its login under: never set,
/// always removed.
pub const CLAUDE_SECURE_STORAGE_VAR: &str = "CLAUDE_SECURESTORAGE_CONFIG_DIR";

/// Codex's variables that outrank a ChatGPT login; `usage_limits::ownership`
/// reads a set one as "not the subscription", in this order.
pub const CODEX_KEY_VARS: &[&str] = &["CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "OPENAI_BASE_URL"];

/// OpenAI's API key. Codex ignores a lone one for a ChatGPT login, so usage
/// ownership doesn't count it, but only the kind's own settings inherit it.
pub const CODEX_OPENAI_KEY_VAR: &str = "OPENAI_API_KEY";

/// The provider selectors codex-acp reads at launch (`usage_limits::ownership`
/// reads them one by one); only the kind's own settings of Claude Code and
/// Codex inherit them.
pub const PROVIDER_SELECTOR_VARS: &[&str] = &["MODEL_PROVIDER", "CODEX_CONFIG"];

/// Where Codex keeps its databases; a shadow home points it at its base, any
/// other Codex home of its own never inherits it.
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
/// Google keys its API-key methods read, with the address they go to
/// (`usage_limits::ownership`).
pub const ANTIGRAVITY_CREDENTIAL_VARS: &[&str] = &[
    "AGY_LLM_GATEWAY_URL",
    "AGY_LLM_GATEWAY_API_KEY",
    "AGY_AUTH_METHOD",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
];

/// What goes with Antigravity's gateway: its format, its models, its headers.
const ANTIGRAVITY_GATEWAY_VARS: &[&str] = &[
    "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
    "AGY_LLM_GATEWAY_MODELS",
    "AGY_LLM_GATEWAY_HEADERS",
];

/// Kimi Code's: every variable that makes or changes the model it asks. Most
/// of them count without `KIMI_MODEL_NAME` too, on a model of the settings
/// file or of the sign-in: one set for the user's own endpoint would otherwise
/// change what another source sends. Then the endpoints of its sign-in
/// (`usage_limits::sources::kimi`).
pub const KIMI_CREDENTIAL_VARS: &[&str] = &[
    "KIMI_MODEL_NAME",
    "KIMI_MODEL_BASE_URL",
    "KIMI_MODEL_API_KEY",
    "KIMI_MODEL_PROVIDER_TYPE",
    "KIMI_MODEL_DISPLAY_NAME",
    "KIMI_MODEL_MAX_CONTEXT_SIZE",
    "KIMI_MODEL_MAX_OUTPUT_SIZE",
    "KIMI_MODEL_MAX_COMPLETION_TOKENS",
    "KIMI_MODEL_MAX_TOKENS",
    "KIMI_MODEL_CAPABILITIES",
    "KIMI_MODEL_REASONING_KEY",
    "KIMI_MODEL_ADAPTIVE_THINKING",
    "KIMI_MODEL_THINKING_EFFORT",
    "KIMI_MODEL_THINKING_KEEP",
    "KIMI_MODEL_TEMPERATURE",
    "KIMI_MODEL_TOP_P",
    "KIMI_CODE_MODEL_STREAM",
    "KIMI_CODE_CUSTOM_HEADERS",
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

/// What else decides which service Grok's models are at: where it asks for its
/// models, and how it signs in to a company's.
const GROK_ROUTED_VARS: &[&str] = &[
    "GROK_MODELS_BASE_URL",
    "GROK_MODELS_LIST_URL",
    "GROK_AUTH_PROVIDER_COMMAND",
    "GROK_DEPLOYMENT_KEY",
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

/// CodeBuddy's: its key, and the token an enterprise's own sign-in hands over.
pub const CODE_BUDDY_CREDENTIAL_VARS: &[&str] = &["CODEBUDDY_API_KEY", "CODEBUDDY_AUTH_TOKEN"];

/// GitHub Copilot's: a model provider of the user's own, the file that goes
/// before it (`copilot help providers-env`, 1.0.129) and the tokens of a GitHub
/// account. They go before its sign-in, the tokens in the order here.
const COPILOT_CREDENTIAL_VARS: &[&str] = &[
    "COPILOT_PROVIDERS_CONFIG",
    "COPILOT_PROVIDER_BASE_URL",
    "COPILOT_PROVIDER_TYPE",
    "COPILOT_PROVIDER_WIRE_API",
    "COPILOT_PROVIDER_TRANSPORT",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_API_KEY_COMMAND",
    "COPILOT_PROVIDER_BEARER_TOKEN",
    "COPILOT_PROVIDER_HEADERS",
    "COPILOT_PROVIDER_MODEL_ID",
    "COPILOT_PROVIDER_WIRE_MODEL",
    "COPILOT_PROVIDER_MAX_PROMPT_TOKENS",
    "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS",
    "COPILOT_PROVIDER_VISION",
    "COPILOT_GITHUB_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
];

/// The tokens of a GitHub account that `gh` and many other programs read too.
const GITHUB_TOKEN_VARS: &[&str] = &["GH_TOKEN", "GITHUB_TOKEN"];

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

/// The account's home directory as a child reads it. A source with a folder of
/// its own never takes one from an env: its home is its home variable's, and
/// `HOME` stays Codeg's.
pub const ACCOUNT_HOME_VARS: &[&str] = &["HOME", "USERPROFILE"];

/// Codex's built-in provider: OpenAI's, on the login or key of its
/// `auth.json`.
pub const CODEX_BUILT_IN_PROVIDER: &str = "openai";

/// The ids Codex takes no definition of (or only a few fields): its own
/// providers, under any launch.
const CODEX_RESERVED_PROVIDERS: &[&str] = &[
    CODEX_BUILT_IN_PROVIDER,
    "ollama",
    "lmstudio",
    "amazon-bedrock",
    "amazon-bedrock-runtime",
    "gcp",
];

/// How the ids start that Codeg has given providers in Codex's launches, which
/// threads name: a model provider's of its own, and `codeg-openai`, by which a build
/// of Codeg called OpenAI's service.
const CODEX_CODEG_PROVIDERS: &str = "codeg-";

/// Names that make Codex take a definition for the vendor's own: it signs the
/// requests of "Amazon Bedrock" with AWS credentials, and takes "OpenAI" for
/// OpenAI.
const CODEX_VENDOR_NAMES: &[&str] = &["OpenAI", "Amazon Bedrock"];

/// ChatGPT's backend, where Codex looks up a ChatGPT login's workspace. An
/// address left in `config.toml` would send the login there.
const CODEX_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/";

/// The variable a Codex launch hands its model provider's key over in
/// (`model_providers.<id>.env_key`): never on argv, never in a file.
pub const CODEX_PROVIDER_KEY_VAR: &str = "CODEG_PROVIDER_API_KEY";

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

    /// What the user's login shell exports that Codeg's own process doesn't
    /// have (`codeg_base::login_shell`). A launch that [`keeps_routing`] gets
    /// it where it has nothing else to run on
    /// (`codeg_acp::sources::own::taken_from_shell`).
    fn shell_vars(&self) -> BTreeMap<String, String>;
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

/// The rows a source is resolved from.
#[derive(Debug, Clone, Copy)]
pub struct InstanceRows<'a> {
    /// The kind's `agent_setting` row, when it has one.
    pub kind_row: Option<&'a agent_setting::Model>,
    /// The kind's sources with a slug, deleted ones included: one may run in
    /// the folder of another, and a deleted one still resolves (its history is
    /// read).
    pub added: &'a [agent_instance::Model],
}

/// Whether a source may launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Enabled,
    /// The agent itself is turned off in its settings.
    KindDisabled,
    /// The source is turned off.
    InstanceDisabled,
    /// The source was deleted (a tombstone).
    Removed,
    /// The kind's row still names the model provider picked for the agent
    /// before there were sources: the conversion (`source_conversion` in
    /// `codeg-acp`), which clears it, hasn't succeeded. On its own settings the
    /// agent would run on something else.
    NotConverted,
}

/// The model provider a `provider` source is set up with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedProvider {
    /// The `model_provider` row.
    pub id: i32,
    /// The format the source talks to it in, as stored.
    pub protocol: Option<String>,
    /// The agent's own model settings for it, as stored.
    pub model: Option<String>,
}

/// A source overlaid on its kind, before the env funnel runs. Its `Debug`
/// shows env names only: the setting's env holds secrets.
#[derive(Clone, PartialEq)]
pub struct InstancePlan {
    pub instance: AgentInstanceId,
    pub source_type: SourceType,
    /// What the env funnel reads (`env_json`): the kind row itself for the
    /// kind's own settings, else the kind row with the source's env (its home
    /// variables included) laid over it. `None` only for the own settings of a
    /// kind that has no row. Its `model_provider_*` columns mean nothing here.
    pub setting: Option<agent_setting::Model>,
    pub availability: Availability,
    /// The model provider the env funnel adds (`provider` sources).
    pub provider: Option<PlannedProvider>,
    /// The CLI's own provider it is limited to (`built_in` sources).
    pub native_provider: Option<String>,
    /// The model its new sessions start with.
    pub default_model: Option<String>,
    /// The home variables the launch sets, as resolved: whatever else the env
    /// funnel reads never replaces them.
    pub home_set: BTreeMap<String, String>,
    /// Inherited variables removed so the source never reads another home's
    /// directories; never set either.
    pub home_remove: Vec<String>,
    /// More home and store variables nothing but `home_set` names: a source in
    /// the kind's own home leaves the ones its kind doesn't set unset.
    pub home_fixed: Vec<String>,
    /// It runs in the kind's own home (a `same_folder` source on it, directly
    /// or through others): its home selectors are the bare kind's, the kind
    /// env's verbatim and then whatever the env funnel makes of them over the
    /// same config file, so [`split_env`] keeps them as the funnel leaves them.
    pub owner_home: bool,
    /// The kind's credential slots the env funnel fills (its key and endpoint
    /// variables): only the kind's own settings inherit them from Codeg.
    pub credential_slots: Vec<String>,
    /// Arguments the source adds after the caller's.
    pub args: Vec<String>,
}

impl fmt::Debug for InstancePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstancePlan")
            .field("instance", &self.instance)
            .field("source_type", &self.source_type)
            .field("setting", &self.setting.as_ref().map(SettingNames))
            .field("availability", &self.availability)
            .field("provider", &self.provider)
            .field("native_provider", &self.native_provider)
            .field("default_model", &self.default_model)
            .field("home_set", &self.home_set)
            .field("home_remove", &self.home_remove)
            .field("home_fixed", &self.home_fixed)
            .field("owner_home", &self.owner_home)
            .field("credential_slots", &self.credential_slots)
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
            .finish_non_exhaustive()
    }
}

/// The executable a source's CLI runs and its arguments, as the caller
/// resolved them (the registry, the runtime store); the resolver appends the
/// source's own. Empty for a caller that only wants the environment.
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

/// The models a Codex launch offers: the source's own list and the one new
/// threads start with. Without them the `config.toml` it shares would name
/// whatever the terminal runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexModels<'a> {
    pub catalog: Option<&'a Path>,
    pub default_model: Option<&'a str>,
}

/// The model provider of a Codex launch.
#[derive(Clone, Copy)]
pub struct CodexProvider<'a> {
    /// The id its threads are bound to: Codex takes `[A-Za-z0-9_-]` on argv.
    pub id: &'a str,
    /// Shown by Codex in its errors; it refuses an empty one.
    pub name: &'a str,
    pub base_url: &'a str,
    pub api_key: &'a str,
}

// Hand-written so the key never reaches a log line.
impl fmt::Debug for CodexProvider<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexProvider")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("connection {0} does not exist")]
    NotFound(AgentInstanceId),
    #[error("connection {instance} has an account mode this version doesn't know: {mode:?}")]
    UnknownMode {
        instance: AgentInstanceId,
        mode: String,
    },
    #[error("connection {instance} shares with {target:?}, not a connection of the same agent")]
    BadShareTarget {
        instance: AgentInstanceId,
        target: String,
    },
    #[error("connection {0} shares with one that leads back to it")]
    Cycle(AgentInstanceId),
    #[error("{kind} has no home variable, so its connection {instance} can't have its own folder")]
    NoHomeVar {
        instance: AgentInstanceId,
        kind: String,
    },
    #[error("{kind} can't share history, so its connection {instance} can't either")]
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
        "{instance} can't share the history of {target}: {target} keeps it under each \
         workspace ({why}), not in one directory to share"
    )]
    SharedHistoryPerWorkspace {
        instance: AgentInstanceId,
        target: AgentInstanceId,
        why: String,
    },
}

/// The home Codeg makes for a source that has a folder of its own and names
/// none:
/// `<data_dir>/agent-homes/<kind>@<slug>` (`agent_instance.home_dir`).
pub fn managed_home_dir(data_dir: &Path, instance: &AgentInstanceId) -> PathBuf {
    data_dir.join(AGENT_HOMES_DIR).join(instance.to_string())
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
/// (`config_override_keys`); nothing otherwise.
fn config_override(kind: AgentType, key: &str, value: &str) -> Vec<String> {
    match catalog::record(kind) {
        Some(record) if record.allows_config_override(key) => {
            vec!["-c".to_owned(), format!("{key}={value}")]
        }
        _ => Vec::new(),
    }
}

/// Whether `name` is one of `kind`'s credential or routing variables. For
/// Claude Code the rule is prefix-based: the named lists, the OAuth token and
/// provider-switch families, any `CLAUDE_CODE_*` file descriptor, and every
/// `ANTHROPIC_*` variable but the model choices. Names compare
/// case-insensitively when `case_insensitive` (Windows).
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

/// Whether a launch of this type runs on what the kind's env and Codeg's
/// environment name: the kind's own settings, and a provider the CLI keeps
/// itself, whose key may be there.
pub fn keeps_routing(source_type: SourceType) -> bool {
    matches!(source_type, SourceType::Own | SourceType::BuiltIn)
}

/// Whether what the login shell exports as `name` is for a launch of `kind`. A
/// token of GitHub's goes only to an agent that signs in with it: all another
/// one starts would have it, and nothing there asks for it.
pub fn takes_export(kind: AgentType, name: &str) -> bool {
    !GITHUB_TOKEN_VARS.contains(&name) || is_credential_var(kind, name, false)
}

/// Whether `name` decides what a launch of `kind` runs on: a credential or
/// route ([`is_credential_var`]), what goes with the vendor's key (a region, a
/// company address) or Antigravity's gateway, one of Claude's model choices
/// ([`CLAUDE_ROUTED_VARS`]), the service of Grok's models.
/// Unless its type keeps them ([`keeps_routing`]), a source takes none from the
/// kind's env, a config file or Codeg's environment.
pub fn is_routing_var(kind: AgentType, name: &str, case_insensitive: bool) -> bool {
    is_credential_var(kind, name, case_insensitive)
        || routing_names(kind).any(|var| same_name(name, var, case_insensitive))
}

/// Whether a launch of `kind` that sets or removes `name` says by that what it
/// runs on: [`is_routing_var`] without the choice of a model.
pub fn says_what_runs(kind: AgentType, name: &str, case_insensitive: bool) -> bool {
    is_credential_var(kind, name, case_insensitive)
        || routing_names(kind)
            .filter(|var| !CLAUDE_ROUTED_VARS.contains(var))
            .any(|var| same_name(name, var, case_insensitive))
}

/// The names [`is_routing_var`] knows beside the credentials.
fn routing_names(kind: AgentType) -> impl Iterator<Item = &'static str> {
    let named: &'static [&'static str] = match kind {
        AgentType::ClaudeCode => CLAUDE_ROUTED_VARS,
        AgentType::Antigravity => ANTIGRAVITY_GATEWAY_VARS,
        AgentType::Grok => GROK_ROUTED_VARS,
        _ => &[],
    };
    let key = catalog::own_key(kind)
        .into_iter()
        .flat_map(|form| std::iter::once(&form.env).chain(&form.extra))
        .map(String::as_str);
    named.iter().copied().chain(key)
}

/// The variables a source of `kind` that names itself what it runs on never
/// inherits: the kind's named credential and routing variables, plus every
/// inherited name the prefix rule of [`is_credential_var`] matches (spelled as
/// inherited). Sorted, without repeats; empty for a kind with no such
/// variables. The kind's credential slots come on top
/// ([`InstancePlan::credential_slots`]).
pub fn credential_removals(
    kind: AgentType,
    inherited: &[String],
    case_insensitive: bool,
) -> Vec<String> {
    let mut out: BTreeSet<String> = named_credential_vars(kind)
        .iter()
        .flat_map(|list| list.iter().copied())
        .chain(routing_names(kind))
        .map(str::to_owned)
        .collect();
    out.extend(
        inherited
            .iter()
            .filter(|name| is_routing_var(kind, name, case_insensitive))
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
        AgentType::CodeBuddy => &[CODE_BUDDY_CREDENTIAL_VARS],
        AgentType::Copilot => &[COPILOT_CREDENTIAL_VARS],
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
        source_policy_json: None,
    }
}

/// Where a source's home is and what its launch adds for it.
#[derive(Debug, Default)]
struct HomePlan {
    /// The home is the kind's own (reached through `same_folder` sources): the
    /// kind's env names it.
    kind_home: bool,
    /// The home variables the launch sets: for the kind's own home, the ones
    /// the kind's env sets, as it names them.
    set: BTreeMap<String, String>,
    /// Variables removed so the home is never left for another directory.
    remove: Vec<String>,
    /// More variables only `set` may name: for the kind's own home, every
    /// home and store variable of the kind, so one the kind leaves unset
    /// stays unset (inherited, as for the bare kind) rather than redirected.
    fixed: Vec<String>,
    args: Vec<String>,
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

    /// The source whose folder or history `row` shares; the bare kind when it
    /// names none.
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

    /// The source's own folder: its home variable and the directory, exactly as
    /// stored, else the one Codeg makes for it.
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

    /// What keeps the kind's stores in the folder `dir`, where its home
    /// variable alone doesn't.
    fn stores_in(&self, dir: &str) -> BTreeMap<String, String> {
        let stores = self.record().map(|record| &record.folder_stores);
        stores
            .into_iter()
            .flatten()
            .map(|(var, value)| {
                let Some(path) = value.strip_prefix(FOLDER_PLACEHOLDER) else {
                    return (var.clone(), value.clone());
                };
                let parts = path.split('/').filter(|part| !part.is_empty());
                let at = parts.fold(PathBuf::from(dir), |at, part| at.join(part));
                (var.clone(), at.to_string_lossy().into_owned())
            })
            .collect()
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
    /// top, as for the bare kind's launch; a source in that folder runs with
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

    /// The kind's own home, as a `same_folder` source runs in it: the bare
    /// kind's home selectors (the kind's home and store variables, `HOME` and
    /// `USERPROFILE`) exactly as the kind's env has them, set or unset, in its
    /// spelling; no other env names one. A store of sign-ins that the kind's
    /// env names is left out: the source has its own.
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
            .filter(|(name, _)| !is_credential_var(self.kind, name, case_insensitive))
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
        let stored = row.account_mode.as_deref().unwrap_or_default();
        let mode = parse_account_mode(stored).ok_or_else(|| ResolveError::UnknownMode {
            instance: id.clone(),
            mode: stored.to_owned(),
        })?;
        match mode {
            AccountMode::SeparateFolder => {
                let (var, dir) = self.own_folder(id, row)?;
                let mut set = self.stores_in(&dir);
                set.insert(var, dir);
                let remove = self.outranking(&set);
                Ok(HomePlan {
                    set,
                    remove,
                    ..HomePlan::default()
                })
            }
            AccountMode::ShareHistory => self.shared_history_home(id, row, seen),
            AccountMode::SameFolder => {
                let target = self.share_target(id, row)?;
                if target.is_default() {
                    return Ok(self.kind_home_plan());
                }
                self.home_plan(&target, seen)
            }
        }
    }

    /// A Codex shadow home over its base, or a Pi home whose sessions are
    /// another source's.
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
            Protocol::NativeClaude
            | Protocol::NativeOpenCode
            | Protocol::NativeZCode
            | Protocol::Acp => {
                return Err(unsupported());
            }
        }
        plan.remove = self.outranking(&set);
        plan.set = set;
        Ok(plan)
    }
}

/// Overlay `instance` on its kind (see the module docs). `kind_secret_vars`
/// are the kind's credential slots the env funnel fills (its key and endpoint
/// variables), which only the kind's own settings take from the kind's env or
/// from Codeg.
pub fn plan(
    instance: &AgentInstanceId,
    rows: InstanceRows<'_>,
    data_dir: &Path,
    kind_secret_vars: &[&str],
    env: &dyn LaunchEnvironment,
) -> Result<InstancePlan, ResolveError> {
    let kind = instance.kind();
    let kind_enabled = rows.kind_row.is_none_or(|row| row.enabled);
    if instance.is_default() {
        let converted = rows.kind_row.is_none_or(|row| row.model_provider_id.is_none());
        return Ok(InstancePlan {
            instance: instance.clone(),
            source_type: SourceType::Own,
            setting: rows.kind_row.cloned(),
            availability: if !kind_enabled {
                Availability::KindDisabled
            } else if converted {
                Availability::Enabled
            } else {
                Availability::NotConverted
            },
            provider: None,
            native_provider: None,
            default_model: None,
            home_set: BTreeMap::new(),
            home_remove: Vec::new(),
            home_fixed: Vec::new(),
            owner_home: false,
            credential_slots: Vec::new(),
            args: Vec::new(),
        });
    }

    let ctx = Ctx {
        kind,
        rows,
        data_dir,
        env,
    };
    let row = ctx.row(instance)?;
    let source_type = source_type_of(row);
    let kept = keeps_routing(source_type);
    let home = ctx.home_plan(instance, &mut Vec::new())?;
    let case_insensitive = env.case_insensitive();

    // The kind's env without what a source runs on; then the source's own env
    // and secrets; none of them naming the home, what would move it, or
    // `HOME`, in any spelling; the home last, as stored.
    let mut overlay: BTreeMap<String, String> = kind_env(kind, rows.kind_row)
        .into_iter()
        .filter(|(name, _)| {
            kept || (!is_routing_var(kind, name, case_insensitive)
                && !kind_secret_vars
                    .iter()
                    .any(|secret| same_name(name, secret, case_insensitive)))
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

    let availability = if row.removed_at.is_some() {
        Availability::Removed
    } else if !kind_enabled {
        Availability::KindDisabled
    } else if !row.enabled {
        Availability::InstanceDisabled
    } else {
        Availability::Enabled
    };
    let named = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    Ok(InstancePlan {
        instance: instance.clone(),
        source_type,
        setting: Some(setting),
        availability,
        provider: row
            .model_provider_id
            .filter(|_| source_type == SourceType::Provider)
            .map(|id| PlannedProvider {
                id,
                protocol: named(&row.model_provider_protocol),
                model: named(&row.model_provider_model),
            }),
        native_provider: named(&row.native_provider)
            .filter(|_| source_type == SourceType::BuiltIn),
        default_model: named(&row.default_model),
        home_set: home.set,
        home_remove: home.remove,
        home_fixed: home.fixed,
        owner_home: home.kind_home,
        credential_slots: kind_secret_vars
            .iter()
            .filter(|_| !kept)
            .map(|name| (*name).to_owned())
            .collect(),
        args: home.args,
    })
}

/// The names only the resolver sets for a source with a folder: its home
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
/// add the removals the source needs: its home's, the variable Claude Code
/// never gets, and, unless its type keeps them ([`keeps_routing`]), every
/// variable that would decide what it runs on ([`credential_removals`], its credential
/// slots). A folder of its own is the resolver's: whatever the funnel read
/// (the agent's own config file included) never sets its home variables, the
/// variables that would move it or `HOME`, in any spelling. In the kind's own
/// home ([`InstancePlan::owner_home`]) they are the bare kind's: the funnel's,
/// as it left them, which it made from the kind env's ones and the same config
/// file the bare kind's launch reads.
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
    if !keeps_routing(plan.source_type) {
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

/// What a Codex launch runs on, on argv: whatever a shared `config.toml` names
/// (a provider, an address, a login it refuses) must not decide it, and Codex
/// reads none of it from the environment but `CODEX_ACCESS_TOKEN`, which hides
/// the login and is set for no source. Runs after [`split_env`], before
/// [`assemble`]; changes nothing for another kind, or for the kind's own
/// settings.
///
/// - `provider`: its definition under an id of its own, and that id picked. The
///   key goes over in [`CODEX_PROVIDER_KEY_VAR`]. The login in the folder's
///   `auth.json` is kept out of it (`cli_auth_credentials_store`): Codex would
///   go on using it for ChatGPT's plugins and settings, refresh it, and write
///   it back.
/// - `login`: the built-in provider at its own address, with a ChatGPT login
///   and nothing else: a key in `auth.json` reads as signed out.
/// - Both: the source's own models.
///
/// `recorded` is the provider id the thread this launch resumes was started
/// with, when it resumes one. Codex keeps a thread on that id for good: it
/// refuses the thread when nothing defines the id, and goes on at whatever
/// address and key a definition left in `config.toml` has. So that id is what the
/// source runs on too, where Codex lets it be ([`codex_opens_thread`]). Codex's
/// built-in provider can't be defined, only sent to another address: with that one a
/// thread goes on under a `provider` on its key as Codex's own login, which whoever
/// starts Codex signs in with ([`codex_built_in_key`]).
///
/// Only the keys the catalog lets Codeg pass go on argv
/// (`config_override_keys`).
pub fn route_codex_launch(
    plan: &mut InstancePlan,
    launch_env: &mut LaunchEnv,
    provider: Option<CodexProvider<'_>>,
    models: CodexModels<'_>,
    recorded: Option<&str>,
    env: &dyn LaunchEnvironment,
) {
    let kind = plan.instance.kind();
    let codex = catalog::record(kind).map(|record| record.protocol) == Some(Protocol::NativeCodex);
    if !codex || plan.source_type == SourceType::Own {
        return;
    }
    let case_insensitive = env.case_insensitive();
    let mut remove: BTreeSet<String> = std::mem::take(&mut launch_env.env_remove)
        .into_iter()
        .collect();
    let mut unset = |names: &[&str], env_set: &mut BTreeMap<String, String>| {
        env_set.retain(|name, _| !names.iter().any(|var| same_name(name, var, case_insensitive)));
        remove.extend(names.iter().map(|var| (*var).to_owned()));
    };
    unset(CODEX_KEY_VARS, &mut launch_env.env_set);
    unset(&[CODEX_PROVIDER_KEY_VAR], &mut launch_env.env_set);

    let mut overrides: Vec<(String, String)> = Vec::new();
    let mut set = |key: &str, value: String| overrides.push((key.to_owned(), value));
    let text = toml_string;
    match (plan.source_type, provider) {
        (SourceType::Login, _) => {
            set("model_provider", text(CODEX_BUILT_IN_PROVIDER));
            set("openai_base_url", text(""));
            set("chatgpt_base_url", text(CODEX_CHATGPT_BASE_URL));
            set("forced_login_method", text("chatgpt"));
            let alias = recorded.filter(|id| {
                *id != CODEX_BUILT_IN_PROVIDER && codex_opens_thread(false, id)
            });
            if let Some(alias) = alias {
                // Whatever `config.toml` says of the id, now or later: the login goes
                // nowhere else.
                let address = format!("{CODEX_CHATGPT_BASE_URL}codex");
                for (key, value) in openai_as(alias, Some(&address)) {
                    set(&key, value);
                }
            }
        }
        (_, Some(provider)) if recorded == Some(CODEX_BUILT_IN_PROVIDER) => {
            set("model_provider", text(CODEX_BUILT_IN_PROVIDER));
            set("openai_base_url", text(provider.base_url));
            set("forced_login_method", text("api"));
            set("cli_auth_credentials_store", text("ephemeral"));
            launch_env.env_set.insert(
                CODEX_PROVIDER_KEY_VAR.to_owned(),
                provider.api_key.to_owned(),
            );
        }
        (_, Some(provider)) => {
            set("model_provider", text(provider.id));
            let alias = recorded.filter(|id| *id != provider.id && codex_opens_thread(true, id));
            let name = codex_provider_name(provider.id, provider.name);
            for id in std::iter::once(provider.id).chain(alias) {
                let field = |name: &str| format!("model_providers.{id}.{name}");
                set(&field("name"), text(name));
                set(&field("base_url"), text(provider.base_url));
                set(&field("wire_api"), text("responses"));
                set(&field("env_key"), text(CODEX_PROVIDER_KEY_VAR));
            }
            if let Some(alias) = alias {
                // What `config.toml` may still say of it.
                let field = format!("model_providers.{alias}.requires_openai_auth");
                set(&field, "false".to_owned());
            }
            set("cli_auth_credentials_store", text("ephemeral"));
            launch_env.env_set.insert(
                CODEX_PROVIDER_KEY_VAR.to_owned(),
                provider.api_key.to_owned(),
            );
        }
        (_, None) => {}
    }
    if let Some(file) = models.catalog {
        set("model_catalog_json", text(&file.to_string_lossy()));
    }
    if let Some(model) = models.default_model {
        set("model", text(model));
    }
    for (key, value) in overrides {
        plan.args.extend(config_override(kind, &key, &value));
    }
    launch_env.env_remove = without_set_names(remove, &launch_env.env_set, case_insensitive);
}

/// Have the agent's own settings, which run on Codex's built-in provider, open a thread
/// that was started with the provider `recorded`: that is the built-in one under
/// another name, at `address` where they have another one for it. Only for one that
/// `config.toml` doesn't define ([`codex_opens_thread`]).
pub fn route_own_codex_thread(plan: &mut InstancePlan, recorded: &str, address: Option<&str>) {
    let kind = plan.instance.kind();
    for (key, value) in openai_as(recorded, address) {
        plan.args.extend(config_override(kind, &key, &value));
    }
}

/// The settings that make `id` Codex's built-in provider, on the login or key that has;
/// without an `address` at OpenAI's, which Codex picks by the name.
fn openai_as(id: &str, address: Option<&str>) -> Vec<(String, String)> {
    let field = |name: &str| format!("model_providers.{id}.{name}");
    let mut settings = vec![(field("name"), toml_string("OpenAI"))];
    settings.extend(address.map(|address| (field("base_url"), toml_string(address))));
    settings.extend([
        (field("wire_api"), toml_string("responses")),
        (field("requires_openai_auth"), "true".to_owned()),
    ]);
    settings
}

/// Whether a launch of Codeg's own on a source ([`route_codex_launch`]) opens a thread
/// that was started with the provider `recorded`. `on_provider`: the source is a model
/// provider of Codeg's; else it is a login, the agent's own settings with one included.
/// A login is only put in the place of a provider of Codeg's: any other one the user
/// may have, with an address and a key of its own.
pub fn codex_opens_thread(on_provider: bool, recorded: &str) -> bool {
    if CODEX_RESERVED_PROVIDERS.contains(&recorded) {
        return recorded == CODEX_BUILT_IN_PROVIDER;
    }
    // One segment of a `-c` key.
    let is_plain = recorded
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    !recorded.is_empty()
        && is_plain
        && (on_provider || recorded.starts_with(CODEX_CODEG_PROVIDERS))
}

/// The key Codex is to be signed in with before a thread is opened, for a launch with
/// these `-c` settings and variables: one that runs a model provider in the place of
/// Codex's built-in one ([`route_codex_launch`]), which takes no key from a variable.
pub fn codex_built_in_key<'a>(
    config: &BTreeMap<String, String>,
    env_set: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    let picked = config.get("model_provider")?.trim().trim_matches('"');
    (picked == CODEX_BUILT_IN_PROVIDER)
        .then(|| env_set.get(CODEX_PROVIDER_KEY_VAR).map(String::as_str))
        .flatten()
}

/// What Codex is told the provider `id` is called: its `name`, or the id where
/// that is empty, which Codex refuses, or a vendor's ([`CODEX_VENDOR_NAMES`]).
pub fn codex_provider_name<'a>(id: &'a str, name: &'a str) -> &'a str {
    let name = name.trim();
    let taken = CODEX_VENDOR_NAMES
        .iter()
        .any(|vendor| vendor.eq_ignore_ascii_case(name));
    if name.is_empty() || taken {
        id
    } else {
        name
    }
}

/// Whether a thread that Codex says runs on `provider` runs on what `launch` is
/// for: the provider [`route_codex_launch`] picked, or one it defined as the
/// same (the id an older thread names). Codex goes on with a thread on the
/// provider it was started with while a `config.toml` defines that one,
/// whatever the launch picks. The kind's own settings run on whatever theirs
/// says.
pub fn codex_runs_on(launch: &ResolvedLaunch, provider: Option<&str>) -> bool {
    if launch.instance.is_default() {
        return true;
    }
    let mut given = launch
        .args
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .filter_map(|pair| pair[1].split_once('='))
        .filter_map(|(key, value)| -> Option<String> {
            match key.strip_prefix("model_providers.") {
                Some(field) => field.split_once('.').map(|(id, _)| id.to_owned()),
                None if key == "model_provider" => serde_json::from_str(value).ok(),
                None => None,
            }
        })
        .peekable();
    given.peek().is_none() || given.any(|id| Some(id.as_str()) == provider)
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

/// The finished resolution: the caller's command with the source's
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

        fn shell_vars(&self) -> BTreeMap<String, String> {
            BTreeMap::new()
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
            slug: parsed.slug().map(str::to_owned),
            source_type: SourceType::Login.as_str().to_owned(),
            name: "Work".to_owned(),
            color: None,
            enabled: true,
            pending: false,
            sort_order: 1,
            auto_use: true,
            fallback_model: None,
            last_started_at: None,
            last_chosen_at: None,
            account_mode: Some(mode.to_owned()),
            home_dir: home.map(str::to_owned),
            share_with: share.map(str::to_owned),
            env_json: None,
            secret_refs_json: None,
            model_provider_id: None,
            model_provider_protocol: None,
            model_provider_model: None,
            native_provider: None,
            default_model: None,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
            removed_at: None,
        }
    }

    /// A source on a model provider, in the folder of `share` (the kind's own
    /// without one).
    fn provider_row(id: &str, share: Option<&str>) -> agent_instance::Model {
        agent_instance::Model {
            source_type: SourceType::Provider.as_str().to_owned(),
            model_provider_id: Some(7),
            model_provider_protocol: Some("openai_responses".to_owned()),
            model_provider_model: Some("gpt-x".to_owned()),
            ..row(id, "same_folder", None, share)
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

    /// Where Claude Code keeps its Console sign-ins when its folder is `dir`.
    fn anthropic_in(dir: &str) -> String {
        Path::new(dir).join("anthropic").to_string_lossy().into_owned()
    }

    /// `sessions` under `dir`, as `Path::join` spells it on this platform.
    fn sessions_of(dir: &str) -> String {
        Path::new(dir).join("sessions").to_string_lossy().into_owned()
    }

    #[test]
    fn the_kinds_own_settings_are_its_row_as_it_is() {
        let fixture = Fixture::new().inheriting(&["ANTHROPIC_API_KEY", "PATH"]);
        let kind = kind_row(
            AgentType::ClaudeCode,
            &[("ANTHROPIC_API_KEY", "sk-kind"), ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "8000")],
        );
        let plan = plan_of("claude_code", &kind, &[], &fixture).unwrap();
        assert_eq!(plan.setting.as_ref(), Some(&kind));
        assert_eq!(plan.source_type, SourceType::Own);
        assert_eq!(plan.provider, None);
        assert_eq!(plan.availability, Availability::Enabled);
        assert!(plan.home_remove.is_empty() && plan.args.is_empty());
        assert!(plan.home_set.is_empty() && plan.credential_slots.is_empty());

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

    /// Its history can be read meanwhile, and its added sources name what they
    /// run on themselves.
    #[test]
    fn a_kind_still_bound_the_old_way_doesnt_launch_on_its_own_settings() {
        let fixture = Fixture::new();
        let bound = agent_setting::Model {
            model_provider_id: Some(7),
            ..kind_row(AgentType::ClaudeCode, &[])
        };
        let added = [row("claude_code@work", "separate_folder", None, None)];
        let availability = |raw: &str, kind: &agent_setting::Model| {
            plan_of(raw, kind, &added, &fixture).unwrap().availability
        };
        assert_eq!(availability("claude_code", &bound), Availability::NotConverted);
        assert_eq!(availability("claude_code@work", &bound), Availability::Enabled);
        let off = agent_setting::Model {
            enabled: false,
            ..bound
        };
        assert_eq!(availability("claude_code", &off), Availability::KindDisabled);
    }

    #[test]
    fn a_kind_without_a_row_launches_too() {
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
            assert_eq!(managed.home_set.get(var), Some(&expected), "{instance}");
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

    /// Kiro keeps its sign-in in one database for the computer, wherever its
    /// home is (kiro-cli 3.14.0): a second login there replaces the first.
    #[test]
    fn a_login_kept_outside_the_home_moves_into_a_folder_of_its_own() {
        const DATABASE: &str = "KIRO_TEST_DB_PATH";
        let fixture = Fixture::new().inheriting(&[DATABASE]);
        let kiro = kind_row(AgentType::Kiro, &[]);
        let mut beside = row("kiro@key", "same_folder", None, None);
        beside.env_json = Some(format!(r#"{{"{DATABASE}":"/mine.sqlite3"}}"#));
        let mut within = row("kiro@within", "same_folder", None, None);
        within.share_with = Some("kiro@work".to_owned());
        let added = [
            row("kiro@work", "separate_folder", Some("/work/kiro"), None),
            within,
            beside,
        ];
        let folder = Path::new("/work/kiro");
        let database = folder.join("data").join("data.sqlite3");
        let expected = [
            ("KIRO_HOME", "/work/kiro"),
            (DATABASE, database.to_str().unwrap()),
        ];
        for id in ["kiro@work", "kiro@within"] {
            let plan = plan_of(id, &kiro, &added, &fixture).unwrap();
            assert_eq!(plan.home_set, map(&expected), "{id}");
            assert!(plan.home_remove.is_empty(), "{id}");
            let env = split_env(&plan, env_of(&plan), &fixture);
            assert_eq!(env.env_set.get(DATABASE).map(String::as_str), database.to_str());
        }
        // The user's own login stays where Kiro has it.
        for id in ["kiro", "kiro@key"] {
            let plan = plan_of(id, &kiro, &added, &fixture).unwrap();
            assert!(!env_of(&plan).contains_key(DATABASE), "{id}");
        }
    }

    /// Claude Code keeps a Console sign-in without a key, and reads a
    /// company's, in one folder for the computer, and would run an added login
    /// on it (2.1.358).
    #[test]
    fn an_added_claude_login_never_runs_on_a_console_sign_in_of_the_computer() {
        const PROFILES: &str = "ANTHROPIC_CONFIG_DIR";
        let fixture = Fixture::new().inheriting(&[PROFILES]);
        let kind = kind_row(AgentType::ClaudeCode, &[(PROFILES, "/company")]);
        let mut work = row("claude_code@work", "separate_folder", Some("/work/claude"), None);
        work.env_json = Some(format!(r#"{{"{PROFILES}":"/elsewhere"}}"#));
        let added = [
            work,
            row("claude_code@within", "same_folder", None, Some("claude_code@work")),
            row("claude_code@beside", "same_folder", None, None),
        ];
        let own = Path::new("/work/claude").join("anthropic");
        for id in ["claude_code@work", "claude_code@within"] {
            let plan = plan_of(id, &kind, &added, &fixture).unwrap();
            let env = split_env(&plan, env_of(&plan), &fixture);
            assert_eq!(env.env_set.get(PROFILES).map(String::as_str), own.to_str(), "{id}");
            assert!(!env.env_remove.contains(&PROFILES.to_owned()), "{id}");
        }
        // Beside the kind's own login it is not the kind's either.
        let plan = plan_of("claude_code@beside", &kind, &added, &fixture).unwrap();
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert!(!env.env_set.contains_key(PROFILES));
        assert!(env.env_remove.contains(&PROFILES.to_owned()));
        // The user's own settings stay on what they name.
        let plan = plan_of("claude_code", &kind, &added, &fixture).unwrap();
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(env.env_set.get(PROFILES).map(String::as_str), Some("/company"));
    }

    /// Antigravity keeps its sign-in in one entry of the computer's keyring,
    /// unless told to keep it in a file of its folder (agy 1.6.4).
    #[test]
    fn a_login_of_the_keyring_becomes_a_file_in_a_folder_of_its_own() {
        const IN_A_FILE: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";
        let fixture = Fixture::new();
        let agy = kind_row(AgentType::Antigravity, &[]);
        let added = [
            row("antigravity@work", "separate_folder", Some("/work/agy"), None),
            row("antigravity@key", "same_folder", None, None),
        ];
        let work = plan_of("antigravity@work", &agy, &added, &fixture).unwrap();
        let expected = [("GEMINI_HOME", "/work/agy"), (IN_A_FILE, "1")];
        assert_eq!(work.home_set, map(&expected));
        let env = split_env(&work, env_of(&work), &fixture);
        assert_eq!(env.env_set.get(IN_A_FILE).map(String::as_str), Some("1"));
        for id in ["antigravity", "antigravity@key"] {
            let plan = plan_of(id, &agy, &added, &fixture).unwrap();
            assert!(!env_of(&plan).contains_key(IN_A_FILE), "{id}");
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
    fn a_source_inherits_its_kinds_env_without_what_it_runs_on() {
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
                ("ANTHROPIC_CONFIG_DIR".to_owned(), anthropic_in("/work/claude")),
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
            .chain(CLAUDE_ROUTED_VARS)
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
        // A model choice is no credential: it is shown as it is.
        assert!(is_credential_var(AgentType::ClaudeCode, "ANTHROPIC_BASE_URL", false));
        assert!(!is_credential_var(AgentType::ClaudeCode, "ANTHROPIC_MODEL", false));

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
        let cases: [(AgentType, &[&str]); 9] = [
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
                &[
                    "KIMI_MODEL_API_KEY",
                    "KIMI_MODEL_BASE_URL",
                    "KIMI_MODEL_PROVIDER_TYPE",
                    "KIMI_MODEL_CAPABILITIES",
                    "KIMI_MODEL_THINKING_EFFORT",
                    "KIMI_CODE_CUSTOM_HEADERS",
                    "KIMI_CODE_BASE_URL",
                ],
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
            (
                AgentType::Copilot,
                &["COPILOT_PROVIDER_API_KEY", "COPILOT_PROVIDERS_CONFIG", "GH_TOKEN"],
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
    fn a_source_of_any_kind_inherits_no_credential() {
        // Cursor and OpenCode keep one home, so their sources run in it.
        let cases: [(AgentType, &str, &str, &[&str]); 9] = [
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
                &[
                    "KIMI_MODEL_API_KEY",
                    "KIMI_MODEL_PROVIDER_TYPE",
                    "KIMI_MODEL_MAX_CONTEXT_SIZE",
                    "KIMI_MODEL_TEMPERATURE",
                    "KIMI_CODE_CUSTOM_HEADERS",
                ],
            ),
            (AgentType::Cursor, "cursor@work", "same_folder", &["CURSOR_API_KEY"]),
            (
                AgentType::Copilot,
                "copilot@work",
                "separate_folder",
                &["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_GITHUB_TOKEN"],
            ),
            (
                AgentType::Antigravity,
                "antigravity@work",
                "separate_folder",
                &["AGY_LLM_GATEWAY_API_KEY", "AGY_LLM_GATEWAY_HEADERS"],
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
                "same_folder",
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
    fn a_kinds_credential_slots_only_come_from_the_source() {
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
            "Claude_Code_Max_Output_Tokens",
        ]);
        let windows = credential_removals(AgentType::ClaudeCode, &inherited, true);
        assert!(windows.contains(&"anthropic_api_key".to_owned()));
        assert!(windows.contains(&"Claude_Code_Use_Vertex".to_owned()));
        assert!(windows.contains(&"Anthropic_Model".to_owned()));
        assert!(!windows.contains(&"Claude_Code_Max_Output_Tokens".to_owned()));
        let unix = credential_removals(AgentType::ClaudeCode, &inherited, false);
        assert!(!unix.iter().any(|name| inherited.contains(name)));

        // A name the launch sets is never removed, in any spelling.
        let mut fixture = Fixture::new().inheriting(&["anthropic_base_url", "anthropic_api_key"]);
        fixture.case_insensitive = true;
        let kind = kind_row(AgentType::ClaudeCode, &[]);
        let plan = plan_of(
            "claude_code@gw",
            &kind,
            &[row("claude_code@gw", "same_folder", None, None)],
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
    fn what_the_env_funnel_adds_for_a_source_applies() {
        let fixture = Fixture::new().inheriting(&["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"]);
        let kind = kind_row(AgentType::ClaudeCode, &[]);
        let plan = plan_of(
            "claude_code@gw",
            &kind,
            &[provider_row("claude_code@gw", None)],
            &fixture,
        )
        .unwrap();
        assert_eq!(
            plan.provider,
            Some(PlannedProvider {
                id: 7,
                protocol: Some("openai_responses".to_owned()),
                model: Some("gpt-x".to_owned()),
            })
        );
        // Its provider's address: that one, not Codeg's own; and the key
        // Codeg's environment has goes nowhere near it.
        let mut runtime = env_of(&plan);
        runtime.insert("ANTHROPIC_BASE_URL".to_owned(), "https://gw.example".to_owned());
        let env = split_env(&plan, runtime, &fixture);
        assert_eq!(
            env.env_set.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://gw.example")
        );
        assert!(!env.env_remove.contains(&"ANTHROPIC_BASE_URL".to_owned()));
        assert!(env.env_remove.contains(&"ANTHROPIC_API_KEY".to_owned()));
        assert!(env.env_remove.contains(&CLAUDE_SECURE_STORAGE_VAR.to_owned()));
    }

    #[test]
    fn a_provider_the_cli_keeps_itself_runs_with_the_variables_its_key_may_be_in() {
        let fixture = Fixture::new().inheriting(&["OPENROUTER_API_KEY"]);
        let kind = kind_row(AgentType::Pi, &[("GROQ_API_KEY", "gsk-kind")]);
        let built_in = agent_instance::Model {
            source_type: SourceType::BuiltIn.as_str().to_owned(),
            native_provider: Some("groq".to_owned()),
            ..row("pi@groq", "same_folder", None, None)
        };
        let plan = plan_of("pi@groq", &kind, &[built_in], &fixture).unwrap();
        assert_eq!(plan.native_provider.as_deref(), Some("groq"));
        assert_eq!(plan.provider, None);
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(env.env_set, map(&[("GROQ_API_KEY", "gsk-kind")]));
        assert!(env.env_remove.is_empty(), "{:?}", env.env_remove);

        // A login beside it gets neither.
        let login = row("pi@login", "same_folder", None, None);
        let plan = plan_of("pi@login", &kind, &[login], &fixture).unwrap();
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert!(env.env_set.is_empty());
        assert!(env.env_remove.contains(&"OPENROUTER_API_KEY".to_owned()));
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
        let anthropic = anthropic_in("/work/claude");
        assert_eq!(
            env_of(&plan),
            map(&[
                ("ANTHROPIC_CONFIG_DIR", anthropic.as_str()),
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
                ("ANTHROPIC_CONFIG_DIR", anthropic.as_str()),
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

        // The kind's own settings are its row as it is.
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
        assert!(plan.home_remove.is_empty());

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

    /// The `-c key=value` pairs of `args`, in order.
    fn overrides(args: &[String]) -> Vec<&str> {
        args.chunks(2)
            .map(|pair| {
                assert_eq!(pair[0], "-c");
                pair[1].as_str()
            })
            .collect()
    }

    #[test]
    fn a_codex_source_names_its_route_on_argv() {
        let fixture = Fixture::new().inheriting(&["CODEX_ACCESS_TOKEN", "PATH"]);
        let kind = kind_row(
            AgentType::Codex,
            &[("CODEX_HOME", "/base/codex"), ("OPENAI_API_KEY", "sk-kind")],
        );
        let mut hidden = row("codex@beside", "same_folder", None, None);
        hidden.env_json = Some(r#"{"CODEX_ACCESS_TOKEN":"tok"}"#.to_owned());
        let added = [
            row("codex@work", "share_history", None, None),
            hidden,
            provider_row("codex@gw", None),
            provider_row("codex@gw-work", Some("codex@work")),
        ];
        let launch = |raw: &str, provider: Option<CodexProvider<'_>>, models: CodexModels<'_>| {
            let mut plan = plan_of(raw, &kind, &added, &fixture).unwrap();
            let mut env = split_env(&plan, env_of(&plan), &fixture);
            route_codex_launch(&mut plan, &mut env, provider, models, None, &fixture);
            (plan.args, env)
        };
        let login = [
            r#"model_provider="openai""#,
            r#"openai_base_url="""#,
            r#"chatgpt_base_url="https://chatgpt.com/backend-api/""#,
            r#"forced_login_method="chatgpt""#,
        ];

        // A login, in a home of its own or beside a key in the kind's: the
        // built-in provider at its own address, whatever config.toml says, and
        // nothing that hides the login.
        for raw in ["codex@work", "codex@beside"] {
            let (args, env) = launch(raw, None, CodexModels::default());
            assert!(overrides(&args).ends_with(&login), "{raw}: {args:?}");
            assert!(!env.env_set.contains_key("CODEX_ACCESS_TOKEN"), "{raw}");
            for name in ["CODEX_ACCESS_TOKEN", CODEX_PROVIDER_KEY_VAR] {
                assert!(env.env_remove.contains(&name.to_owned()), "{raw}: {name}");
            }
        }

        // A provider: defined and picked, its key only in its variable, the
        // login in the folder kept out of it. Alike in another source's home,
        // over what that home adds.
        let provider = CodexProvider {
            id: "codeg-0123456789",
            name: "My \"GW\"",
            base_url: "https://gw.example/v1",
            api_key: "sk-gw",
        };
        let models = CodexModels {
            catalog: Some(Path::new("/data/models.json")),
            default_model: Some("gpt-x"),
        };
        for raw in ["codex@gw", "codex@gw-work"] {
            let (args, env) = launch(raw, Some(provider), models);
            assert!(
                overrides(&args).ends_with(&[
                    r#"model_provider="codeg-0123456789""#,
                    r#"model_providers.codeg-0123456789.name="My \"GW\"""#,
                    r#"model_providers.codeg-0123456789.base_url="https://gw.example/v1""#,
                    r#"model_providers.codeg-0123456789.wire_api="responses""#,
                    r#"model_providers.codeg-0123456789.env_key="CODEG_PROVIDER_API_KEY""#,
                    r#"cli_auth_credentials_store="ephemeral""#,
                    r#"model_catalog_json="/data/models.json""#,
                    r#"model="gpt-x""#,
                ]),
                "{raw}: {args:?}"
            );
            assert!(!args.iter().any(|arg| arg.contains("sk-gw")), "{raw}");
            assert_eq!(
                env.env_set.get(CODEX_PROVIDER_KEY_VAR).map(String::as_str),
                Some("sk-gw"),
                "{raw}"
            );
            assert!(!env.env_remove.contains(&CODEX_PROVIDER_KEY_VAR.to_owned()));
            assert!(!env.env_set.contains_key("OPENAI_API_KEY"), "{raw}");
        }

        // A login's models are its own too.
        let (args, _) = launch("codex@beside", None, models);
        assert!(overrides(&args)
            .ends_with(&[r#"model_catalog_json="/data/models.json""#, r#"model="gpt-x""#]));

        // The kind's own settings: as the CLI is set up.
        let (args, env) = launch("codex", None, CodexModels::default());
        assert!(args.is_empty(), "{args:?}");
        assert_eq!(env.env_set.get("OPENAI_API_KEY").map(String::as_str), Some("sk-kind"));
        assert!(env.env_remove.is_empty());
    }

    /// Codex keeps a thread on the provider id it was started with, so a
    /// source's launch makes that id its own provider.
    #[test]
    fn a_resumed_codex_thread_goes_on_with_its_sources_provider() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[]);
        let added = [
            row("codex@work", "separate_folder", None, None),
            provider_row("codex@gw", None),
        ];
        let launch = |raw: &str, recorded: Option<&str>| {
            let mut plan = plan_of(raw, &kind, &added, &fixture).unwrap();
            let mut env = split_env(&plan, env_of(&plan), &fixture);
            let provider = (raw == "codex@gw").then_some(CodexProvider {
                id: "codeg-new",
                name: "GW",
                base_url: "https://gw.example/v1",
                api_key: "sk-gw",
            });
            let models = CodexModels::default();
            route_codex_launch(&mut plan, &mut env, provider, models, recorded, &fixture);
            plan.args
        };

        // The same id, or one Codex takes no definition of: nothing more.
        let plain = launch("codex@gw", None);
        for recorded in ["codeg-new", "ollama", "lmstudio", "my.gw", ""] {
            assert_eq!(launch("codex@gw", Some(recorded)), plain, "{recorded}");
        }

        // Codex's built-in one: sent to this provider, and to no login.
        let args = launch("codex@gw", Some("openai"));
        assert_eq!(
            overrides(&args),
            [
                r#"model_provider="openai""#,
                r#"openai_base_url="https://gw.example/v1""#,
                r#"forced_login_method="api""#,
                r#"cli_auth_credentials_store="ephemeral""#,
            ]
        );

        // Another one, whatever config.toml says of it: this provider.
        for recorded in ["codeg", "codeg-4", "mine"] {
            let args = launch("codex@gw", Some(recorded));
            let given = overrides(&args);
            assert_eq!(given[0], r#"model_provider="codeg-new""#);
            for id in ["codeg-new", recorded] {
                for field in [
                    r#"name="GW""#,
                    r#"base_url="https://gw.example/v1""#,
                    r#"wire_api="responses""#,
                    r#"env_key="CODEG_PROVIDER_API_KEY""#,
                ] {
                    let define = format!("model_providers.{id}.{field}");
                    assert!(given.contains(&define.as_str()), "{define}: {given:?}");
                }
            }
            let login = format!("model_providers.{recorded}.requires_openai_auth=false");
            assert!(given.contains(&login.as_str()), "{given:?}");
        }

        // A login: OpenAI's own, under the other name it had.
        let plain = launch("codex@work", None);
        assert_eq!(launch("codex@work", Some("openai")), plain);
        for recorded in ["codeg-openai", "codeg-0123456789"] {
            let args = launch("codex@work", Some(recorded));
            let define = |field: &str| format!("model_providers.{recorded}.{field}");
            assert_eq!(
                overrides(&args[plain.len()..]),
                [
                    define(r#"name="OpenAI""#),
                    define(r#"base_url="https://chatgpt.com/backend-api/codex""#),
                    define(r#"wire_api="responses""#),
                    define("requires_openai_auth=true"),
                ]
            );
        }
        // What `config.toml` may have an address for never gets the login.
        for recorded in ["codeg", "mine", "ollama", ""] {
            assert_eq!(launch("codex@work", Some(recorded)), plain, "{recorded}");
        }
    }

    #[test]
    fn a_key_is_handed_over_only_for_codexs_built_in_provider() {
        let key = map(&[(CODEX_PROVIDER_KEY_VAR, "sk-gw")]);
        for (config, env, handed) in [
            (map(&[("model_provider", r#""openai""#)]), &key, Some("sk-gw")),
            (map(&[("model_provider", r#""codeg-new""#)]), &key, None),
            (map(&[("model_provider", r#""openai""#)]), &BTreeMap::new(), None),
            (map(&[]), &key, None),
        ] {
            assert_eq!(codex_built_in_key(&config, env), handed, "{config:?}");
        }
    }

    #[test]
    fn a_codex_thread_runs_on_what_its_launch_says() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[]);
        let added = [
            row("codex@work", "separate_folder", None, None),
            provider_row("codex@gw", None),
        ];
        let launch = |raw: &str, recorded: Option<&str>| {
            let mut plan = plan_of(raw, &kind, &added, &fixture).unwrap();
            let mut env = split_env(&plan, env_of(&plan), &fixture);
            let provider = (raw == "codex@gw").then_some(CodexProvider {
                id: "codeg-new",
                name: "GW",
                base_url: "https://gw.example/v1",
                api_key: "sk-gw",
            });
            let models = CodexModels::default();
            route_codex_launch(&mut plan, &mut env, provider, models, recorded, &fixture);
            let binding = CredentialBinding::new("codex:test");
            assemble(&plan, LaunchCommand::default(), env, &fixture, binding, None)
        };
        for (raw, recorded, runs_on) in [
            ("codex@gw", None, &["codeg-new"][..]),
            ("codex@gw", Some("codeg"), &["codeg-new", "codeg"][..]),
            // Codex's built-in one can't be defined, only led there.
            ("codex@gw", Some("openai"), &["openai"][..]),
            ("codex@gw", Some("ollama"), &["codeg-new"][..]),
            ("codex@work", None, &["openai"][..]),
            ("codex@work", Some("codeg"), &["openai"][..]),
            ("codex@work", Some("codeg-openai"), &["openai", "codeg-openai"][..]),
        ] {
            let launch = launch(raw, recorded);
            for provider in ["codeg-new", "codeg", "openai", "codeg-openai"] {
                assert_eq!(
                    codex_runs_on(&launch, Some(provider)),
                    runs_on.contains(&provider),
                    "{raw}, started on {recorded:?}: {provider}"
                );
            }
            assert!(!codex_runs_on(&launch, None), "{raw}: it has to say");
        }
        let own = launch("codex", None);
        for provider in [Some("codeg"), Some("openai"), None] {
            assert!(codex_runs_on(&own, provider), "{provider:?}");
        }
    }

    /// Codex goes by the name for some: a provider the user calls like one of
    /// them is told by its id.
    #[test]
    fn a_codex_provider_never_has_a_vendors_name() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Codex, &[]);
        let added = [provider_row("codex@gw", None)];
        for (name, told) in [
            (" My relay ", "My relay"),
            ("OpenAI proxy", "OpenAI proxy"),
            ("Amazon Bedrock", "codeg-new"),
            ("amazon bedrock ", "codeg-new"),
            ("OpenAI", "codeg-new"),
            (" ", "codeg-new"),
        ] {
            let mut plan = plan_of("codex@gw", &kind, &added, &fixture).unwrap();
            let mut env = split_env(&plan, env_of(&plan), &fixture);
            let provider = CodexProvider {
                id: "codeg-new",
                name,
                base_url: "https://gw.example/v1",
                api_key: "sk-gw",
            };
            let models = CodexModels::default();
            let recorded = Some("codeg");
            route_codex_launch(&mut plan, &mut env, Some(provider), models, recorded, &fixture);
            let given = overrides(&plan.args);
            for id in ["codeg-new", "codeg"] {
                let define = format!("model_providers.{id}.name=\"{told}\"");
                assert!(given.contains(&define.as_str()), "{define}: {given:?}");
            }
        }
    }

    #[test]
    fn another_kinds_launch_has_no_route_on_argv() {
        let fixture = Fixture::new();
        let kind = kind_row(AgentType::Pi, &[]);
        let added = [row("pi@work", "separate_folder", None, None)];
        let mut plan = plan_of("pi@work", &kind, &added, &fixture).unwrap();
        let mut env = split_env(&plan, env_of(&plan), &fixture);
        let before = env.clone();
        route_codex_launch(
            &mut plan,
            &mut env,
            None,
            CodexModels::default(),
            None,
            &fixture,
        );
        assert!(plan.args.is_empty());
        assert_eq!(env, before);
    }

    #[test]
    fn a_source_in_the_kinds_home_is_never_moved_to_another() {
        let fixture = Fixture::new();
        let mut alt = row("claude_code@alt", "same_folder", None, None);
        alt.env_json =
            Some(r#"{"CLAUDE_CONFIG_DIR":"/other/claude","HOME":"/other"}"#.to_owned());
        let alt = [alt];
        // What its own config file's `env` block adds.
        let native = map(&[("CLAUDE_CONFIG_DIR", "/native"), ("DISABLE_AUTOUPDATER", "1")]);

        // The kind names the home: that one, whatever the source's own env
        // names; and what the config file's `env` block makes of it is what
        // it makes of the bare kind's.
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

        // The kind leaves it unset: unset still (Codeg's own, as for the bare
        // kind), never the source's own.
        let bare = kind_row(AgentType::ClaudeCode, &[]);
        let plan = plan_of("claude_code@alt", &bare, &alt, &fixture).unwrap();
        assert!(env_of(&plan).is_empty());
        assert!(plan.home_set.is_empty());
        assert_eq!(
            plan.home_fixed,
            strings(&[
                "CLAUDE_CONFIG_DIR",
                "ANTHROPIC_CONFIG_DIR",
                "HOME",
                "USERPROFILE",
            ])
        );
        let env = split_env(&plan, BTreeMap::new(), &fixture);
        assert!(env.env_set.is_empty());
        assert!(!env.env_remove.contains(&"CLAUDE_CONFIG_DIR".to_owned()));

        // One in the folder of another on it, and Codex, alike.
        let mut gw = row("codex@gw", "same_folder", None, None);
        gw.env_json = Some(r#"{"CODEX_HOME":"/other/codex"}"#.to_owned());
        let mut on_gw = row("codex@on-gw", "same_folder", None, Some("codex@gw"));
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

        // Nor is a store in it: the kind's database, never one the source's
        // env names; one the shared config file's `env` table names is the
        // kind's too, so it stays.
        let fixture = Fixture::new();
        let mut db = row("codex@db", "same_folder", None, None);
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
        let mut renamed = row("qoder@renamed", "same_folder", None, None);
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
    fn a_source_in_the_kinds_home_takes_its_selectors_verbatim() {
        let fixture = Fixture::new();
        // The kind has a `HOME` and a session dir under it: the source runs
        // with both as the kind has them, `~` and all, whatever its own env
        // names.
        let pi = kind_row(
            AgentType::Pi,
            &[
                ("HOME", "/isolated"),
                ("PI_CODING_AGENT_SESSION_DIR", "~/sessions"),
                ("PI_SKIP_VERSION_CHECK", "1"),
            ],
        );
        let mut same = row("pi@same", "same_folder", None, None);
        same.env_json = Some(
            r#"{"HOME":"/mine","PI_CODING_AGENT_DIR":"/mine/pi","PI_OFFLINE":"1"}"#.to_owned(),
        );
        let sharer = row("pi@sharer", "share_history", Some("/work/pi"), Some("pi@same"));
        let added = [same, sharer];
        let plan = plan_of("pi@same", &pi, &added, &fixture).unwrap();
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
        // The funnel's output for them is the bare kind's (the same kind env
        // and config file), kept as it is.
        let mut runtime = env_of(&plan);
        runtime.insert("PI_CODING_AGENT_DIR".to_owned(), "/from/config".to_owned());
        let same_env = split_env(&plan, runtime.clone(), &fixture);
        let default_plan = plan_of("pi", &pi, &added, &fixture).unwrap();
        let default_env = split_env(&default_plan, runtime, &fixture);
        for var in ["HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"] {
            assert_eq!(same_env.env_set.get(var), default_env.env_set.get(var), "{var}");
        }
        // One sharing its history resolves the sessions from that same env
        // (the fixture takes a variable as it's named).
        let plan = plan_of("pi@sharer", &pi, &added, &fixture).unwrap();
        assert_eq!(plan.args, strings(&["--session-dir", "~/sessions"]));

        // The kind sets none: none is set, and none of the source's own.
        let bare = kind_row(AgentType::Pi, &[]);
        let plan = plan_of("pi@same", &bare, &added, &fixture).unwrap();
        assert!(plan.home_set.is_empty());
        assert_eq!(env_of(&plan), map(&[("PI_OFFLINE", "1")]));
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(env.env_set, map(&[("PI_OFFLINE", "1")]));
        assert!(!env
            .env_remove
            .iter()
            .any(|name| name == "HOME" || name.starts_with("PI_CODING_AGENT")));

        // Windows: in the kind's own spelling, which no other spelling in the
        // source's env replaces.
        let mut fixture = Fixture::new();
        fixture.case_insensitive = true;
        let codex = kind_row(
            AgentType::Codex,
            &[("codex_home", "/kind/codex"), ("Home", "/kind/home")],
        );
        let mut gw = row("codex@gw", "same_folder", None, None);
        gw.env_json = Some(r#"{"CODEX_HOME":"/mine/codex","HOME":"/mine"}"#.to_owned());
        let plan = plan_of("codex@gw", &codex, &[gw], &fixture).unwrap();
        let verbatim = map(&[("Home", "/kind/home"), ("codex_home", "/kind/codex")]);
        assert_eq!(plan.home_set, verbatim);
        assert_eq!(env_of(&plan), verbatim);
        let env = split_env(&plan, env_of(&plan), &fixture);
        assert_eq!(env.env_set, verbatim);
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

        // Sharing with the kind's own: its session dir as the kind resolves it.
        let with_default = row("pi@d", "share_history", Some("/work/pi-d"), None);
        let plan = plan_of("pi@d", &kind, &[with_default], &fixture).unwrap();
        assert_eq!(
            plan.args,
            strings(&["--session-dir", &sessions_of("/fixture/home/.pi/agent")])
        );
    }

    #[test]
    fn a_pi_sharer_never_follows_a_session_dir_its_owner_doesnt_use() {
        // Codeg's own environment names a session dir: an owner with a folder
        // of its own never gets it, so its sharer doesn't either …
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
        // … while the bare kind does use it, and so its sharer.
        let of_default = row("pi@d", "share_history", Some("/work/pi-d"), None);
        let plan = plan_of("pi@d", &kind, &[of_default], &fixture).unwrap();
        assert_eq!(plan.args, strings(&["--session-dir", "/elsewhere"]));
    }

    #[test]
    fn a_same_folder_source_runs_in_the_home_it_shares() {
        let fixture = Fixture::new();
        let kind = kind_row(
            AgentType::ClaudeCode,
            &[("CLAUDE_CONFIG_DIR", "/kind/claude"), ("ANTHROPIC_API_KEY", "sk")],
        );
        let work = row("claude_code@work", "separate_folder", Some("/work/claude"), None);
        let on_work = row("claude_code@gw", "same_folder", None, Some("claude_code@work"));
        let on_default = row("claude_code@alt", "same_folder", None, None);
        let added = [work, on_work, on_default];

        let plan = plan_of("claude_code@gw", &kind, &added, &fixture).unwrap();
        assert_eq!(
            env_of(&plan).get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/work/claude")
        );
        // On the bare kind: the kind's own home, as the kind names it, still
        // without the kind's credentials.
        let plan = plan_of("claude_code@alt", &kind, &added, &fixture).unwrap();
        assert_eq!(
            env_of(&plan),
            BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), "/kind/claude".to_owned())])
        );
        assert_eq!(plan.home_set, map(&[("CLAUDE_CONFIG_DIR", "/kind/claude")]));

        // Kinds with no home variable only have the kind's own folder.
        let claw = kind_row(AgentType::OpenClaw, &[]);
        let plan = plan_of(
            "open_claw@p",
            &claw,
            &[row("open_claw@p", "same_folder", None, None)],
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
        let a = row("claude_code@a", "same_folder", None, Some("claude_code@b"));
        let b = row("claude_code@b", "same_folder", None, Some("claude_code@a"));
        assert!(matches!(
            plan_of("claude_code@a", &kind, &[a, b], &fixture),
            Err(ResolveError::Cycle(_))
        ));
        assert!(matches!(
            plan_of("claude_code@nope", &kind, &[], &fixture),
            Err(ResolveError::NotFound(_))
        ));
        let foreign = row("claude_code@f", "same_folder", None, Some("codex@x"));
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
        after.sort_order = 9;
        after.auto_use = false;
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

        let provider = CodexProvider {
            id: "codeg-0123456789",
            name: "GW",
            base_url: "https://api.example.com/v1",
            api_key: "sk-route",
        };
        assert!(!format!("{provider:?}").contains("sk-route"));
    }

    #[test]
    fn assemble_appends_the_sources_args_and_names_every_root() {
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
