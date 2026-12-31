//! The env funnel: the runtime env a spawned agent gets
//! (`build_runtime_env_for_agent` and its helpers), and the launch a source
//! resolves to (`resolve_launch_for_instance`), which runs the funnel over the
//! source as `agents::resolver` overlays it on its kind.

use super::*;

use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, CredentialBinding, LastRoute, ProviderBinding, ResolvedLaunch,
    SourceType,
};

use crate::acp::cline_source;
use crate::acp::dialect::antigravity::launch::ANTIGRAVITY_AUTH_METHOD_ENV;
use crate::acp::dialect::{copilot, grok, kimi_code};
use crate::acp::provider_binding::{
    models_and_first, needs_model, OnlyProvider, ResolvedBinding, LAUNCH_PROVIDER_VAR,
    PLACEHOLDER_KEY,
};
use crate::agents::home_view;
use crate::agents::resolver::{
    self, Availability, CodexModels, CodexProvider, InstancePlan, InstanceRows, LaunchCommand,
    LaunchEnv, LaunchEnvironment, RootDirError, CODEX_PROVIDER_KEY_VAR, CODEX_SQLITE_HOME_VAR,
};
use crate::db::service::agent_instance_service;
use crate::driver::AuthProbe;
use crate::models::model_provider::host_of;
use crate::moves::CodexRoute;
use crate::sources::own::{self, FilesAuthProbe};
use crate::usage_limits::model::NotApplicable;
use crate::usage_limits::ownership::BindingView;
use crate::usage_limits::service::{account_of, Discovered, LaunchAccount};
use crate::usage_limits::sources;

/// Primary env var keys for each agent type: (api_base_url, api_key, model).
/// Shared by the launch env (a model provider's address and key, the generic
/// local-config mapping) and config patching.
///
/// Deliberately keyed on the built-in type and NOT family-resolved: the
/// generic local-config mapping never reaches a custom agent, which has no
/// `agent_local_config_path`, and neither does a model provider
/// (`acp::provider_binding`).
pub(crate) fn agent_env_keys(agent_type: AgentType) -> (&'static str, &'static str, &'static str) {
    match agent_type {
        AgentType::ClaudeCode => (
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_MODEL",
        ),
        AgentType::Gemini => ("GOOGLE_GEMINI_BASE_URL", "GEMINI_API_KEY", "GEMINI_MODEL"),
        // Kimi Code does NOT read shell KIMI_API_KEY/OPENAI_API_KEY; the only
        // non-interactive credential path is the `KIMI_MODEL_*` family, which
        // also takes priority over `~/.kimi-code/config.toml`.
        AgentType::KimiCode => ("KIMI_MODEL_BASE_URL", "KIMI_MODEL_API_KEY", "KIMI_MODEL_NAME"),
        // Grok's non-interactive credential is `XAI_API_KEY`. Model + endpoint
        // also have working env overrides (verified against the 0.2.94 binary):
        // `GROK_DEFAULT_MODEL` selects the default model and `GROK_XAI_API_BASE_URL`
        // overrides the API base URL (both win over ~/.grok/config.toml). Note:
        // `XAI_MODEL` is NOT read by Grok — the earlier placeholder was inert.
        AgentType::Grok => ("GROK_XAI_API_BASE_URL", "XAI_API_KEY", "GROK_DEFAULT_MODEL"),
        // Cursor's non-interactive credential is `CURSOR_API_KEY` (an
        // alternative to `cursor-agent login`); `CURSOR_API_BASE_URL` is the
        // endpoint override (both verified against the 2026.07.16 CLI bundle).
        // The CLI reads NO model env var — `CURSOR_MODEL` is an inert
        // placeholder so the generic cascade never lands on OPENAI_* keys;
        // model selection flows through the Cursor panel / ACP instead.
        AgentType::Cursor => ("CURSOR_API_BASE_URL", "CURSOR_API_KEY", "CURSOR_MODEL"),
        // The real endpoint knob is `DEEPSEEK_BASE_URL`, read by the
        // `llm-deepseek` adapter through the launch-environment snapshot —
        // which, when the host installs none (deepseek-acp does not), falls
        // back to `process.env`, so codeg's launch env reaches it. It resolves
        // per request (`config.baseURL ?? env ?? <default>`), NOT at load. The
        // default and the protocol moved in deepseek-acp 0.10.0: through 0.9.0
        // OpenAI Chat Completions at `https://api.deepseek.com`, since then
        // DeepSeek's Anthropic-compatible Messages API (`<base>/v1/messages`)
        // at `https://api.deepseek.com/anthropic`, so a bound endpoint must
        // serve the latter. `DEEPSEEK_ACP_PROVIDER` is a different thing entirely —
        // the provider ROUTE id (`deepseek-official`), a registry key rather
        // than a URL — so it must not ride the base-url slot, or binding a
        // model provider would write an endpoint into the route selector and
        // break every request. All three keep the generic cascade off the
        // OPENAI_* keys.
        AgentType::DeepSeek => (
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_ACP_MODEL",
        ),
        // Qoder's non-interactive credential is `QODER_PERSONAL_ACCESS_TOKEN`
        // — "设置后自动使用 PAT 认证" in the 1.1.23 package's own README, and the
        // only way to authenticate a headless/server/Docker install, where the
        // `qoder login` browser flow cannot run. (An interactive login still
        // outranks it; the credential itself lives in the machine key store.)
        // `QODER_MODEL` is real too — the README lists it as the env twin of
        // `-m/--model`. There is NO endpoint override, so the base-url slot
        // stays an inert `QODER_BASE_URL` placeholder for the same reason
        // `CURSOR_MODEL` above is one: it keeps the generic cascade off the
        // OPENAI_* keys. `QODER_API_KEY` was never a thing Qoder reads.
        AgentType::Qoder => (
            "QODER_BASE_URL",
            "QODER_PERSONAL_ACCESS_TOKEN",
            "QODER_MODEL",
        ),
        // The url and key slots are a model provider's: `agy acp` sends
        // every model call — the `/v1beta/models` list and `streamGenerateContent`
        // — to `AGY_LLM_GATEWAY_URL` with `AGY_LLM_GATEWAY_API_KEY` as a Bearer
        // token once the URL is set, ahead of a Google sign-in and with none at
        // all (verified against 1.5.20; `acp::connection::antigravity_gateway_bound`
        // keeps the Google credentials away from such a launch). The Google
        // credentials themselves are the panel's, written per auth method.
        // `AGY_ACP_DEFAULT_MODEL` is the env the server's `get_default_model_id`
        // consults before falling back to `gemini-3.8-flash-high` (for an
        // Agent Platform session `gemini-4-argon-high` from 1.4.1,
        // `gemini-4-carbon-medium` from 1.5.0).
        AgentType::Antigravity => (
            "AGY_LLM_GATEWAY_URL",
            "AGY_LLM_GATEWAY_API_KEY",
            "AGY_ACP_DEFAULT_MODEL",
        ),
        // `CLINE_API_KEY` is not just a convenience: it is one of only two ways
        // past cline's ACP auth gate (`isSessionReady`), and the only one a BYO
        // provider can take — see [`apply_cline_launch_env`]. `CLINE_MODEL`
        // is the CLI's own model env twin. There is NO endpoint override:
        // `CLINE_API_BASE_URL` is cline's ACCOUNT service URL, not the LLM's, so
        // routing a base URL there would break the account API while still
        // sending inference to the wrong host. The base-url slot is therefore an
        // inert `CLINE_BASE_URL` placeholder (verified unread by the 3.0.62
        // binary), for the same reason `CURSOR_MODEL`/`QODER_BASE_URL` are: it
        // keeps the generic cascade off the `OPENAI_*` keys. The LLM endpoint
        // travels in `providers.json` instead (`persist_cline_local_config`).
        AgentType::Cline => ("CLINE_BASE_URL", "CLINE_API_KEY", "CLINE_MODEL"),
        // Kiro's non-interactive credential is `KIRO_API_KEY` — the one the
        // CLI's headless mode documents, and the only sign-in a server/Docker
        // install without a browser can use. There is no endpoint or model
        // env: the model is chosen per session over ACP (`session/new`
        // answers with `models`). The two placeholders keep the generic
        // cascade off the OPENAI_* keys, like `QODER_BASE_URL` above.
        AgentType::Kiro => ("KIRO_BASE_URL", "KIRO_API_KEY", "KIRO_MODEL"),
        // TRAE CLI's non-interactive sign-in is its personal access token,
        // which the handshake exchanges through the `trae-tob-pat` auth method
        // (see `acp::trae`), and `TRAECLI_HOST` is the API base URL of an
        // enterprise's own deployment — both straight from TRAE's docs. The
        // model is chosen per session over ACP, so the model slot is an inert
        // `TRAE_MODEL` placeholder that keeps the generic cascade off the
        // OPENAI_* keys, like `KIRO_MODEL` above.
        AgentType::Trae => (
            crate::acp::trae::TRAE_HOST_ENV,
            crate::acp::trae::TRAE_PAT_ENV,
            "TRAE_MODEL",
        ),
        // Command Code's non-interactive sign-in is the API key it reads from
        // `COMMAND_CODE_API_KEY` ahead of its stored login (see
        // `acp::command_code`). It talks only to its own service — models from
        // other providers are declared in its `providers.json`, not in env —
        // and the model is chosen per session over ACP, so the endpoint and
        // model slots are inert placeholders that keep the generic cascade off
        // the OPENAI_* keys, like `KIRO_BASE_URL` / `KIRO_MODEL` above.
        AgentType::CommandCode => (
            "COMMAND_CODE_BASE_URL",
            crate::acp::command_code::COMMAND_CODE_API_KEY_ENV,
            "COMMAND_CODE_MODEL",
        ),
        // Copilot signs in to GitHub, or runs on the one provider its
        // `COPILOT_PROVIDER_*` variables describe
        // (`acp::dialect::copilot::run_on_provider`).
        AgentType::Copilot => (
            "COPILOT_PROVIDER_BASE_URL",
            "COPILOT_PROVIDER_API_KEY",
            "COPILOT_MODEL",
        ),
        _ => ("OPENAI_BASE_URL", "OPENAI_API_KEY", "OPENAI_MODEL"),
    }
}

