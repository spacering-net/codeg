//! The env funnel: the runtime env a spawned agent gets
//! (`build_runtime_env_for_agent` and its helpers), and the launch an agent
//! instance resolves to (`resolve_launch_for_instance`), which runs the funnel
//! over the instance as `agents::resolver` overlays it on its kind.

use super::*;

use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{AgentInstanceId, CredentialBinding, ProviderBinding, ResolvedLaunch};

use crate::agents::resolver::{
    self, Availability, CodexProviderRoute, InstancePlan, InstanceRows, LaunchCommand, LaunchEnv,
    LaunchEnvironment, RootDirError, CODEX_BUILT_IN_PROVIDER, CODEX_SQLITE_HOME_VAR,
};
use crate::db::service::agent_instance_service;
use crate::usage_limits::model::NotApplicable;
use crate::usage_limits::ownership::BindingView;
use crate::usage_limits::service::{account_of, Discovered, LaunchAccount};
use crate::usage_limits::sources;

/// Primary env var keys for each agent type: (api_base_url, api_key, model).
/// Shared by runtime env resolution, model-provider cascade, and config patching.
///
/// Deliberately keyed on the built-in type and NOT family-resolved: every
/// caller pairs it with `agent_local_config_path`, which has no entry for a
/// custom agent — the cascade and the generic local-config mapping never reach
/// one, and the same table decides model-provider binding
/// (`acp::provider_binding`, mirrored by the frontend), which a custom agent
/// does not take part in.
pub(super) fn agent_env_keys(agent_type: AgentType) -> (&'static str, &'static str, &'static str) {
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
        // The url and key slots are a bound model provider's: `agy acp` sends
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
    // Re-applied after every later env overlay (see `build_session_runtime_env`),
    // because a model-provider binding writes the same two keys.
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
    // must not synthesize OPENAI_* or invented MiniMax variables.
    if agent_type == AgentType::MiniMaxCode {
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

/// Resolve the bound model provider's endpoint and key into runtime env vars.
/// Only an agent that takes a codeg model provider gets them
/// ([`crate::acp::provider_binding`]): MiniMax Code and OpenCode keep their own
/// providers (OpenCode's `openai` integration would otherwise pick up the key
/// from the `OPENAI_*` env), and a binding stored for one is ignored here.
pub async fn apply_model_provider_env(
    agent_type: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
    runtime_env: &mut BTreeMap<String, String>,
    conn: &sea_orm::DatabaseConnection,
) {
    let Some(binding) = crate::acp::provider_binding::resolve(conn, agent_type, setting).await
    else {
        return;
    };
    let (url_key, key_key, _) = agent_env_keys(agent_type);
    if !binding.base_url.trim().is_empty() {
        runtime_env.insert(url_key.to_string(), binding.base_url.clone());
    }
    if !binding.api_key.trim().is_empty() {
        runtime_env.insert(key_key.to_string(), binding.api_key.clone());
    } else if agent_type == AgentType::Antigravity {
        // A keyless provider: the empty value strips a gateway key the codeg
        // process itself inherited (`acp::agent_process`), which `agy acp`
        // would otherwise send to this provider's endpoint.
        runtime_env.insert(key_key.to_string(), String::new());
    }
    if agent_type == AgentType::Antigravity {
        use crate::acp::antigravity_gateway as gateway;
        // The format is the binding's, whatever the raw env says.
        runtime_env.insert(
            gateway::GATEWAY_WIRE_PROTOCOL_ENV.to_string(),
            gateway::wire_protocol(binding.protocol).to_string(),
        );
        // Declared reasoning levels: the whole list, as level variants. With
        // none declared the gateway's own list (or one the raw env names)
        // stands.
        if let Some(models) = gateway::gateway_models(&gateway::parse(binding.model.as_deref())) {
            runtime_env.insert(gateway::GATEWAY_MODELS_ENV.to_string(), models);
        }
    }
}

/// The `/model` picker ids codeg adds to a Claude launch
/// ([`crate::acp::claude_model_picker`]): the bound provider's, else the ones
/// kept for the unbound panel — and only for a launch against a gateway
/// (`ANTHROPIC_BASE_URL`), where Anthropic's own API would refuse them.
/// Whatever the per-agent env put under the launch key is dropped first, so
/// the stored ids are the only source.
pub(super) async fn apply_claude_model_picker_env(
    setting: Option<&crate::db::entities::agent_setting::Model>,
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
    let ids = match setting.and_then(|s| s.model_provider_id) {
        Some(_) => match crate::acp::provider_binding::resolve(conn, AgentType::ClaudeCode, setting)
            .await
        {
            Some(binding) => picker::provider_ids(binding.model.as_deref()),
            None => Vec::new(),
        },
        None => crate::db::service::app_metadata_service::get_value(conn, picker::METADATA_KEY)
            .await
            .ok()
            .flatten()
            .map(|raw| picker::decode(&raw))
            .unwrap_or_default(),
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
/// The env of the agent's default instance as [`resolve_launch_for_instance`]
/// resolves it, in the spawn layer's single-map form (an empty value removes
/// the variable). Env only: a launch that needs the instance's arguments too
/// (the provider a Codex shadow group's base picks on argv) resolves it with
/// [`resolve_launch_for_instance`].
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

/// How `instance`'s CLI runs (DESIGN §5, `agents::resolver`): `command` with
/// the instance's own arguments after it, the env set and removed for it, its
/// directories, whose account it draws on and the model provider it is bound
/// to. Every spawn of an agent CLI goes through this, and sign-in, usage
/// reads, the settings page and option probes read the same value. A disabled
/// agent, or an account turned off or deleted, is refused unless
/// `allow_disabled` (a read that starts no session).
#[codeg_macros::boxed_async]
pub async fn resolve_launch_for_instance(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    command: LaunchCommand,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
) -> Result<ResolvedLaunch, AcpError> {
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
    let credential_binding =
        credential_binding(&plan, &launch_env, bound.as_ref().map(|(view, _)| view)).await;
    Ok(resolver::assemble(
        &plan,
        command,
        launch_env,
        environment,
        credential_binding,
        bound.map(|(_, binding)| binding),
    ))
}

/// The launch an agent connection of `instance` starts with: its kind's
/// command ([`spawn_command`]) resolved for `instance`
/// ([`resolve_launch_for_instance`]), refused when the agent or the account
/// is turned off. What every caller of `ConnectionManager::spawn_agent` and
/// its siblings hands the manager; `session_id` is the session it resumes.
///
/// A kind a native driver hosts runs its CLI itself: the copy the instance's
/// binary settings choose (`drivers::runtime`), with only the instance's own
/// arguments, over a shared Codex home laid out first.
#[codeg_macros::boxed_async]
pub async fn resolve_for_spawn(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    session_id: Option<&str>,
    data_dir: &Path,
) -> Result<ResolvedLaunch, AcpError> {
    if let Some(clis) = crate::drivers::runtime::for_kind(instance.kind()) {
        // The instance first: a turned-off account says so, whether or not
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
        lay_out_shared_home(db, instance, data_dir).await?;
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

/// Lay out `instance`'s home over the one it shares history with
/// (`agents::shadow_home`), when it has such a home. Refused while an entry
/// is in conflict: a session started over it would write its history to the
/// wrong home. Readiness offers the repair.
async fn lay_out_shared_home(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    data_dir: &Path,
) -> Result<(), AcpError> {
    use crate::commands::agent_instances::{shadow_layout_of, shadow_pair};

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
    resolve_launch_with(
        db,
        instance,
        command,
        session_id,
        data_dir,
        false,
        environment,
    )
    .await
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

/// An instance resolved up to its environment: its plan (the arguments it
/// adds included), its launch env and the model provider it is bound to.
struct InstanceEnv {
    plan: InstancePlan,
    launch_env: LaunchEnv,
    bound: Option<(BindingView, ProviderBinding)>,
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
    let InstanceEnv {
        launch_env: LaunchEnv {
            env_set,
            env_remove,
        },
        ..
    } = unrouted_instance_env(db, instance, None, data_dir, true, &ProcessEnvironment).await?;
    let kind = instance.kind();
    let runtime_env = resolver::runtime_env(&env_set, &env_remove);
    let home = resolver::home_dirs(kind, &runtime_env, &ProcessEnvironment);
    Ok(SegmentStore::from_home(kind, &home, &env_set, &env_remove))
}

/// [`unrouted_instance_env`] with a Codex launch's model providers defined
/// and, for a shadow group member, picked (`resolver::route_codex_launch`).
async fn resolve_instance_env(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
    environment: &dyn LaunchEnvironment,
) -> Result<InstanceEnv, AcpError> {
    let InstanceEnv {
        mut plan,
        mut launch_env,
        bound,
    } = unrouted_instance_env(
        db,
        instance,
        session_id,
        data_dir,
        allow_disabled,
        environment,
    )
    .await?;
    let route = bound.as_ref().map(|(view, _)| CodexProviderRoute {
        provider_id: view.provider_id,
        base_url: &view.base_url,
        api_key: &view.api_key,
    });
    let rows = codex_provider_rows(db, instance.kind()).await;
    let providers: Vec<CodexProviderRoute<'_>> = rows
        .iter()
        .map(|(provider_id, base_url, api_key)| CodexProviderRoute {
            provider_id: *provider_id,
            base_url,
            api_key,
        })
        .collect();
    resolver::route_codex_launch(&mut plan, &mut launch_env, route, &providers, environment)
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    Ok(InstanceEnv {
        plan,
        launch_env,
        bound,
    })
}

/// The instance overlaid on its kind (`resolver::plan`), then the env funnel
/// over the result, split into what the child gets set and removed.
async fn unrouted_instance_env(
    db: &AppDatabase,
    instance: &AgentInstanceId,
    session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
    environment: &dyn LaunchEnvironment,
) -> Result<InstanceEnv, AcpError> {
    let kind = instance.kind();
    let kind_row = agent_setting_service::get_by_agent_type(&db.conn, kind)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    // Every instance reads its kind's added ones: a preset or a shared
    // history leads to one, and the default instance's home may be the base
    // of a Codex shadow home.
    let added = agent_instance_service::list_rows(&db.conn, Some(kind), true)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    // The credential slots the funnel fills for a built-in: an added instance
    // takes them from its own env, secrets or provider, never from its kind's
    // env or from Codeg's. A custom agent's env is its owner's recipe.
    let (url_key, key_key, _) = agent_env_keys(kind);
    let kind_slots = [url_key, key_key];
    let secret_slots: &[&str] = if kind.is_custom() { &[] } else { &kind_slots };
    let mut plan = resolver::plan(
        instance,
        InstanceRows {
            kind_row: kind_row.as_ref(),
            added: &added,
        },
        data_dir,
        secret_slots,
        environment,
    )
    .map_err(|e| AcpError::protocol(e.to_string()))?;
    if !allow_disabled {
        if let Some(refusal) = unavailable(&plan) {
            return Err(refusal);
        }
    }
    let bound = bound_provider(db, kind, plan.setting.as_ref()).await;
    let bound_id = bound.as_ref().map(|(view, _)| view.provider_id);
    settle_codex_route(&mut plan, bound_id, environment);
    let runtime_env = runtime_env_for_setting(db, &plan, session_id, data_dir, environment).await;
    let launch_env = resolver::split_env(&plan, runtime_env, environment);
    Ok(InstanceEnv {
        plan,
        launch_env,
        bound,
    })
}

/// Settle whether a Codex launch from the group base's own folder, or the
/// default account's, picks its provider on argv
/// (`InstancePlan::codex_group`), by the `config.toml` it reads. A shadow
/// always does.
///
/// - A base bound to no provider whose file routes it (the panel's endpoint,
///   a table of the user's own, `openai_base_url`) runs as before the group:
///   the login in its folder is that endpoint's, not OpenAI's.
/// - The default account, bound to `bound`, in no group, whose file names no
///   provider picks its own, as it did in the group: Codeg takes its routing
///   out when a group is made (`codex_catalog_commit::settle_group_base`),
///   and putting it back once the group is gone may have failed.
fn settle_codex_route(
    plan: &mut InstancePlan,
    bound: Option<i32>,
    environment: &dyn LaunchEnvironment,
) {
    let kind = plan.instance.kind();
    if kind != AgentType::Codex || plan.home_set.contains_key(CODEX_SQLITE_HOME_VAR) {
        return;
    }
    let config = environment
        .root_dir(kind, 0, &setting_env_overlay(plan.setting.as_ref()))
        .ok()
        .and_then(|home| std::fs::read_to_string(home.join("config.toml")).ok())
        .and_then(|raw| raw.parse::<toml::Table>().ok())
        .unwrap_or_default();
    let named = |key: &str| config.get(key).and_then(toml::Value::as_str).unwrap_or("");
    let provider = named("model_provider");
    if plan.codex_group {
        let unbound = plan.codex_config_provider.is_none()
            && plan
                .setting
                .as_ref()
                .is_none_or(|setting| setting.model_provider_id.is_none());
        let routed = !["", CODEX_BUILT_IN_PROVIDER].contains(&provider)
            || !named("openai_base_url").trim().is_empty();
        plan.codex_group = !(unbound && routed);
    } else if plan.instance.is_default() && bound.is_some() && provider.is_empty() {
        plan.codex_group = true;
        plan.codex_config_provider = bound;
    }
}

/// Every model provider row a Codex launch defines
/// (`resolver::route_codex_launch`): its id, its endpoint in the format Codex
/// talks, and its key; a row with no such endpoint is left out. Empty for
/// another kind, and when the rows can't be read (a bound member's own row
/// is read on its own, [`bound_provider`]).
async fn codex_provider_rows(db: &AppDatabase, kind: AgentType) -> Vec<(i32, String, String)> {
    let codex = crate::agents::catalog::record(kind).map(|record| record.protocol)
        == Some(crate::agents::catalog::Protocol::NativeCodex);
    if !codex {
        return Vec::new();
    }
    let providers = match model_provider_service::list_all(&db.conn).await {
        Ok(providers) => providers,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::commands::acp",
                %error,
                "codex launch: the model providers could not be read; none is defined"
            );
            return Vec::new();
        }
    };
    providers
        .into_iter()
        .filter_map(|provider| {
            let protocol = crate::acp::provider_binding::default_protocol(kind, &provider)?;
            let base_url = crate::models::model_provider::endpoint_url(&provider, protocol)?;
            Some((provider.id, base_url, provider.api_key))
        })
        .collect()
}

/// Why `plan` may not launch, as the error the caller shows.
fn unavailable(plan: &InstancePlan) -> Option<AcpError> {
    let kind = plan.instance.kind();
    let message = match plan.availability {
        Availability::Enabled => return None,
        Availability::KindDisabled => format!("{kind} is disabled in settings"),
        Availability::InstanceDisabled => {
            format!("the {kind} account {} is turned off", plan.instance)
        }
        Availability::Removed => format!("the {kind} account {} was deleted", plan.instance),
    };
    Some(AcpError::protocol(message))
}

/// The env funnel over the plan's settings row, in the spawn layer's
/// single-map form: the row's env and the agent's own config file, the bound
/// model provider, Claude's `/model` picker, cline's sign-in policy, the git
/// credential helper and OpenClaw's reset flag. For an added instance the row
/// is the one `resolver::plan` overlays (its env, home and provider binding),
/// so its own config file is the one in its home. A member of a Codex shadow
/// group takes no routing from the group's shared config
/// ([`without_shared_routing`]).
async fn runtime_env_for_setting(
    db: &AppDatabase,
    plan: &InstancePlan,
    session_id: Option<&str>,
    data_dir: &Path,
    environment: &dyn LaunchEnvironment,
) -> BTreeMap<String, String> {
    let agent_type = plan.instance.kind();
    let setting = plan.setting.as_ref();
    let mut local_config_json =
        load_agent_local_config_json(agent_type, &setting_env_overlay(setting));
    if plan.codex_group {
        local_config_json = local_config_json.and_then(|raw| {
            without_shared_routing(agent_type, &raw, environment.case_insensitive())
        });
    }
    let mut runtime_env =
        build_runtime_env_from_setting(agent_type, setting, local_config_json.as_deref());
    apply_model_provider_env(agent_type, setting, &mut runtime_env, &db.conn).await;
    // Deliberately the built-in type: this REPLACES whatever the agent's env
    // held under the launch key with the ids codeg stored, which is right for
    // the built-in Claude panel but would silently drop a knob a custom agent's
    // owner wrote into its own env row.
    if agent_type == AgentType::ClaudeCode {
        apply_claude_model_picker_env(setting, &mut runtime_env, &db.conn).await;
    }
    // `apply_model_provider_env` writes this agent's generic credential trio —
    // for cline that is `CLINE_BASE_URL`/`CLINE_API_KEY`/`CLINE_MODEL` — so a
    // model-provider binding left over from a BYO setup would put a key back
    // after the sign-in scrub already cleared it, silently rerouting a ClinePass
    // or ChatGPT session onto Cline's own billing. Run cline's policy last; it
    // is idempotent, so the BYO path is unchanged.
    //
    // Built-in only, for the same reason: this reads the agent's own
    // `providers.json`, and a custom agent has no local config path
    // (`agent_local_config_path`), so there is nothing to read and nothing it
    // could legitimately clear.
    if agent_type == AgentType::Cline {
        apply_cline_launch_env(local_config_json.as_deref(), &mut runtime_env);
    }

    // codex resume no longer needs a `MODEL_PROVIDER` pin: codex-acp 1.0.1
    // (#224) resolves the resumed provider from `~/.codex/config.toml` via
    // `config/read`, matching new sessions (which pass `null` so codex reads the
    // config's own `model_provider`). The 1.0.0 workaround that injected
    // `MODEL_PROVIDER` to stop resumed sessions falling back to "openai" is now
    // redundant and was removed.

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

/// A Codex shadow group member's config projection
/// (`load_codex_local_config_json`) without what would route it: the
/// endpoint of the shared `config.toml`'s provider, the key in `auth.json`,
/// and the credential and routing variables of the shared file's `env` table.
/// The provider the member uses is the one its launch picks
/// (`resolver::route_codex_launch`). `None` when the projection doesn't parse.
fn without_shared_routing(
    agent_type: AgentType,
    raw: &str,
    case_insensitive: bool,
) -> Option<String> {
    let serde_json::Value::Object(mut config) =
        serde_json::from_str::<serde_json::Value>(raw).ok()?
    else {
        return None;
    };
    for key in ["apiBaseUrl", "api_base_url", "apiKey", "api_key"] {
        config.remove(key);
    }
    if let Some(serde_json::Value::Object(env)) = config.get_mut("env") {
        env.retain(|name, _| {
            !resolver::is_credential_var(agent_type, name, case_insensitive)
                && !resolver::CODEX_GROUP_ROUTE_VARS.iter().any(|var| {
                    if case_insensitive {
                        name.eq_ignore_ascii_case(var)
                    } else {
                        name == var
                    }
                })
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
                "agent instance: the keyring could not be read; launched without the secret"
            );
            None
        })
    }

    fn codex_allowed_model_providers(&self) -> Option<Vec<String>> {
        codex_managed_allowed_providers()
    }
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
/// its providers and defaults from when it starts, in the instance's own agent
/// dir, [`PI_LAUNCH_FILES`]), its program and its arguments. Editing what
/// never reaches the process (an account's name or colour, its backup order)
/// leaves it equal, so no live session restarts for it (§16.8).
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

/// The model provider `setting` binds the agent to: as the usage reader sees
/// it, and as the launch reports it.
async fn bound_provider(
    db: &AppDatabase,
    kind: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
) -> Option<(BindingView, ProviderBinding)> {
    if !crate::acp::provider_binding::accepts_provider(kind) {
        return None;
    }
    let setting = setting?;
    let provider = model_provider_service::get_by_id(&db.conn, setting.model_provider_id?)
        .await
        .ok()??;
    let resolved = crate::acp::provider_binding::ResolvedBinding::of(kind, setting, &provider)?;
    let binding = ProviderBinding {
        provider: provider.id.to_string(),
        base_url: Some(resolved.base_url.clone()).filter(|url| !url.trim().is_empty()),
    };
    Some((
        BindingView {
            provider_id: provider.id,
            provider_name: provider.name,
            base_url: resolved.base_url,
            api_key: resolved.api_key,
        },
        binding,
    ))
}

/// The login or model provider a launch of `instance` draws on, with where its
/// limits are read (`usage_limits`), or why Codeg can read none. Turned-off
/// accounts resolve too: nothing is started here.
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
            "usage limits: the account's launch could not be resolved"
        );
        NotApplicable::NoSource
    })?;
    launch_account(&plan, &launch_env, bound.as_ref().map(|(view, _)| view)).await
}

async fn launch_account(
    plan: &InstancePlan,
    launch_env: &LaunchEnv,
    bound: Option<&BindingView>,
) -> Result<Discovered, NotApplicable> {
    account_of(LaunchAccount {
        instance: &plan.instance,
        env: launch_env.to_runtime_env(),
        args: &plan.args,
        bound,
        codex_group: plan.codex_group,
    })
    .await
}

/// Whose account a launch draws on, named as the usage reader names its
/// report: [`launch_account`]'s. A launch on none it can read (an API key, a
/// gateway, an agent with no login Codeg reads) gets an id of its own
/// instance, so evidence never crosses accounts.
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
/// an extension swaps for another: both are the instance's own.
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
    let picks_provider = |arg: &String| arg.starts_with("model_provider=");
    let account = account_of(LaunchAccount {
        instance: &launch.instance,
        env: env.clone(),
        args: &launch.args,
        bound: None,
        codex_group: launch.args.iter().any(picks_provider),
    });
    binding_of(&launch.instance, account.await)
}