/// Launch-env keys that let a BYO provider past cline's ACP auth gate.
///
/// THE BUG THIS FIXES. cline 3.x refuses `session/new` with
/// `Authentication required: Call authenticate before starting a session`
/// unless one of two things holds:
///
///   1. `process.env.CLINE_API_KEY` is non-empty, or
///   2. `tryRestoreAuth()` finds credentials for one of exactly THREE auth
///      methods — `cline`, `cline-pass`, `openai-codex` (the `authMethods` the
///      agent advertises at `initialize`).
///
/// Every BYO provider — anthropic, openai-native, openai-compatible, deepseek,
/// … — fails (2) no matter how completely it is configured, because
/// `tryRestoreAuth` never looks at it. So configuring a provider and nothing
/// else produced a session that could never start, whichever provider was
/// picked. Route (1) is the only door, and it needs company: with
/// `CLINE_API_KEY` alone the gate opens but `newSession` resolves the provider
/// as `process.env.CLINE_PROVIDER ?? authResult?.providerId ?? "cline"` — and
/// `authResult` is still unset precisely because the key short-circuited the
/// gate — so the turn would run against Cline's own billing instead of the
/// user's endpoint. Hence provider + key together; `CLINE_MODEL` then picks the
/// session's default model out of that provider's catalogue.
///
/// Does nothing when codeg has no usable credential for the agent, which leaves
/// `tryRestoreAuth` free to find a `cline auth` login — a user signed in to
/// Cline's own service must not be forced onto a half-filled BYO panel.
///
/// `CLINE_API_KEY` / `CLINE_MODEL` normally arrive from the generic trio in
/// [`build_runtime_env_from_setting`] (see [`agent_env_keys`]); this only fills
/// what is still missing, so an explicit `env_json` row keeps winning.
pub(super) fn apply_cline_launch_env(config_json: Option<&str>, merged: &mut BTreeMap<String, String>) {
    let Some(config) = config_json.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    else {
        return;
    };
    let provider = normalize_cline_provider_id(
        config
            .get("apiProvider")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
    );

    // A sign-in provider must be left to `tryRestoreAuth`, and either half of
    // the pair in the way breaks it:
    //
    //   * a non-empty `CLINE_API_KEY` SHORT-CIRCUITS the gate without
    //     populating `authResult`, so `newSession` resolves
    //     `CLINE_PROVIDER ?? authResult?.providerId ?? "cline"` and a ClinePass
    //     or ChatGPT account silently runs as plain Cline billing;
    //   * a stale `CLINE_PROVIDER` — an `env_json` row, or one exported in the
    //     shell codeg was launched from — overrides the account entirely and
    //     freezes a selector these three are entitled to use.
    //
    // Both are cleared by writing an EMPTY value, which the spawn layer turns
    // into `env_remove` (see the codeg convention in `acp::agent_process`) — so
    // this strips an inherited value rather than merely declining to add one.
    // Removal, not `""`, is what the agent needs: `??` does not fall through on
    // an empty string, so an actually-empty `CLINE_PROVIDER` would become the
    // provider id. Mirrors Cursor/Grok subscription mode.
    //
    // Applied again once the login shell's variables are laid under
    // (`runtime_env_of`), which may hold a key as well.
    if cline_provider_is_agent_managed(&provider) {
        merged.insert("CLINE_API_KEY".to_string(), String::new());
        merged.insert("CLINE_PROVIDER".to_string(), String::new());
        return;
    }

    if !merged.contains_key("CLINE_API_KEY") {
        // Local providers authenticate with no key at all, but the gate only
        // tests `CLINE_API_KEY` for emptiness — it never validates it, and
        // `buildConfig` hands it to a local endpoint that ignores it. A
        // placeholder is what makes ollama/LM Studio reachable over ACP.
        if !cline_provider_is_keyless(&provider) {
            return;
        }
        merged.insert("CLINE_API_KEY".to_string(), "local".to_string());
    }

    merged
        .entry("CLINE_PROVIDER".to_string())
        .or_insert(provider);
}

pub fn build_runtime_env_from_setting(
    agent_type: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
    local_config_json: Option<&str>,
) -> BTreeMap<String, String> {
    let mut merged = setting_env_overlay(setting);

    let Some(raw_config_json) = local_config_json else {
        return merged;
    };
    // OpenCode 与 Antigravity 的本地配置均为各自 CLI 的原生配置文件，而非 codeg
    // 的通用 `AgentRuntimeConfig` 结构；跳过通用映射以避免把 CLI 自身的顶层字段
    // （如 `model`）误导出为启动环境变量。
    if matches!(agent_type, AgentType::OpenCode | AgentType::Antigravity) {
        return merged;
    }
    let Ok(config) = serde_json::from_str::<AgentRuntimeConfig>(raw_config_json) else {
        return merged;
    };

    for (key, value) in config.env {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        merged.insert(key, trimmed.to_string());
    }

    // MiniMax Code uses its existing native login/provider configuration.
    // Explicit env overrides remain available, but generic provider fields
    // must not synthesize OPENAI_* or invented MiniMax variables. GitHub
    // Copilot signs in on its own, too: it runs on a provider for a source of
    // that provider alone.
    if matches!(agent_type, AgentType::MiniMaxCode | AgentType::Copilot) {
        return merged;
    }

    let (api_base_url_key, api_key_key, model_key) = agent_env_keys(agent_type);
    if let Some(value) = trim_non_empty(config.api_base_url) {
        merged.insert(api_base_url_key.to_string(), value);
    }
    if let Some(value) = trim_non_empty(config.api_key) {
        merged.insert(api_key_key.to_string(), value);
    }
    if agent_type != AgentType::ClaudeCode {
        if let Some(value) = trim_non_empty(config.model) {
            merged.insert(model_key.to_string(), value);
        }
    }

    // Cline needs one key the generic trio has no slot for — the provider id —
    // and without it the launch env cannot clear the agent's auth gate.
    if agent_type == AgentType::Cline {
        apply_cline_launch_env(Some(raw_config_json), &mut merged);
    }

    merged
}

/// What a `provider` source adds to its launch: the provider's address, its key
/// and the models set for it, over the source's own env (`own_env`).
///
/// Codex takes its provider on argv (`resolver::route_codex_launch`), OpenCode,
/// Pi, Kimi Code, Cline, Grok, GitHub Copilot and ZCode in a way of their own
/// (`limit_to_one_provider`).
fn apply_model_provider_env(
    agent_type: AgentType,
    binding: &ResolvedBinding,
    default_model: Option<&str>,
    own_env: &BTreeMap<String, String>,
    runtime_env: &mut BTreeMap<String, String>,
) {
    if matches!(
        agent_type,
        AgentType::Codex
            | AgentType::OpenCode
            | AgentType::Pi
            | AgentType::KimiCode
            | AgentType::Cline
            | AgentType::Grok
            | AgentType::Copilot
            | AgentType::ZCode
    ) {
        return;
    }
    let (url_key, key_key, _) = agent_env_keys(agent_type);
    runtime_env.insert(url_key.to_string(), binding.base_url.clone());
    if agent_type == AgentType::ClaudeCode {
        let (used, other) = claude_key_vars(&binding.base_url, own_env);
        runtime_env.insert(used.to_string(), binding.api_key.clone());
        runtime_env.insert(other.to_string(), String::new());
    } else {
        runtime_env.insert(key_key.to_string(), binding.api_key.clone());
    }
    for (name, model) in super::settings::parse_provider_model(agent_type, binding.model.as_deref())
    {
        if let Some(model) = model {
            runtime_env.insert(name, model);
        }
    }
    if agent_type == AgentType::Antigravity {
        use crate::acp::antigravity_gateway as gateway;
        // The format is the source's, whatever the raw env says.
        runtime_env.insert(
            gateway::GATEWAY_WIRE_PROTOCOL_ENV.to_string(),
            gateway::wire_protocol(binding.protocol).to_string(),
        );
        // Declared reasoning levels: the whole list, as level variants. With
        // none declared the gateway's own list (or one the raw env names)
        // stands. The CLI starts on the first one listed.
        let mut models = gateway::parse(binding.model.as_deref());
        if let Some(model) = default_model {
            models.default = Some(model.to_owned());
        }
        if let Some(models) = gateway::gateway_models(&models) {
            runtime_env.insert(gateway::GATEWAY_MODELS_ENV.to_string(), models);
        }
    }
}

/// The variable a provider's key goes to Claude Code in, and the one that must
/// stay empty: with both set it sends both. `ANTHROPIC_API_KEY` goes out as
/// `x-api-key`, which is what Anthropic's own service takes a key in;
/// `ANTHROPIC_AUTH_TOKEN` as a bearer token, which nearly every other service
/// takes. A service that wants the first says so by an empty second in the
/// source's own env.
pub(crate) fn claude_key_vars(
    base_url: &str,
    own_env: &BTreeMap<String, String>,
) -> (&'static str, &'static str) {
    const API_KEY: &str = "ANTHROPIC_API_KEY";
    const AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
    let anthropic = host_of(base_url).as_deref() == Some("api.anthropic.com");
    let asked = own_env
        .get(AUTH_TOKEN)
        .is_some_and(|value| value.trim().is_empty());
    if anthropic || asked {
        (API_KEY, AUTH_TOKEN)
    } else {
        (AUTH_TOKEN, API_KEY)
    }
}

/// The variable `agent_type` reads the model of a new session from; `None` for
/// one that has none (its model is chosen in the session), and for one that
/// takes it in another way (Codex on argv, OpenCode, Pi, Kimi Code, GitHub
/// Copilot and ZCode with the provider; Kimi Code's is part of a set that
/// replaces its login).
fn default_model_var(agent_type: AgentType) -> Option<&'static str> {
    matches!(
        agent_type,
        AgentType::ClaudeCode
            | AgentType::Gemini
            | AgentType::Antigravity
            | AgentType::DeepSeek
            | AgentType::Grok
            | AgentType::Qoder
            | AgentType::Cline
    )
    .then(|| agent_env_keys(agent_type).2)
}

/// Limit an OpenCode, Pi or ZCode launch to the one provider its source is, and
/// have a Kimi Code, Cline, Grok or GitHub Copilot launch run on it.
fn limit_to_one_provider(
    plan: &InstancePlan,
    bound: Option<&ResolvedBinding>,
    data_dir: &Path,
    runtime_env: &mut BTreeMap<String, String>,
) {
    let only = match (bound, plan.native_provider.as_deref()) {
        (Some(binding), _) => OnlyProvider::Model(binding),
        (None, Some(id)) => OnlyProvider::BuiltIn(id),
        (None, None) => return,
    };
    let default_model = plan.default_model.as_deref();
    match plan.instance.kind() {
        AgentType::OpenCode => {
            crate::acp::opencode_source::limit_env(runtime_env, only, default_model)
        }
        AgentType::Pi => crate::drivers::pi::source::limit_env(runtime_env, only, default_model),
        AgentType::ZCode => {
            crate::drivers::zcode::account::limit_env(runtime_env, only, default_model)
        }
        AgentType::KimiCode => {
            if let OnlyProvider::Model(binding) = only {
                kimi_code::run_on_provider(runtime_env, binding, default_model);
            }
        }
        AgentType::Cline => {
            if let OnlyProvider::Model(binding) = only {
                let folder = resolver::managed_home_dir(data_dir, &plan.instance);
                cline_source::run_on_provider(runtime_env, binding, default_model, &folder);
            }
        }
        AgentType::Grok => {
            if let OnlyProvider::Model(binding) = only {
                grok::provider::run_on_provider(runtime_env, binding, default_model);
            }
        }
        AgentType::Copilot => {
            if let OnlyProvider::Model(binding) = only {
                copilot::run_on_provider(runtime_env, binding, default_model);
            }
        }
        _ => {}
    }
}

/// The `/model` picker ids codeg adds to a Claude launch
/// ([`crate::acp::claude_model_picker`]): the source's provider's, or the ones
/// kept for Claude Code's own settings, and only for a launch with an address
/// of its own (`ANTHROPIC_BASE_URL`): Anthropic's own API would refuse them.
/// Whatever the per-agent env put under the launch key is dropped first, so
/// the stored ids are the only source.
pub(super) async fn apply_claude_model_picker_env(
    source_type: SourceType,
    bound: Option<&ResolvedBinding>,
    runtime_env: &mut BTreeMap<String, String>,
    conn: &sea_orm::DatabaseConnection,
) {
    use crate::acp::claude_model_picker as picker;
    runtime_env.remove(picker::LAUNCH_KEY);
    if runtime_env
        .get("ANTHROPIC_BASE_URL")
        .is_none_or(|url| url.trim().is_empty())
    {
        return;
    }
    let ids = match (source_type, bound) {
        (_, Some(binding)) => picker::provider_ids(binding.model.as_deref()),
        (SourceType::Own, None) => {
            crate::db::service::app_metadata_service::get_value(conn, picker::METADATA_KEY)
                .await
                .ok()
                .flatten()
                .map(|raw| picker::decode(&raw))
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    if let Some(encoded) = picker::encode(&ids) {
        runtime_env.insert(picker::LAUNCH_KEY.to_string(), encoded);
    }
}

/// Resolve the full runtime env every ACP spawn should receive — settings
/// override, model provider credentials, git credential helper, OpenClaw
/// reset flag. Returns `AcpError::protocol("...disabled in settings")` when
/// the user has disabled the agent.
///
/// This is the **single source of truth** for "what env does an agent
/// process see". Three call sites depend on it:
///
///   1. `acp_connect` — the user-initiated session entry point.
///   2. `ConnectionManagerSpawner::spawn` — used by the delegation broker
///      to spawn subagents. Before this helper existed, delegation passed
///      `BTreeMap::new()`, silently bypassing settings/credentials and
///      letting disabled agents still be invoked through delegation.
///   3. `probe_agent_options` — the live settings-page probe. Must match
///      delegation's env exactly so what the user sees in the panel is
///      what `delegate_to_agent` will actually receive.
///
/// Diverging any of these from the others reintroduces the
/// "[UI shows options] != [delegation gets options]" inconsistency that
/// the multi-agent settings panel was designed to prevent.
#[codeg_macros::boxed_async]
pub async fn build_session_runtime_env(
    db: &AppDatabase,
    agent_type: AgentType,
    session_id: Option<&str>,
    data_dir: &Path,
) -> Result<BTreeMap<String, String>, AcpError> {
    build_runtime_env_for_agent(db, agent_type, session_id, data_dir, false).await
}

/// Settings may inspect Pi's local model catalog while the agent is disabled.
/// Reuse the exact launch environment, bypassing only the connection permission
/// gate; this path starts no ACP session and sends no prompt.
///
/// The env of the agent's own settings as [`resolve_launch_for_instance`]
/// resolves it, in the spawn layer's single-map form (an empty value removes
/// the variable).
pub async fn build_runtime_env_for_agent(
    db: &AppDatabase,
    agent_type: AgentType,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
) -> Result<BTreeMap<String, String>, AcpError> {
    let instance = AgentInstanceId::default_for(agent_type);
    let resolved = resolve_instance_env(
        db,
        &instance,
        session_id,
        data_dir,
        allow_disabled,
        &ProcessEnvironment,
    )
    .await?;
    Ok(resolved.launch_env.to_runtime_env())
}

/// How `instance`'s CLI runs (`agents::resolver`): `command` with the source's
/// own arguments after it, the env set and removed for it, its directories,
/// whose account it draws on and the model provider it runs on. Every spawn of
/// an agent CLI goes through this, and sign-in, usage reads, the settings page
/// and option probes read the same value. A disabled agent, one whose settings
/// are not converted yet, a source that is turned off or deleted, and one whose
/// provider's key is missing are refused unless `allow_disabled` (a read that
/// starts no session).
#[codeg_macros::boxed_async]
pub async fn resolve_launch_for_instance(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    command: LaunchCommand,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
) -> Result<ResolvedLaunch, AcpError> {
    #[cfg(test)]
    let _ = RESOLUTIONS.try_with(|count| count.set(count.get() + 1));
    resolve_launch_with(
        db,
        instance,
        command,
        session_id,
        data_dir,
        allow_disabled,
        &ProcessEnvironment,
    )
    .await
}

#[cfg(test)]
tokio::task_local! {
    static RESOLUTIONS: std::cell::Cell<usize>;
}

/// What `work` comes to, and how often it resolved a launch
/// ([`resolve_launch_for_instance`]).
#[cfg(test)]
pub(crate) async fn count_resolutions<T>(work: impl std::future::Future<Output = T>) -> (T, usize) {
    let counted = async { (work.await, RESOLUTIONS.with(std::cell::Cell::get)) };
    RESOLUTIONS.scope(std::cell::Cell::new(0), counted).await
}

/// [`resolve_launch_for_instance`] with what the resolver reads from outside
/// handed in.
pub(super) async fn resolve_launch_with(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    command: LaunchCommand,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
    environment: &dyn LaunchEnvironment,
) -> Result<ResolvedLaunch, AcpError> {
    let InstanceEnv {
        plan,
        launch_env,
        bound,
    } = resolve_instance_env(
        db,
        instance,
        session_id,
        data_dir,
        allow_disabled,
        environment,
    )
    .await?;
    let view = bound.as_ref().map(|bound| &bound.view);
    let credential_binding = credential_binding(&plan, &launch_env, view).await;
    let provider = match bound {
        Some(Bound { binding, .. }) => Some(ProviderBinding {
            provider: binding.id,
            base_url: Some(binding.base_url),
        }),
        None => plan.native_provider.clone().map(|provider| ProviderBinding {
            provider,
            base_url: None,
        }),
    };
    Ok(resolver::assemble(
        &plan,
        command,
        launch_env,
        environment,
        credential_binding,
        provider,
    ))
}

/// The launch an agent connection of `instance` starts with: its kind's
/// command ([`spawn_command`]) resolved for `instance`
/// ([`resolve_launch_for_instance`]), refused when the agent or the source is
/// turned off. What every caller of `ConnectionManager::spawn_agent` and its
/// siblings hands the manager; `session_id` is the session it resumes. What
/// the launch runs in is made here: a shared Codex home, a view of the
/// agent's folder, the files of a Cline source.
///
/// A kind a native driver hosts runs its CLI itself: the copy the kind's
/// binary settings choose (`drivers::runtime`), with only the source's own
/// arguments.
#[codeg_macros::boxed_async]
pub async fn resolve_for_spawn(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    session_id: Option<&str>,
    data_dir: &Path,
) -> Result<ResolvedLaunch, AcpError> {
    if let Some(clis) = crate::drivers::runtime::for_kind(instance.kind()) {
        // The source first: one that is turned off says so, whether or not
        // its CLI is there.
        let mut launch = resolve_for_spawn_with(
            db,
            instance,
            LaunchCommand::default(),
            session_id,
            data_dir,
            &ProcessEnvironment,
        )
        .await?;
        launch.program = clis.locate(instance).await?.program;
        make_home(db, &launch, data_dir).await?;
        return Ok(launch);
    }
    resolve_for_spawn_with(
        db,
        instance,
        spawn_command(instance.kind()),
        session_id,
        data_dir,
        &ProcessEnvironment,
    )
    .await
}

/// Make the folder `launch` runs in, when it isn't there yet: for a login
/// being added, or an agent that never ran here. Codex refuses to start with a
/// `CODEX_HOME` that is missing, and its app-server is started in it. A home
/// that shares another's history is laid out first, so nothing is written
/// where a link belongs.
pub(crate) async fn make_home(
    db: &AppDatabase,
    launch: &ResolvedLaunch,
    data_dir: &Path,
) -> Result<(), AcpError> {
    lay_out_shared_home(db, &launch.instance, data_dir).await?;
    let home = root_of(launch.instance.kind(), 0, &launch.home);
    let Some(home) = home.filter(|home| home.is_absolute()) else {
        return Ok(());
    };
    tokio::fs::create_dir_all(home).await.map_err(|e| {
        AcpError::protocol(format!(
            "the folder of {} can't be made: {}: {e}",
            launch.instance,
            home.display()
        ))
    })
}

/// Lay out `instance`'s home over the one it shares history with
/// (`agents::shadow_home`), when it has such a home. Refused while an entry
/// is in conflict: a session started over it would write its history to the
/// wrong home. Readiness offers the repair.
async fn lay_out_shared_home(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    data_dir: &Path,
) -> Result<(), AcpError> {
    use crate::commands::sources::{shadow_layout_of, shadow_pair};

    if instance.is_default() {
        return Ok(());
    }
    let Some(layout) = shadow_layout_of(instance.kind()) else {
        return Ok(());
    };
    let pair = shadow_pair(db, data_dir, instance)
        .await
        .map_err(|e| AcpError::protocol(e.message))?;
    let Some((shadow, base, _)) = pair else {
        return Ok(());
    };
    let report = tokio::task::spawn_blocking(move || {
        crate::agents::shadow_home::ensure_layout(&shadow, &base, layout)
    })
    .await
    .map_err(|e| AcpError::protocol(e.to_string()))?
    .map_err(|e| AcpError::protocol(e.to_string()))?;
    match report.conflicts.first() {
        None => Ok(()),
        Some(conflict) => Err(AcpError::protocol(format!(
            "the shared folder of {instance} is broken: {} is in the way. Repair it in Agent \
             Settings.",
            conflict.path.display()
        ))),
    }
}

/// Lay out the view of its agent's folder `launch` runs in, when it runs in
/// one (`agents::home_view`). Without it the launch's key could go elsewhere,
/// so nothing starts when it can't be made.
async fn make_home_view(launch: &ResolvedLaunch) -> Result<(), AcpError> {
    let Some(view) = launch.env_set.get(home_view::LAUNCH_KEY) else {
        return Ok(());
    };
    let kind = launch.instance.kind();
    let folder = root_of(kind, 0, &launch.home).cloned().ok_or_else(|| {
        AcpError::protocol(format!(
            "cannot locate the directory of {} from its environment",
            launch.instance
        ))
    })?;
    let (view, env) = (PathBuf::from(view), launch.env_set.clone());
    tokio::task::spawn_blocking(move || home_view::make(kind, &folder, &view, &env))
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?
        .map_err(|e| {
            AcpError::protocol(match e {
                home_view::ViewError::Organization { .. } => e.to_string(),
                e => format!(
                    "{} can't start beside what is set up in {kind}'s own folder: {e}",
                    launch.instance
                ),
            })
        })
}

/// The directory of root `root` of `kind` among `homes`, as
/// `resolver::home_dirs` keys them.
fn root_of(kind: AgentType, root: usize, homes: &BTreeMap<String, PathBuf>) -> Option<&PathBuf> {
    let vars = crate::agents::catalog::record(kind)?.home_vars.get(root)?;
    homes.get(vars.first()?)
}

/// [`resolve_for_spawn`] with the command and what the resolver reads from
/// outside handed in.
pub(super) async fn resolve_for_spawn_with(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    command: LaunchCommand,
    session_id: Option<&str>,
    data_dir: &Path,
    environment: &dyn LaunchEnvironment,
) -> Result<ResolvedLaunch, AcpError> {
    let launch = resolve_launch_with(
        db,
        instance,
        command,
        session_id,
        data_dir,
        false,
        environment,
    )
    .await?;
    check_own_login(&launch).await?;
    make_home_view(&launch).await?;
    write_cline_files(&launch, data_dir).await?;
    Ok(launch)
}

/// Without a login in its folder GitHub Copilot goes on with the account of
/// `gh`. An added login is for another account, so nothing starts on it until
/// it is signed in to.
async fn check_own_login(launch: &ResolvedLaunch) -> Result<(), AcpError> {
    if launch.instance.kind() != AgentType::Copilot
        || FilesAuthProbe.probe(launch).await.state != AuthState::SignedOut
    {
        return Ok(());
    }
    Err(AcpError::agent_auth_required(format!(
        "{} is not signed in",
        launch.instance
    )))
}

/// Write the files a Cline launch on a model provider reads
/// (`acp::cline_source`). Without them it has no such provider, so nothing
/// starts when they can't be written.
async fn write_cline_files(launch: &ResolvedLaunch, data_dir: &Path) -> Result<(), AcpError> {
    if !launch.env_set.contains_key(cline_source::FILES_VAR) {
        return Ok(());
    }
    let env = launch.env_set.clone();
    let folder = resolver::managed_home_dir(data_dir, &launch.instance);
    tokio::task::spawn_blocking(move || cline_source::write_files(&env, &folder))
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?
        .map_err(|e| {
            AcpError::protocol(format!(
                "the settings {} runs on can't be written: {e}",
                launch.instance
            ))
        })
}

/// The command a connection of `kind` launches, as the connection launch
/// takes it from the registry (`acp::connection`'s `build_agent`): the
/// recipe's command, by the name it is resolved under (Qoder's
/// `qodercli` outside Windows), and the recipe's arguments. Where the command
/// lives (PATH, the binary cache, the vendor's directories) is the launch's
/// to find when it starts; nothing is looked up here. Empty for an
/// extension's agent, whose command comes from its declaration.
pub(super) fn spawn_command(kind: AgentType) -> LaunchCommand {
    if kind.is_extension_agent() {
        return LaunchCommand::default();
    }
    let (program, args) = match registry::get_agent_meta(kind).distribution {
        registry::AgentDistribution::Npx { cmd, args, .. } => (npx_command_name(kind, cmd), args),
        registry::AgentDistribution::Binary { cmd, args, .. }
        | registry::AgentDistribution::Uvx { cmd, args, .. }
        | registry::AgentDistribution::System { cmd, args, .. } => (cmd, args),
        registry::AgentDistribution::Native { cmd } => (cmd, &[][..]),
    };
    LaunchCommand {
        program: PathBuf::from(program),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    }
}

/// A source resolved up to its environment: its plan (the arguments it adds
/// included), its launch env and the model provider it runs on.
struct InstanceEnv {
    plan: InstancePlan,
    launch_env: LaunchEnv,
    bound: Option<Bound>,
}

/// The model provider of a `provider` source.
struct Bound {
    binding: ResolvedBinding,
    /// As the usage reader sees it: with the key the provider really has, so
    /// nothing is asked with a stand-in.
    view: BindingView,
}

/// Where `instance` keeps its sessions: the folders its launch would name,
/// whether or not it may launch (turned off; deleted, its folder left behind;
/// its model provider gone). `None`: it names none its history can be read
/// from.
pub(crate) async fn resolve_history_store(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    data_dir: &Path,
) -> Result<Option<SegmentStore>, AcpError> {
    let environment = &ProcessEnvironment;
    let plan = plan_of(db, instance, data_dir, environment).await?;
    // Where the sessions are, no key says.
    let exported = BTreeMap::new();
    let runtime_env = runtime_env_of(db, &plan, None, None, data_dir, exported, environment).await;
    let LaunchEnv {
        env_set,
        env_remove,
    } = resolver::split_env(&plan, runtime_env, environment);
    let kind = instance.kind();
    let runtime_env = resolver::runtime_env(&env_set, &env_remove);
    let home = resolver::home_dirs(kind, &runtime_env, environment);
    Ok(SegmentStore::from_home(kind, &home, &env_set, &env_remove))
}

/// `instance` overlaid on its kind (`resolver::plan`).
async fn plan_of(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    data_dir: &Path,
    environment: &dyn LaunchEnvironment,
) -> Result<InstancePlan, AcpError> {
    let kind = instance.kind();
    let kind_row = agent_setting_service::get_by_agent_type(&db.conn, kind)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let added = agent_instance_service::added_rows(&db.conn, Some(kind), true)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    // The variables a provider's address and key go in: a source takes them
    // from its own env or its provider, never from its kind's env or from
    // Codeg's. The model variable is a provider source's as well: what the
    // kind has there is another service's name. A custom agent's env is its
    // owner's recipe.
    let (url_key, key_key, model_key) = agent_env_keys(kind);
    let all = [url_key, key_key, model_key];
    let on_provider = added
        .iter()
        .find(|row| row.id == instance.to_string())
        .is_some_and(|row| agent_instance_service::source_type_of(row) == SourceType::Provider);
    let slots = match (kind.is_custom(), on_provider) {
        (true, _) => &all[..0],
        (false, true) => &all[..],
        (false, false) => &all[..2],
    };
    resolver::plan(
        instance,
        InstanceRows {
            kind_row: kind_row.as_ref(),
            added: &added,
        },
        data_dir,
        slots,
        environment,
    )
    .map_err(|e| AcpError::protocol(e.to_string()))
}

/// The plan, what it runs on, the env funnel over both split into what the
/// child gets set and removed, and what the kinds that share a folder with a
/// terminal need on top: Codex's route on argv, a view of the folder.
async fn resolve_instance_env(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
    environment: &dyn LaunchEnvironment,
) -> Result<InstanceEnv, AcpError> {
    let mut plan = plan_of(db, instance, data_dir, environment).await?;
    if !allow_disabled {
        if let Some(refusal) = unavailable(&plan) {
            return Err(refusal);
        }
    }
    let bound = bound_provider(db, &plan, allow_disabled).await?;
    let binding = bound.as_ref().map(|bound| &bound.binding);
    let exported = if resolver::keeps_routing(plan.source_type) {
        shell_exports(instance.kind(), environment)
    } else {
        BTreeMap::new()
    };
    let runtime_env = runtime_env_of(
        db,
        &plan,
        binding,
        session_id,
        data_dir,
        exported,
        environment,
    )
    .await;
    let mut launch_env = resolver::split_env(&plan, runtime_env, environment);
    if plan.source_type == SourceType::Own && instance.kind() == AgentType::Codex {
        if let Some(thread) = session_id {
            route_own_codex(&mut plan, &launch_env, thread, environment).await;
        }
    } else if instance.kind() == AgentType::Codex {
        route_codex(
            db,
            &mut plan,
            &mut launch_env,
            binding,
            session_id,
            data_dir,
            allow_disabled,
            environment,
        )
        .await;
    }
    plan_home_view(&plan, &mut launch_env, data_dir, environment);
    Ok(InstanceEnv {
        plan,
        launch_env,
        bound,
    })
}

/// Put what a Codex source runs on, and its models, on argv
/// (`resolver::route_codex_launch`). Only a launch has its model list built;
/// a read (`reads_only`) takes the one that is there.
#[allow(clippy::too_many_arguments)]
async fn route_codex(
    db: &AppDatabase,
    plan: &mut InstancePlan,
    launch_env: &mut LaunchEnv,
    binding: Option<&ResolvedBinding>,
    session_id: Option<&str>,
    data_dir: &Path,
    reads_only: bool,
    environment: &dyn LaunchEnvironment,
) {
    use crate::acp::codex_source_catalog::{as_built, for_launch, LaunchModels};

    let kind = plan.instance.kind();
    let runtime_env = launch_env.to_runtime_env();
    let homes = resolver::home_dirs(kind, &runtime_env, environment);
    let home = root_of(kind, 0, &homes);
    let models = match home {
        Some(home) if reads_only => as_built(db, data_dir, &plan.instance, home).await,
        Some(home) => for_launch(db, data_dir, &plan.instance, home).await,
        None => LaunchModels::default(),
    };
    let recorded = match (session_id, home) {
        (Some(thread), Some(home)) => thread_provider(thread, home, &runtime_env).await,
        _ => None,
    };
    let default_model = plan.default_model.clone().or(models.default_model);
    resolver::route_codex_launch(
        plan,
        launch_env,
        binding.map(|binding| CodexProvider {
            id: &binding.id,
            name: &binding.name,
            base_url: &binding.base_url,
            api_key: &binding.api_key,
        }),
        CodexModels {
            catalog: models.file.as_deref(),
            default_model: default_model.as_deref(),
        },
        recorded.as_deref(),
        environment,
    );
}

/// Have the agent's own settings open the Codex thread `thread`, where that was started
/// with a model provider of Codeg's and they run on Codex's built-in one
/// (`resolver::route_own_codex_thread`). Else they are taken as they are.
async fn route_own_codex(
    plan: &mut InstancePlan,
    launch_env: &LaunchEnv,
    thread: &str,
    environment: &dyn LaunchEnvironment,
) {
    let kind = plan.instance.kind();
    let runtime_env = launch_env.to_runtime_env();
    let homes = resolver::home_dirs(kind, &runtime_env, environment);
    let Some(home) = root_of(kind, 0, &homes) else {
        return;
    };
    let Some(route) = CodexRoute::read(home) else {
        return;
    };
    let built_in = |id: &str| id == resolver::CODEX_BUILT_IN_PROVIDER;
    if route.provider.as_deref().is_some_and(|id| !built_in(id)) {
        return;
    }
    let started_on = thread_provider(thread, home, &runtime_env).await;
    if let Some(id) = started_on.filter(|id| !built_in(id) && route.stands_in_for(id)) {
        resolver::route_own_codex_thread(plan, &id, route.address.as_deref());
    }
}

/// The model provider the Codex thread `thread` in `home` was started with.
async fn thread_provider(
    thread: &str,
    home: &Path,
    runtime_env: &BTreeMap<String, String>,
) -> Option<String> {
    let named = crate::acp::file_system_runtime::child_env_value(
        runtime_env,
        CODEX_SQLITE_HOME_VAR,
        false,
    );
    let sqlite_home = named
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.to_path_buf());
    let (thread, home) = (thread.to_owned(), home.to_path_buf());
    tokio::task::spawn_blocking(move || {
        crate::moves::codex_provider_of(&home, &sqlite_home, &thread)
    })
    .await
    .ok()
    .flatten()
}

/// Have `plan`'s launch run in a view of its agent's folder where a file there
/// would lead it elsewhere (`agents::home_view`). Decided here, so that a
/// launch resolved again compares equal; the view itself is made when one
/// starts ([`make_home_view`]). A login in a folder of its own is at home in
/// it.
///
/// Nothing else names a view, for any launch: one is cleared of sign-in files,
/// and an env, a config file or a shell could name the user's own folder.
fn plan_home_view(
    plan: &InstancePlan,
    launch_env: &mut LaunchEnv,
    data_dir: &Path,
    environment: &dyn LaunchEnvironment,
) {
    let names_view = |name: &String| name.eq_ignore_ascii_case(home_view::LAUNCH_KEY);
    launch_env.env_set.retain(|name, _| !names_view(name));
    launch_env.env_remove.retain(|name| !names_view(name));
    launch_env
        .env_remove
        .extend(environment.inherited_names().into_iter().filter(names_view));

    let kind = plan.instance.kind();
    let at_home = match plan.source_type {
        SourceType::Own | SourceType::BuiltIn => true,
        SourceType::Login => !plan.owner_home,
        SourceType::Provider => false,
    };
    if at_home || !home_view::has_view(kind) {
        return;
    }
    let homes = resolver::home_dirs(kind, &launch_env.to_runtime_env(), environment);
    // A folder that can't be located can't be looked into; the start says so.
    let needed = root_of(kind, 0, &homes)
        .is_none_or(|folder| home_view::needed(kind, folder, &launch_env.env_set));
    if !needed {
        return;
    }
    let view = resolver::managed_home_dir(data_dir, &plan.instance);
    let mut set = BTreeMap::from([(home_view::LAUNCH_KEY.to_owned(), view)]);
    // A store with a variable of its own stays where it is.
    let record = crate::agents::catalog::record(kind);
    for vars in record.iter().flat_map(|record| record.home_vars.iter().skip(1)) {
        if let Some((var, dir)) = vars.first().and_then(|var| Some((var, homes.get(var)?))) {
            set.insert(var.clone(), dir.clone());
        }
    }
    launch_env.env_remove.retain(|name| !set.contains_key(name));
    launch_env.env_set.extend(
        set.into_iter()
            .map(|(name, dir)| (name, dir.to_string_lossy().into_owned())),
    );
}

/// Why `plan` may not launch, as the error the caller shows.
fn unavailable(plan: &InstancePlan) -> Option<AcpError> {
    let kind = plan.instance.kind();
    let message = match plan.availability {
        Availability::Enabled => return None,
        Availability::KindDisabled => format!("{kind} is disabled in settings"),
        Availability::InstanceDisabled => {
            format!("the {kind} connection {} is turned off", plan.instance)
        }
        Availability::Removed => format!("the {kind} connection {} was deleted", plan.instance),
        Availability::NotConverted => format!(
            "the settings {kind} had in the last version of Codeg are not converted yet. Restart \
             Codeg to try again; its log says why."
        ),
    };
    Some(AcpError::protocol(message))
}

/// The model provider `plan` runs on; `None` for a source of another type. One
/// that says no provider, or one that is gone or talks nothing the agent does,
/// is an error: the launch would run on whatever else is set up. A deleted
/// source still resolves without it (its history is read).
async fn bound_provider(
    db: &AppDatabase,
    plan: &InstancePlan,
    allow_disabled: bool,
) -> Result<Option<Bound>, AcpError> {
    let (kind, instance) = (plan.instance.kind(), &plan.instance);
    let refuse = |why: String| match plan.availability {
        Availability::Removed => Ok(None),
        _ => Err(AcpError::protocol(why)),
    };
    let planned = match plan.source_type {
        SourceType::Own | SourceType::Login => return Ok(None),
        SourceType::BuiltIn if plan.native_provider.is_some() => return Ok(None),
        SourceType::BuiltIn => {
            return refuse(format!("the {kind} connection {instance} names no provider"));
        }
        SourceType::Provider => plan.provider.as_ref(),
    };
    let row = match planned {
        Some(planned) => model_provider_service::get_by_id(&db.conn, planned.id)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?
            .map(|row| (planned, row)),
        None => None,
    };
    let Some((planned, row)) = row else {
        return refuse(format!(
            "the model provider of the {kind} connection {instance} is gone"
        ));
    };
    let (protocol, model) = (planned.protocol.as_deref(), planned.model.as_deref());
    let Some(binding) = ResolvedBinding::of(kind, protocol, model, &row) else {
        return refuse(format!(
            "the model provider {} has no address {kind} can use",
            row.name
        ));
    };
    let api_key = model_provider_service::key_of(&row).unwrap_or_default().to_owned();
    if api_key.is_empty() && !row.no_key && !allow_disabled {
        return Err(AcpError::protocol(format!(
            "the model provider {} has no key",
            row.name
        )));
    }
    if !allow_disabled
        && needs_model(kind)
        && models_and_first(&binding, plan.default_model.as_deref()).is_none()
    {
        return Err(AcpError::protocol(format!(
            "{kind} has to be told which model to use, and the model provider {} lists none. \
             Choose one for the connection {instance} in Agent Settings.",
            row.name
        )));
    }
    Ok(Some(Bound {
        view: BindingView {
            provider_id: row.id,
            provider_name: row.name,
            base_url: binding.base_url.clone(),
            api_key,
        },
        binding,
    }))
}

/// The env funnel over the plan's settings row, in the spawn layer's
/// single-map form (an empty value removes the variable): the row's env and
/// the agent's own config file, what of `exported`, the login shell's
/// variables, the launch takes ([`own::taken_from_shell`]), the source's
/// model provider and default model, Claude's `/model` picker, cline's
/// sign-in policy, the git credential helper and OpenClaw's reset flag. For a
/// source with a slug the row is the one `resolver::plan` overlays (its env
/// and home), so the config file is the one in its home; what that file says
/// about where a launch goes counts only when [`takes_routing_of_file`].
async fn runtime_env_of(
    db: &AppDatabase,
    plan: &InstancePlan,
    bound: Option<&ResolvedBinding>,
    session_id: Option<&str>,
    data_dir: &Path,
    exported: BTreeMap<String, String>,
    environment: &dyn LaunchEnvironment,
) -> BTreeMap<String, String> {
    let agent_type = plan.instance.kind();
    let setting = plan.setting.as_ref();
    let own_env = setting_env_overlay(setting);
    let mut local_config_json = load_agent_local_config_json(agent_type, &own_env);
    if !takes_routing_of_file(plan) {
        local_config_json = local_config_json
            .and_then(|raw| without_routing(plan, &raw, environment.case_insensitive()));
    }
    let mut runtime_env =
        build_runtime_env_from_setting(agent_type, setting, local_config_json.as_deref());
    if !exported.is_empty() {
        let taken = own::taken_from_shell(
            agent_type,
            plan.native_provider.as_deref(),
            &runtime_env,
            &environment.inherited_names(),
            exported,
        )
        .await;
        lay_under(&mut runtime_env, taken);
    }
    let default_model = plan.default_model.as_deref();
    if let Some(binding) = bound {
        apply_model_provider_env(
            agent_type,
            binding,
            default_model,
            &own_env,
            &mut runtime_env,
        );
    }
    if let (Some(model), Some(var)) = (default_model, default_model_var(agent_type)) {
        runtime_env.insert(var.to_string(), model.to_string());
    }
    // Codeg's own word on the provider: no setting, config file or shell has a
    // say in it.
    for name in [LAUNCH_PROVIDER_VAR, cline_source::FILES_VAR, home_view::ADDS_KEY] {
        runtime_env.remove(name);
    }
    limit_to_one_provider(plan, bound, data_dir, &mut runtime_env);
    if agent_type == AgentType::Antigravity
        && bound.is_none()
        && !resolver::keeps_routing(plan.source_type)
    {
        name_antigravity_method(&mut runtime_env);
    }
    // Deliberately the built-in type: this REPLACES whatever the agent's env
    // held under the launch key with the ids codeg stored, which is right for
    // the built-in Claude panel but would silently drop a knob a custom agent's
    // owner wrote into its own env row.
    if agent_type == AgentType::ClaudeCode {
        apply_claude_model_picker_env(plan.source_type, bound, &mut runtime_env, &db.conn).await;
    }
    // Cline's policy ran over the config file and the row already; a key the
    // login shell exports needs the provider beside it as well. Idempotent. A
    // launch on a model provider has both from `acp::cline_source`.
    //
    // Built-in only, for the same reason: this reads the agent's own
    // `providers.json`, and a custom agent has no local config path
    // (`agent_local_config_path`), so there is nothing to read and nothing it
    // could legitimately clear.
    if agent_type == AgentType::Cline && bound.is_none() {
        apply_cline_launch_env(local_config_json.as_deref(), &mut runtime_env);
    }

    if let Some(cred_env) = crate::commands::terminal::prepare_credential_env(data_dir) {
        for (key, value) in cred_env {
            runtime_env.insert(key, value);
        }
    }

    // Built-in only: codeg owns the built-in's session key, so a new
    // conversation starts a fresh transcript. A custom agent's session policy
    // is its owner's (a recipe may pin `--session` to a shared gateway session,
    // and the options probe launches with no session id too) — codeg forcing
    // a reset there would wipe a transcript it never created.
    if agent_type == AgentType::OpenClaw && session_id.is_none() {
        runtime_env.insert("OPENCLAW_RESET_SESSION".into(), "1".into());
    }

    runtime_env
}

/// Antigravity signs in by the method the launch names: with a key alone it
/// refuses the session, and with no method it takes the one its folder used
/// last. A source that names none gets the one its key is for.
fn name_antigravity_method(env: &mut BTreeMap<String, String>) {
    let set = |name: &str| env.get(name).is_some_and(|value| !value.trim().is_empty());
    if set(ANTIGRAVITY_AUTH_METHOD_ENV) {
        return;
    }
    let method = if set("GEMINI_API_KEY") {
        "gemini-api-key"
    } else if set("GOOGLE_API_KEY") {
        "agent-platform"
    } else {
        "oauth-personal"
    };
    env.insert(ANTIGRAVITY_AUTH_METHOD_ENV.to_string(), method.to_string());
}

/// What the login shell exports that is for an agent of `kind`.
fn shell_exports(kind: AgentType, environment: &dyn LaunchEnvironment) -> BTreeMap<String, String> {
    let mut exported = environment.shell_vars();
    exported.retain(|name, _| resolver::takes_export(kind, name));
    exported
}

/// `env`, that of a launch on `kind`'s own settings, with all a terminal has
/// on top: what the login shell exports is not always the launch's
/// ([`own::taken_from_shell`]).
pub(crate) fn as_in_terminal(
    kind: AgentType,
    mut env: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    lay_under(&mut env, shell_exports(kind, &ProcessEnvironment));
    env
}

/// Add the `vars` that `env` neither sets nor removes.
fn lay_under(env: &mut BTreeMap<String, String>, vars: BTreeMap<String, String>) {
    for (name, value) in vars {
        env.entry(name).or_insert(value);
    }
}

/// Whether what the agent's own config file says about where a launch goes
/// (an address, a key, a provider) is part of `plan`: for the agent's own
/// settings, and for a login in a folder of its own, whose file is its own
/// too. Not for Claude Code's and Codex's: those are logins to one service,
/// whatever their folder says.
fn takes_routing_of_file(plan: &InstancePlan) -> bool {
    match plan.source_type {
        SourceType::Own | SourceType::BuiltIn => true,
        SourceType::Login => {
            !plan.owner_home
                && !matches!(
                    plan.instance.kind(),
                    AgentType::ClaudeCode | AgentType::Codex
                )
        }
        SourceType::Provider => false,
    }
}

/// An agent's config projection (`load_agent_local_config_json`) without what
/// would decide what `plan` runs on: the address, the key, the provider, the
/// `env` entries that name one, and for a provider source the model, another
/// service's. `None` when the projection doesn't parse.
fn without_routing(plan: &InstancePlan, raw: &str, case_insensitive: bool) -> Option<String> {
    let serde_json::Value::Object(mut config) =
        serde_json::from_str::<serde_json::Value>(raw).ok()?
    else {
        return None;
    };
    for key in [
        "apiBaseUrl",
        "api_base_url",
        "apiKey",
        "api_key",
        "apiProvider",
    ] {
        config.remove(key);
    }
    if plan.source_type == SourceType::Provider {
        config.remove("model");
    }
    let is_slot = |name: &str| {
        plan.credential_slots.iter().any(|slot| {
            if case_insensitive {
                name.eq_ignore_ascii_case(slot)
            } else {
                name == slot
            }
        })
    };
    if let Some(serde_json::Value::Object(env)) = config.get_mut("env") {
        env.retain(|name, _| {
            !is_slot(name)
                && !resolver::is_routing_var(plan.instance.kind(), name, case_insensitive)
        });
    }
    serde_json::to_string(&serde_json::Value::Object(config)).ok()
}

/// What the resolver reads from outside it for a real launch: Codeg's own
/// environment, the agents' directory rules ([`launch_root_dir`]) and the
/// keyring.
pub(super) struct ProcessEnvironment;

impl LaunchEnvironment for ProcessEnvironment {
    fn inherited_names(&self) -> Vec<String> {
        std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .collect()
    }

    fn case_insensitive(&self) -> bool {
        cfg!(windows)
    }

    fn root_dir(
        &self,
        kind: AgentType,
        root: usize,
        overlay: &BTreeMap<String, String>,
    ) -> Result<PathBuf, RootDirError> {
        let env = with_inherited_home_vars(kind, overlay, cfg!(windows), |name| {
            std::env::var(name).ok()
        });
        launch_root_dir(kind, root, &env)
    }

    fn secret(&self, id: &str) -> Option<String> {
        crate::keyring_store::get_secret(id).unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::commands::acp",
                %error,
                "a connection's launch: the keyring could not be read; started without the secret"
            );
            None
        })
    }

    fn shell_vars(&self) -> BTreeMap<String, String> {
        #[cfg(test)]
        if let Ok(vars) = SHELL_VARS.try_with(Clone::clone) {
            return vars;
        }
        codeg_base::login_shell::vars().clone()
    }
}

#[cfg(test)]
tokio::task_local! {
    static SHELL_VARS: BTreeMap<String, String>;
}

/// What `work` comes to on a computer whose login shell exports `vars`.
#[cfg(test)]
pub(crate) async fn with_shell<T>(
    vars: &[(&str, &str)],
    work: impl std::future::Future<Output = T>,
) -> T {
    let vars = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    SHELL_VARS.scope(vars, work).await
}

/// `overlay` with each of `kind`'s home and store variables it leaves alone
/// (a store's: Qoder's directory name), and the child's account home
/// ([`CHILD_HOME_KEY`], which `~` and the default homes expand against),
/// filled in from `inherited`, Codeg's own environment as the child inherits
/// it, and empty (absent) when that has none: where a home resolves to then
/// depends on the launch and the environment handed in alone. When
/// `case_insensitive` (Windows), one `overlay` names in another spelling is
/// that variable, kept under the name the directory rules look up; of
/// several spellings, the last (the one the spawn applies) wins.
pub(super) fn with_inherited_home_vars(
    kind: AgentType,
    overlay: &BTreeMap<String, String>,
    case_insensitive: bool,
    inherited: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env = overlay.clone();
    let home_vars: Vec<&str> = crate::agents::catalog::record(kind)
        .map(|record| {
            record
                .home_vars
                .iter()
                .flatten()
                .chain(&record.store_vars)
                .map(String::as_str)
                .collect()
        })
        .unwrap_or_default();
    for var in home_vars.into_iter().chain([CHILD_HOME_KEY]) {
        // Every spelling of `var`, in the order the spawn applies them: the
        // last one is the value the child gets.
        let spellings: Vec<String> = env
            .keys()
            .filter(|name| {
                if case_insensitive {
                    name.eq_ignore_ascii_case(var)
                } else {
                    name.as_str() == var
                }
            })
            .cloned()
            .collect();
        let value = match spellings.last() {
            Some(last) => env.get(last).cloned().unwrap_or_default(),
            None => inherited(var).unwrap_or_default(),
        };
        for name in &spellings {
            env.remove(name);
        }
        env.insert(var.to_owned(), value);
    }
    env
}

/// The directory root `root` of `kind` (the catalog's `home_vars[root]`)
/// resolves to for a child launched with `env`: the agent's own home for the
/// first ([`agent_native_home`]). A later root is Pi's session dir by Pi's own
/// rule ([`pi_session_root`]), or what its own variable names when that is an
/// absolute path, else `sessions` under the home (DeepSeek's session log).
/// [`RootDirError::PerWorkspace`] for a directory that a relative value puts
/// under each workspace.
pub(super) fn launch_root_dir(
    kind: AgentType,
    root: usize,
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, RootDirError> {
    let record = crate::agents::catalog::record(kind).ok_or(RootDirError::Unlocatable)?;
    let vars = record.home_vars.get(root).ok_or(RootDirError::Unlocatable)?;
    // What a relative value of one of the root's variables leaves it to.
    let relative = || {
        vars.iter().find_map(|var| {
            let value = launch_env_value(env, var).filter(|value| !value.is_empty())?;
            (!Path::new(value).is_absolute())
                .then(|| RootDirError::PerWorkspace(format!("{var}={value} is a relative path")))
        })
    };
    if root == 0 {
        return agent_native_home(kind, env)
            .ok_or_else(|| relative().unwrap_or(RootDirError::Unlocatable));
    }
    if record.protocol == crate::agents::catalog::Protocol::NativePi {
        return pi_session_root(env);
    }
    let named = vars
        .first()
        .and_then(|var| crate::acp::file_system_runtime::child_env_value(env, var, false));
    match named {
        Some(value) if Path::new(&value).is_absolute() => Ok(PathBuf::from(value)),
        Some(_) => Err(relative().unwrap_or(RootDirError::Unlocatable)),
        None => agent_native_home(kind, env)
            .map(|home| home.join("sessions"))
            .ok_or(RootDirError::Unlocatable),
    }
}

/// The session dir of a Pi child launched with `env`, by Pi's own rule
/// (`--session-dir` aside): `PI_CODING_AGENT_SESSION_DIR`, else the agent
/// dir's `settings.json` `sessionDir`, else `sessions` under the agent dir.
/// `~` expands against the child's own home ([`pi_child_home`]), never
/// Codeg's. A relative result is [`RootDirError::PerWorkspace`]: Pi resolves
/// it against each session's workspace.
fn pi_session_root(env: &BTreeMap<String, String>) -> Result<PathBuf, RootDirError> {
    let home = pi_child_home(env);
    // Pi's tilde rule (`normalizePath`), which the parser applies to any
    // non-empty agent dir value.
    let expand = |value: &str| {
        crate::parsers::pi::resolve_pi_agent_dir_from(Some(value.into()), Some(home.as_path()))
    };
    let absolute = |dir: PathBuf, why: String| {
        if dir.is_absolute() {
            Ok(dir)
        } else {
            Err(RootDirError::PerWorkspace(why))
        }
    };
    let session_var =
        launch_env_value(env, "PI_CODING_AGENT_SESSION_DIR").filter(|value| !value.is_empty());
    if let Some(value) = session_var {
        let why = format!("PI_CODING_AGENT_SESSION_DIR={value} is a relative path");
        return absolute(expand(value), why);
    }
    let agent_dir = pi_agent_dir_for_child(env, None);
    match pi_settings_session_dir(&agent_dir) {
        Some(value) => {
            let why = format!(
                "`sessionDir` {value:?} in {} is relative to each workspace",
                agent_dir.join("settings.json").display()
            );
            absolute(expand(value.as_str()), why)
        }
        None => {
            let dir = agent_dir.join("sessions");
            if dir.is_absolute() {
                Ok(dir)
            } else {
                Err(RootDirError::Unlocatable)
            }
        }
    }
}

/// `sessionDir` of `<agent_dir>/settings.json`, as written (trimmed, not
/// empty).
fn pi_settings_session_dir(agent_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(agent_dir.join("settings.json")).ok()?;
    let settings = serde_json::from_str::<serde_json::Value>(without_bom(&raw)).ok()?;
    settings
        .get("sessionDir")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// A launch's env in the spawn layer's single-map form (an empty value
/// removes the variable): what `build_runtime_env_for_agent` returns for the
/// default instance.
pub fn launch_env_map(launch: &ResolvedLaunch) -> BTreeMap<String, String> {
    resolver::runtime_env(&launch.env_set, &launch.env_remove)
}

/// A fingerprint of everything the spawned process gets: its env and the
/// agent's own config files ([`fingerprint_config`]; for Pi the files it reads
/// its providers and defaults from when it starts, in the source's own agent
/// dir, [`PI_LAUNCH_FILES`]), its program and its arguments. Editing what
/// never reaches the process (a source's name, colour or order) leaves it
/// equal, so no live session restarts for it. Two launches compare only when
/// both were resolved for the same session: a Codex one defines the provider
/// the thread it resumes was started with.
pub fn launch_fingerprint(launch: &ResolvedLaunch) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(fingerprint_config(launch.instance.kind(), &launch_env_map(launch)).as_bytes());
    if let Some(agent_dir) = pi_agent_dir_of(launch) {
        for file in PI_LAUNCH_FILES {
            hasher.update(b"\x01pi\x01");
            hasher.update(file.as_bytes());
            hasher.update([0u8]);
            if let Some(text) = launch_file_text(&agent_dir.join(file)) {
                hasher.update(text.as_bytes());
            }
        }
    }
    hasher.update(b"\x01program\x01");
    hasher.update(launch.program.to_string_lossy().as_bytes());
    for arg in &launch.args {
        hasher.update([0u8]);
        hasher.update(arg.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// What Pi reads at start from its agent dir and keeps for the session:
/// `models.json` (provider endpoints, custom models) and `settings.json`
/// (default provider, model and thinking level, enabled models, …).
const PI_LAUNCH_FILES: &[&str] = &["models.json", "settings.json"];

/// The agent dir a Pi launch runs with, as it resolved (`launch.home`).
fn pi_agent_dir_of(launch: &ResolvedLaunch) -> Option<&Path> {
    let record = crate::agents::catalog::record(launch.instance.kind())?;
    if record.protocol != crate::agents::catalog::Protocol::NativePi {
        return None;
    }
    launch
        .home
        .get(record.instance_home_var()?)
        .map(PathBuf::as_path)
}

/// A launch file's content for the fingerprint: JSON in one canonical form, so
/// rewriting it unchanged (other whitespace) keeps the fingerprint; the raw
/// text when it isn't JSON.
fn launch_file_text(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    Some(
        match serde_json::from_str::<serde_json::Value>(without_bom(&raw)) {
            Ok(value) => value.to_string(),
            Err(_) => raw,
        },
    )
}

/// Where `launch` goes and with what, to compare it with another source's or
/// with what a conversation's last turn ran on: what the launch itself says,
/// not what a file of the agent's does. The account isn't in it: whose login
/// a folder holds takes a look inside.
pub fn route_of_launch(launch: &ResolvedLaunch) -> LastRoute {
    let kind = launch.instance.kind();
    let set = |name: &str| {
        launch
            .env_set
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    };
    let (url_key, key_key, _) = agent_env_keys(kind);
    let own_key = crate::agents::catalog::own_key(kind).map(|form| form.env.as_str());
    let binding = launch.provider_binding.as_ref();
    let grok_key = binding.map(|binding| grok::provider::key_var(&binding.provider));
    let keys = match kind {
        AgentType::ClaudeCode => resolver::CLAUDE_KEY_VARS.to_vec(),
        AgentType::Codex => vec![
            CODEX_PROVIDER_KEY_VAR,
            "CODEX_API_KEY",
            resolver::CODEX_OPENAI_KEY_VAR,
        ],
        AgentType::OpenCode => vec![crate::acp::opencode_source::KEY_VAR],
        AgentType::Pi => vec![crate::drivers::pi::source::KEY_VAR],
        AgentType::ZCode => vec![crate::drivers::zcode::account::KEY_VAR],
        AgentType::Grok => vec![grok_key.as_deref().unwrap_or(key_key)],
        AgentType::Antigravity => vec![key_key, "GEMINI_API_KEY", "GOOGLE_API_KEY"],
        _ => vec![own_key.unwrap_or(key_key)],
    };
    let url = match kind {
        AgentType::OpenCode | AgentType::Pi | AgentType::ZCode => None,
        AgentType::CodeBuddy => set("CODEBUDDY_BASE_URL"),
        _ => set(url_key),
    };
    LastRoute {
        provider: binding.map(|binding| binding.provider.clone()),
        base_url: binding
            .and_then(|binding| binding.base_url.clone())
            .or_else(|| url.map(str::to_owned)),
        account: None,
        credential: keys
            .iter()
            .find_map(|name| set(name))
            .filter(|key| *key != PLACEHOLDER_KEY)
            .map(crate::sources::credential_fingerprint),
    }
}

/// The login or model provider a launch of `instance` draws on, with where its
/// limits are read (`usage_limits`), or why Codeg can read none. One that is
/// turned off resolves too: nothing is started here.
pub(crate) async fn usage_account_of(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    data_dir: &Path,
) -> Result<Discovered, NotApplicable> {
    let resolved =
        resolve_instance_env(db, instance, None, data_dir, true, &ProcessEnvironment).await;
    let InstanceEnv {
        plan,
        launch_env,
        bound,
    } = resolved.map_err(|error| {
        tracing::debug!(target: "codeg_lib::commands::acp",
            %instance,
            %error,
            "usage limits: the connection's launch could not be resolved"
        );
        NotApplicable::NoSource
    })?;
    let view = bound.as_ref().map(|bound| &bound.view);
    launch_account(&plan, &launch_env, view).await
}

async fn launch_account(
    plan: &InstancePlan,
    launch_env: &LaunchEnv,
    bound: Option<&BindingView>,
) -> Result<Discovered, NotApplicable> {
    if !limits_are_its_own(plan) {
        return Err(NotApplicable::NoSource);
    }
    account_of(LaunchAccount {
        instance: &plan.instance,
        env: launch_env.to_runtime_env(),
        args: &plan.args,
        bound,
    })
    .await
}

/// Whether the limits read for `plan`'s agent can be those of what it runs on.
/// OpenCode and Pi keep several providers side by side, and only these have
/// limits to read (`usage_limits::sources::{opencode, pi}`).
fn limits_are_its_own(plan: &InstancePlan) -> bool {
    match (plan.instance.kind(), plan.native_provider.as_deref()) {
        (AgentType::OpenCode, Some(provider)) => provider == "opencode-go",
        (AgentType::Pi, Some(provider)) => matches!(provider, "anthropic" | "openai-codex"),
        _ => true,
    }
}

/// Whose account a launch draws on, named as the usage reader names its
/// report: [`launch_account`]'s. A launch on none it can read (an API key,
/// another service, an agent with no login Codeg reads) gets an id of its own
/// source, so evidence never crosses accounts.
async fn credential_binding(
    plan: &InstancePlan,
    launch_env: &LaunchEnv,
    bound: Option<&BindingView>,
) -> CredentialBinding {
    binding_of(&plan.instance, launch_account(plan, launch_env, bound).await)
}

fn binding_of(
    instance: &AgentInstanceId,
    account: Result<Discovered, NotApplicable>,
) -> CredentialBinding {
    let id = account.map(|account| account.report_id().to_owned());
    CredentialBinding::new(id.unwrap_or_else(|_| {
        sources::report_id(&instance.kind().as_wire(), &format!("instance\0{instance}"))
    }))
}

/// Bind `launch` to the login its process runs on, when an extension moved it
/// to another one: `resolved` is the environment the launch was resolved
/// with, `started` the one the process gets. By the rules that bound it, over
/// the same files; an environment that leaves the login alone leaves the
/// binding alone.
///
/// A launch on a model provider stays bound to it. So does one whose API key
/// an extension swaps for another: both are the source's own.
pub(crate) async fn rebind_credentials(
    launch: &mut ResolvedLaunch,
    resolved: &BTreeMap<String, String>,
    started: &BTreeMap<String, String>,
) {
    if launch.provider_binding.is_some() || resolved == started {
        return;
    }
    let own = env_binding(launch, resolved).await;
    let now = env_binding(launch, started).await;
    if now != own {
        launch.credential_binding = now;
    }
}

/// The login `launch` would run on with `env`, no model provider bound.
async fn env_binding(launch: &ResolvedLaunch, env: &BTreeMap<String, String>) -> CredentialBinding {
    let account = account_of(LaunchAccount {
        instance: &launch.instance,
        env: env.clone(),
        args: &launch.args,
        bound: None,
    });
    binding_of(&launch.instance, account.await)
}
