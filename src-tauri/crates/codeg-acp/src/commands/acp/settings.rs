//! Agent settings: list / status, preference / env / config saves, provider cascade, config fingerprints.

use super::*;

/// Keep the `/model` picker ids of a Claude agent with no model provider
/// bound ([`crate::acp::claude_model_picker`]); none clears them.
pub(super) async fn store_claude_model_picker(
    models: &[String],
    conn: &sea_orm::DatabaseConnection,
) -> Result<(), AcpError> {
    use crate::acp::claude_model_picker as picker;
    use crate::db::service::app_metadata_service;
    let ids = picker::normalize(models.iter().map(String::as_str));
    if let Some(why) = picker::invalid(&ids) {
        return Err(AcpError::protocol(why));
    }
    match picker::encode(&ids) {
        Some(stored) => {
            app_metadata_service::upsert_value(conn, picker::METADATA_KEY, &stored).await
        }
        None => app_metadata_service::delete_value(conn, picker::METADATA_KEY).await,
    }
    .map_err(|e| AcpError::protocol(e.to_string()))
}

/// [`store_claude_model_picker`], then flag the running sessions the ids now
/// differ from. A bound provider keeps its own ids, in its model JSON.
#[codeg_macros::boxed_async]
pub async fn acp_update_claude_model_picker_core(
    models: Vec<String>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
) -> Result<usize, AcpError> {
    store_claude_model_picker(&models, &db.conn).await?;
    Ok(refresh_config_staleness(
        manager,
        db,
        data_dir,
        &[AgentType::ClaudeCode],
        ConfigStaleKind::AgentConfig,
    )
    .await)
}

/// Serialize a BTreeMap into env_json for database storage.
/// Returns `None` when the map is empty.
pub(super) fn serialize_env_map(env: &BTreeMap<String, String>) -> Result<Option<String>, AcpError> {
    if env.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(env)
            .map(Some)
            .map_err(|e| AcpError::protocol(e.to_string()))
    }
}

/// Claude Code provider-model JSON keys → ANTHROPIC_*_MODEL env var names.
pub(super) const CLAUDE_MODEL_KEY_MAP: &[(&str, &str)] = &[
    ("main", "ANTHROPIC_MODEL"),
    ("reasoning", "ANTHROPIC_REASONING_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    // What the `fable` alias resolves to (and so `best`, where Fable is
    // available), and the id the CLI recognizes as a Fable model for its
    // automatic model fallback on third-party providers.
    ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
    // The custom model option trio appends one entry to the in-session /model
    // picker (a model the provider's gateway serves). Carried by the provider's
    // model JSON like the six model fields, so binding/cascade pushes it too.
    ("customOption", "ANTHROPIC_CUSTOM_MODEL_OPTION"),
    ("customOptionName", "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
    (
        "customOptionDescription",
        "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
    ),
];

/// Parse the model field stored on a model_provider into the env-var actions to
/// apply on the dependent agent's `env_json` / local config file.
///
/// The provider's model field is authoritative: every env key relevant to the
/// agent type is returned, with `Some(value)` meaning "set" and `None` meaning
/// "clear". This lets the caller overwrite even when the provider's value is
/// empty.
///
/// - Claude: returns one entry per `CLAUDE_MODEL_KEY_MAP` row — the six
///   ANTHROPIC_*_MODEL fields plus the ANTHROPIC_CUSTOM_MODEL_OPTION trio. Each
///   entry is `None` when the provider's JSON omits that key or has an empty
///   value.
/// - Gemini: returns `GEMINI_MODEL`.
/// - DeepSeek: returns `DEEPSEEK_ACP_MODEL`.
/// - Antigravity: returns `AGY_ACP_DEFAULT_MODEL`.
/// - Codex: returns `OPENAI_MODEL` so the provider can override env_json (the
///   root `model` in `config.toml` is handled separately by
///   `provider_codex_model_action`).
/// - Others: returns `OPENAI_MODEL`.
pub fn parse_provider_model(
    agent_type: AgentType,
    raw: Option<&str>,
) -> BTreeMap<String, Option<String>> {
    let mut out: BTreeMap<String, Option<String>> = BTreeMap::new();
    let trimmed_raw = raw.map(str::trim).filter(|s| !s.is_empty());
    match agent_type {
        AgentType::ClaudeCode => {
            let parsed = trimmed_raw
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .and_then(|v| v.as_object().cloned());
            for (key, env_name) in CLAUDE_MODEL_KEY_MAP {
                let value = parsed
                    .as_ref()
                    .and_then(|obj| obj.get(*key))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                out.insert((*env_name).to_string(), value);
            }
        }
        AgentType::Gemini => {
            out.insert("GEMINI_MODEL".to_string(), trimmed_raw.map(str::to_string));
        }
        // Kimi reads its model name from KIMI_MODEL_NAME (the `KIMI_MODEL_*`
        // family), not OPENAI_MODEL — see `agent_env_keys`.
        AgentType::KimiCode => {
            out.insert(
                "KIMI_MODEL_NAME".to_string(),
                trimmed_raw.map(str::to_string),
            );
        }
        // deepseek-acp's launcher reads DEEPSEEK_ACP_MODEL (`readEnv`) and
        // nothing else; leaving this on the OPENAI_MODEL fallback would apply
        // a bound provider's URL and key while silently dropping its model.
        AgentType::DeepSeek => {
            out.insert(
                "DEEPSEEK_ACP_MODEL".to_string(),
                trimmed_raw.map(str::to_string),
            );
        }
        // `agy acp` reads its default model from AGY_ACP_DEFAULT_MODEL, the
        // same key `agent_env_keys` names; OPENAI_MODEL reaches nothing. The
        // binding's value also declares reasoning levels
        // (`acp::antigravity_gateway`), which reach the launch instead.
        AgentType::Antigravity => {
            out.insert(
                "AGY_ACP_DEFAULT_MODEL".to_string(),
                crate::acp::antigravity_gateway::parse(trimmed_raw)
                    .default
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty()),
            );
        }
        AgentType::Codex => {
            // The provider stores a structured model config (JSON) or a legacy
            // plain slug; OPENAI_MODEL is the default slug either way.
            let slug = crate::acp::codex_model_catalog::default_slug_for_env(
                &crate::acp::codex_model_catalog::parse_model_config(trimmed_raw),
            );
            out.insert("OPENAI_MODEL".to_string(), slug);
        }
        _ => {
            out.insert("OPENAI_MODEL".to_string(), trimmed_raw.map(str::to_string));
        }
    }
    out
}

/// Action to apply to the Codex `config.toml` root `model` key.
pub enum CodexModelAction {
    /// Not a Codex agent — leave the toml untouched.
    NoOp,
    /// Set the `model` key to this value.
    Set(String),
    /// Remove the `model` key.
    Clear,
}

pub fn provider_codex_model_action(
    agent_type: AgentType,
    raw: Option<&str>,
) -> CodexModelAction {
    if agent_type != AgentType::Codex {
        return CodexModelAction::NoOp;
    }
    // Structured config (JSON) or legacy plain slug → root `model` = default slug.
    match crate::acp::codex_model_catalog::default_slug_for_env(
        &crate::acp::codex_model_catalog::parse_model_config(raw),
    ) {
        Some(slug) => CodexModelAction::Set(slug),
        None => CodexModelAction::Clear,
    }
}

/// Update on-disk config files for a single agent when model provider credentials change.
/// Uses `agent_env_keys` to determine the correct env var names per agent type.
///
/// For `model_env`: entries with `Some(value)` are written; entries with `None`
/// are explicitly cleared (overwritten with empty string in the env-patch, so
/// `persist_agent_local_config_json` removes them). The files are those of the
/// agent launched with `env`, its settings row's env.
pub(super) fn cascade_update_agent_config(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
    api_url: &str,
    api_key: &str,
    model_env: &BTreeMap<String, Option<String>>,
) -> Result<(), AcpError> {
    if !crate::acp::provider_binding::accepts_provider(agent_type) {
        return Ok(());
    }
    let (url_key, key_key, _) = agent_env_keys(agent_type);
    match agent_type {
        AgentType::ClaudeCode | AgentType::Gemini => {
            // Write into config.env (not root-level). For model entries, use
            // JSON-null for "clear" — `merge_json_values` interprets null as
            // "remove this key".
            let mut env_patch = serde_json::Map::new();
            env_patch.insert(
                url_key.to_string(),
                serde_json::Value::String(api_url.to_string()),
            );
            env_patch.insert(
                key_key.to_string(),
                serde_json::Value::String(api_key.to_string()),
            );
            for (k, v) in model_env {
                let value = match v {
                    Some(s) => serde_json::Value::String(s.clone()),
                    None => serde_json::Value::Null,
                };
                env_patch.insert(k.clone(), value);
            }
            let patch = serde_json::json!({ "env": env_patch });
            let patch_str =
                serde_json::to_string(&patch).map_err(|e| AcpError::protocol(e.to_string()))?;
            persist_agent_local_config_json(agent_type, env, Some(&patch_str))?;
        }
        AgentType::OpenClaw => {
            // agent_local_config_path returns None for OpenClaw — no-op
        }
        AgentType::Hermes => {
            // Hermes self-manages credentials in ~/.hermes/.env via
            // `hermes model` / `hermes setup`; codeg writes no provider creds.
        }
        AgentType::Cursor => {
            // Cursor authenticates via `cursor-agent login` or CURSOR_API_KEY
            // against Cursor's own backend; there is no third-party
            // model-provider endpoint to cascade into.
        }
        AgentType::Codex => {
            // codex's files belong to the commit coordinator, which the
            // caller runs with the provider's new row
            // (`codex_catalog::commit_user_change_at`).
        }
        AgentType::OpenCode => {
            // Unreachable: OpenCode keeps its own providers (`provider_binding`).
        }
        AgentType::Cline => {}
        AgentType::CodeBuddy => {
            // CodeBuddy authenticates via env vars (CODEBUDDY_API_KEY /
            // CODEBUDDY_INTERNET_ENVIRONMENT) managed by its dedicated settings
            // panel through `acpUpdateAgentEnv`; it does not participate in the
            // model-provider credential cascade.
        }
        AgentType::KimiCode => {
            // Kimi Code authenticates via the `KIMI_MODEL_*` env family
            // (KIMI_MODEL_API_KEY / KIMI_MODEL_BASE_URL / KIMI_MODEL_NAME)
            // managed by its dedicated settings panel through `acpUpdateAgentEnv`;
            // it does not participate in the model-provider credential cascade.
        }
        AgentType::Pi => {
            // Pi authenticates via its own `~/.pi/agent/auth.json` + model
            // selection in `~/.pi/agent/settings.json`, managed by the dedicated
            // Pi settings panel (`acp_update_pi_config`); it does not participate
            // in the model-provider credential cascade.
        }
        AgentType::Grok => {
            // Grok authenticates via `XAI_API_KEY` (or an interactive
            // `grok login` session stored in ~/.grok/auth.json), injected as a
            // runtime env var through the generic agent settings panel
            // (`acpUpdateAgentEnv`); it does not write provider creds into
            // ~/.grok/config.toml and does not participate in the cascade.
        }
        AgentType::DeepSeek => {
            // deepseek-acp authenticates via `DEEPSEEK_API_KEY` (or
            // `~/.dsh/.credentials.yaml`, which codeg never writes), injected
            // as a runtime env var through the generic agent settings panel;
            // it has no codeg-managed config file and does not participate in
            // the model-provider credential cascade.
        }
        AgentType::Qoder => {
            // Qoder talks only to Qoder's own service — no endpoint override
            // and no BYO-provider key — so it stays off the model-provider
            // credential cascade even though its env slots are real. The PAT
            // (`QODER_PERSONAL_ACCESS_TOKEN`) is set directly in the agent's
            // env, and while codeg DOES manage a Qoder config file
            // (`settings.json`, via the Qoder settings panel), that file holds
            // no credentials for the cascade to reconcile.
        }
        AgentType::Antigravity => {
            // A bound provider reaches `agy acp` through the launch env alone
            // (`AGY_LLM_GATEWAY_URL` / `AGY_LLM_GATEWAY_API_KEY`, which the
            // caller has already written to `env_json`); codeg writes no
            // Antigravity config file, so there is nothing more to reconcile.
        }
        AgentType::Kiro => {
            // Kiro signs in to its own service (`kiro-cli login`, or
            // `KIRO_API_KEY` in the agent's env) and accepts no custom base
            // URL, so it stays off the model-provider credential cascade.
        }
        AgentType::ZCode | AgentType::MiniMaxCode => {
            // Authentication and providers belong to the official agent runtime.
        }
        AgentType::Trae => {
            // TRAE CLI signs in to TRAE's own service (`traecli login`, or a
            // PAT in the agent's env, which the handshake exchanges) and its
            // models come from that account, so it stays off the
            // model-provider credential cascade. `TRAECLI_HOST` points at an
            // enterprise deployment of the same service, not at a model
            // provider.
        }
        AgentType::CommandCode => {
            // Command Code signs in to its own service (`command-code login`,
            // or `COMMAND_CODE_API_KEY` in the agent's env) and its models come
            // from that account; other providers are declared in its own
            // `~/.commandcode/providers.json`. Nothing here maps onto a model
            // provider's URL and key, so it stays off the cascade.
        }
        AgentType::Custom(_) => {
            // Custom agents are deliberately configuration-free: codeg writes
            // no config file for them and they are excluded from the
            // model-provider surface, so there is nothing to cascade. Whatever
            // credentials they need go through the generic launch-env panel.
        }
    }
    Ok(())
}

/// Push a provider's current endpoints and key to every agent bound to it: the
/// agent's `env_json` and its own config files, each through the format it is
/// bound in. The agent's model value lives on its binding and is re-applied as
/// it is. `old` is the row before the edit: an agent whose URL and key come out
/// the same is left alone, so an edit to one format never reaches (or fails
/// on) the agents bound through another.
pub async fn cascade_update_model_provider(
    db: &AppDatabase,
    old: &crate::db::entities::model_provider::Model,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let provider_id = old.id;
    let dependents = agent_setting_service::find_by_model_provider_id(&db.conn, provider_id)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let Some(provider) = model_provider_service::get_by_id(&db.conn, provider_id)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?
    else {
        return Ok(());
    };

    let mut codex_error = None;
    for setting in &dependents {
        let agent_type: AgentType = match serde_json::from_str(&setting.agent_type) {
            Ok(at) => at,
            Err(_) => continue,
        };
        let Some(binding) =
            crate::acp::provider_binding::ResolvedBinding::of(agent_type, setting, &provider)
        else {
            continue;
        };
        let before = crate::acp::provider_binding::ResolvedBinding::of(agent_type, setting, old);
        // A format the provider no longer serves gives way to another the
        // agent talks (`ResolvedBinding::of`); the binding stores the one now
        // in use, even where its URL and key are the same.
        let moved_protocol = setting
            .model_provider_protocol
            .as_deref()
            .is_some_and(|stored| stored != binding.protocol.as_str());
        if !moved_protocol
            && before
                .as_ref()
                .is_some_and(|b| b.base_url == binding.base_url && b.api_key == binding.api_key)
        {
            continue;
        }

        // 1. Update env_json in database (uses agent_env_keys for consistent key names)
        let (url_key, key_key, _) = agent_env_keys(agent_type);
        let mut env_map: BTreeMap<String, String> = setting
            .env_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();

        if !binding.base_url.trim().is_empty() {
            env_map.insert(url_key.to_string(), binding.base_url.clone());
        }
        // The provider's key is the binding's: one it no longer has must not
        // survive here, or the launch sends the old key to the (possibly new)
        // endpoint.
        if binding.api_key.trim().is_empty() {
            env_map.remove(key_key);
        } else {
            env_map.insert(key_key.to_string(), binding.api_key.clone());
        }

        let model_env = parse_provider_model(agent_type, binding.model.as_deref());
        for (k, v) in &model_env {
            match v {
                Some(value) => {
                    env_map.insert(k.clone(), value.clone());
                }
                None => {
                    env_map.remove(k);
                }
            }
        }

        let mut columns = agent_setting_service::ProviderBindingColumns::of(setting);
        if moved_protocol {
            columns.protocol = Some(binding.protocol.as_str().to_string());
        }
        let patch = agent_setting_service::AgentSettingsUpdate {
            enabled: setting.enabled,
            env_json: serialize_env_map(&env_map)?,
            binding: columns,
        };
        agent_setting_service::update(&db.conn, agent_type, patch)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;

        // 2. Update on-disk config files. Codex's go through the commit
        // coordinator, which reads the binding and the provider's new row (and
        // fetches its list when that is the source); its failure is reported,
        // after the other agents are done.
        if agent_type == AgentType::Codex {
            let change = crate::commands::codex_catalog::CodexUserChange::reapply(
                crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            );
            if let Err(e) = commit_codex_change(db, &env_map, &change).await {
                codex_error = Some(e);
            }
        } else if let Err(e) = cascade_update_agent_config(
            agent_type,
            &env_map,
            &binding.base_url,
            &binding.api_key,
            &model_env,
        ) {
            tracing::warn!(target: "codeg_lib::commands::acp", 
                "[ModelProvider] cascade_update_agent_config({agent_type}) failed: {e}, skipping config update"
            );
        }

        emit_acp_agents_updated(emitter, "env_updated", Some(agent_type));
    }
    match codex_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Per-launch env keys that vary by session/run but don't represent user
/// config, so they're excluded from the config fingerprint. Without this, a
/// session-id-derived value would flip the fingerprint the moment a real
/// session id is assigned and make every session look "stale". OpenClaw's
/// reset flag (set iff `session_id` is None at spawn), and the connection's own
/// id in `CODEG_CLI_CALLER` — different for every connection, and absent from
/// the env a settings save recomputes, so counting it would mark every session
/// stale on the first save, for good.
pub(super) fn is_volatile_fingerprint_key(key: &str) -> bool {
    key == "OPENCLAW_RESET_SESSION" || key == crate::cli_run::CLI_CALLER_ENV
}

/// Fingerprint the effective config a spawned agent process is locked to: the
/// resolved `runtime_env` (minus per-launch volatile keys) plus the raw content
/// of the agent's native config file(s). Both surfaces only take effect at
/// process start, so a change to either is exactly what "this running session is
/// stale" means. The digest is process-local — never persisted, never sent on
/// the wire (only the resulting `stale` bool reaches the frontend) — so a
/// non-cryptographic hash would do; SHA-256 keeps it deterministic and matches
/// the rest of the codebase.
pub fn fingerprint_config(
    agent_type: AgentType,
    runtime_env: &BTreeMap<String, String>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    // BTreeMap iterates in sorted key order → deterministic across calls.
    for (k, v) in runtime_env {
        if is_volatile_fingerprint_key(k) {
            continue;
        }
        hasher.update(k.as_bytes());
        hasher.update([0u8]);
        hasher.update(v.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(b"\x01native\x01");
    // The native files are those of the agent this env launches.
    if let Some(native) = load_agent_local_config_json(agent_type, runtime_env) {
        hasher.update(native.as_bytes());
    }
    // OpenCode 2 reads provider credentials from its database when a process
    // starts, and a running `opencode acp` never sees one changed after that.
    // codeg changes them only through its settings (see
    // `commands::opencode_credentials`), which bumps this counter, so a
    // session started before a change reads as restart-required.
    if agent_type == AgentType::OpenCode {
        hasher.update(b"\x01opencode_credentials\x01");
        hasher.update(
            crate::commands::opencode_credentials::credential_epoch().to_le_bytes(),
        );
    }
    // Grok's native config (~/.grok/config.toml) is not exposed via
    // `agent_local_config_path` — it's edited through the Grok settings panel
    // (model default, reasoning effort, mcp servers, …). Fold it into the
    // fingerprint explicitly so those edits mark running Grok sessions
    // restart-required; otherwise `refresh_config_staleness` would never see the
    // change.
    if agent_type == AgentType::Grok {
        hasher.update(b"\x01grok_toml\x01");
        if let Some(toml) = load_grok_config_toml_raw(runtime_env) {
            hasher.update(toml.as_bytes());
        }
    }
    // Same for Cursor's ~/.cursor/cli-config.json: permission rules and
    // sandbox settings are read at process start, so panel edits must mark
    // running Cursor sessions restart-required. (The Run Everything
    // permission mode is a launch flag sourced from env_json, which the
    // env loop above already hashed.)
    if agent_type == AgentType::Cursor {
        hasher.update(b"\x01cursor_cli_config\x01");
        if let Some(json) = load_cursor_cli_config_raw(runtime_env) {
            hasher.update(json.as_bytes());
        }
    }
    format!("{:x}", hasher.finalize())
}

/// Recompute the canonical config fingerprint for `agent_type` from current
/// settings (DB + native config files), independent of any running session.
/// Passes `session_id = None` so the result is session-independent (the only
/// session-derived key is excluded anyway), making it directly comparable to
/// the fingerprint `fingerprint_config` produced at spawn time. Propagates the
/// agent's "disabled in settings" error verbatim.
pub async fn compute_session_config_fingerprint(
    db: &AppDatabase,
    agent_type: AgentType,
    data_dir: &Path,
) -> Result<String, AcpError> {
    let runtime_env = build_session_runtime_env(db, agent_type, None, data_dir).await?;
    Ok(fingerprint_config(agent_type, &runtime_env))
}

/// After a settings save, recompute the effective config fingerprint for each of
/// `agent_types` and tell every running connection of those agents whether it
/// has drifted onto stale (launch-time) config. Best-effort: an agent whose
/// fingerprint can't be recomputed (e.g. it was just disabled) is skipped, not
/// fatal. Returns the number of running connections currently on stale config
/// across the affected agents — for the settings-side "N sessions need restart"
/// toast.
pub async fn refresh_config_staleness(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    agent_types: &[AgentType],
    kind: ConfigStaleKind,
) -> usize {
    let mut fresh: HashMap<AgentType, String> = HashMap::new();
    for &agent_type in agent_types {
        if fresh.contains_key(&agent_type) {
            continue;
        }
        if let Ok(fp) = compute_session_config_fingerprint(db, agent_type, data_dir).await {
            fresh.insert(agent_type, fp);
        }
    }
    if fresh.is_empty() {
        return 0;
    }
    manager.refresh_connection_staleness(&fresh, kind).await
}

/// `acp_update_agent_env_core` followed by a staleness refresh. Shared by the
/// Tauri command and the web handler so both report how many running sessions
/// the save left on stale config. Returns that count.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_update_agent_env_and_refresh(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    binding: Option<ProviderBindingRequest>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_env_core(agent_type, enabled, env, binding, db, emitter).await?;
    Ok(refresh_config_staleness(manager, db, data_dir, &[agent_type], ConfigStaleKind::AgentConfig).await)
}

/// `acp_update_agent_preferences_core` followed by a staleness refresh. Shared
/// by the Tauri command and the web handler; returns the count of running
/// sessions left on stale config.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_update_agent_preferences_and_refresh(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    config_json: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_preferences_core(
        agent_type,
        enabled,
        env,
        config_json,
        codex_auth_json,
        codex_config_toml,
        db,
        emitter,
    )
    .await?;
    Ok(refresh_config_staleness(manager, db, data_dir, &[agent_type], ConfigStaleKind::AgentConfig).await)
}

#[codeg_macros::boxed_async]
pub async fn acp_get_agent_status_core(
    agent_type: AgentType,
    db: &AppDatabase,
) -> Result<crate::acp::types::AcpAgentStatus, AcpError> {
    let platform = registry::current_platform();
    let meta = registry::get_agent_meta(agent_type);
    let setting = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let (available, installed_version) = match &meta.distribution {
        registry::AgentDistribution::Npx { cmd, package, .. } => {
            let resolved = resolve_npx_command_for(agent_type, cmd).await;
            let mut version = resolved
                .as_ref()
                .and_then(|_| setting.as_ref().and_then(|m| m.installed_version.clone()));
            // An agent the user installed themselves (npm -g, bun, brew, …)
            // resolves but has no managed install record — probe the system
            // install so it reads as installed rather than demanding a
            // second, managed copy. Launch already prefers the PATH
            // resolution, so this only makes the UI agree with what runs.
            if version.is_none() {
                if let Some(bin) = &resolved {
                    version = system_probed_version(agent_type, bin, Some(package)).await;
                }
            }
            (true, version)
        }
        registry::AgentDistribution::Binary {
            platforms,
            cmd,
            dir_entry,
            ..
        } => {
            let mut detected = binary_cache::detect_installed_version(agent_type, cmd)
                .ok()
                .flatten();
            // A system install is launchable via the connect path's PATH
            // fallback, and the frontend gates connect on a non-null
            // installed_version — report the probed system version so such an
            // install isn't blocked as "not installed". Dir-tree agents
            // (Cursor) keep their dedicated probe; everyone else (custom or
            // built-in) goes through the per-agent probe cache.
            if detected.is_none() {
                if dir_entry.is_some() {
                    detected = system_dir_agent_version(cmd).await;
                } else if let Some(bin) = resolve_system_agent_binary_for(agent_type, cmd) {
                    detected = system_probed_version(agent_type, &bin, None).await;
                }
            }
            (platforms.iter().any(|p| p.platform == platform), detected)
        }
        registry::AgentDistribution::Uvx {
            cmd, system_cmd, ..
        } => {
            // Same story as npx: a CLI installed by the user (pipx, uv tool
            // install, …) is a real install (shared helper, launch-order
            // parity with `detect_local_version`).
            let version = uvx_displayed_version(agent_type, cmd, *system_cmd).await;
            (uvx_agent_launchable(*system_cmd), version)
        }
        // A system agent runs on every platform its vendor ships for; whether
        // THIS machine has it is `installed_version`, probed from the one
        // install there can be.
        registry::AgentDistribution::System { cmd, .. } => {
            let version = match resolve_system_agent_binary_for(agent_type, cmd) {
                Some(bin) => system_probed_version(agent_type, &bin, None).await,
                None => None,
            };
            (true, version)
        }
        registry::AgentDistribution::Native { .. } => (
            native_available(),
            native_displayed_version(agent_type, setting.as_ref()).await,
        ),
    };

    Ok(crate::acp::types::AcpAgentStatus {
        agent_type,
        available,
        enabled: setting.map(|m| m.enabled).unwrap_or(true),
        installed_version,
        is_acp_adapter: registry::acp_adapter_relation(agent_type).is_some(),
    })
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_agent_status(
    agent_type: AgentType,
    db: tauri::State<'_, AppDatabase>,
) -> Result<crate::acp::types::AcpAgentStatus, AcpError> {
    acp_get_agent_status_core(agent_type, &db).await
}

#[codeg_macros::boxed_async]
pub async fn acp_list_agents_core(db: &AppDatabase) -> Result<Vec<AcpAgentInfo>, AcpError> {
    let platform = registry::current_platform();
    let agent_types = registry::all_acp_agents();

    let defaults = agent_types
        .iter()
        .enumerate()
        .map(
            |(idx, agent_type)| agent_setting_service::AgentDefaultInput {
                agent_type: *agent_type,
                registry_id: registry::registry_id_for(*agent_type).to_string(),
                default_sort_order: idx as i32,
            },
        )
        .collect::<Vec<_>>();

    agent_setting_service::ensure_defaults(&db.conn, &defaults)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let settings_map = agent_setting_service::list_map_by_agent_type(&db.conn)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let mut agents = Vec::new();
    let mut npx_resolver = NpxCommandResolver::default();
    for (idx, agent_type) in agent_types.into_iter().enumerate() {
        let setting = settings_map.get(&agent_type);
        let meta = registry::get_agent_meta(agent_type);
        let (available, dist_type, local_installed_version) = match &meta.distribution {
            registry::AgentDistribution::Npx { cmd, package, .. } => {
                // Keep the list path bounded: each list request probes npm
                // global prefix at most once, then reuses the result across
                // all NPX agents in the loop.
                let resolved = npx_resolver.resolve_for_list(agent_type, cmd).await;
                let mut version = resolved
                    .as_ref()
                    .and_then(|_| setting.and_then(|m| m.installed_version.clone()));
                // Mirror the status path: an agent's own system install
                // counts as installed (per-agent cached probe).
                if version.is_none() {
                    if let Some(bin) = &resolved {
                        version = system_probed_version(agent_type, bin, Some(package)).await;
                    }
                }
                (true, "npx", version)
            }
            registry::AgentDistribution::Binary {
                platforms,
                cmd,
                dir_entry,
                ..
            } => {
                let mut detected = binary_cache::detect_installed_version(agent_type, cmd)
                    .ok()
                    .flatten();
                // Mirror the status path: a system install counts as installed
                // (cached probes — no per-list subprocess after the first
                // call). Without this, the list would also persist
                // `installed_version = None` over the detected value.
                if detected.is_none() {
                    if dir_entry.is_some() {
                        detected = system_dir_agent_version(cmd).await;
                    } else if let Some(bin) = resolve_system_agent_binary_for(agent_type, cmd) {
                        detected = system_probed_version(agent_type, &bin, None).await;
                    }
                }
                (
                    platforms.iter().any(|p| p.platform == platform),
                    "binary",
                    detected,
                )
            }
            registry::AgentDistribution::Uvx {
                cmd, system_cmd, ..
            } => {
                // Mirror the status path (shared helper, launch-order parity).
                let version = uvx_displayed_version(agent_type, cmd, *system_cmd).await;
                (uvx_agent_launchable(*system_cmd), "uvx", version)
            }
            // Mirror the status path.
            registry::AgentDistribution::System { cmd, .. } => {
                let version = match resolve_system_agent_binary_for(agent_type, cmd) {
                    Some(bin) => system_probed_version(agent_type, &bin, None).await,
                    None => None,
                };
                (true, "system", version)
            }
            // Mirror the status path.
            registry::AgentDistribution::Native { .. } => (
                native_available(),
                "native",
                native_displayed_version(agent_type, setting).await,
            ),
        };

        // The agent's own env row decides where its native files are.
        let overlay = setting_env_overlay(setting);
        let mut env = overlay.clone();
        let local_config_json = load_agent_local_config_json(agent_type, &overlay);
        // Not for OpenCode, whose local config is its own file (see
        // `build_runtime_env_from_setting`).
        if let Some(raw_local_config) = local_config_json
            .as_deref()
            .filter(|_| agent_type != AgentType::OpenCode)
        {
            if let Ok(local_cfg) = serde_json::from_str::<AgentRuntimeConfig>(raw_local_config) {
                for (key, value) in local_cfg.env {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    env.insert(key, trimmed.to_string());
                }
                if agent_type != AgentType::MiniMaxCode {
                    let (api_base_url_key, api_key_key, model_key) = agent_env_keys(agent_type);
                    if let Some(value) = trim_non_empty(local_cfg.api_base_url) {
                        env.insert(api_base_url_key.to_string(), value);
                    }
                    if let Some(value) = trim_non_empty(local_cfg.api_key) {
                        env.insert(api_key_key.to_string(), value);
                    }
                    if agent_type != AgentType::ClaudeCode {
                        if let Some(value) = trim_non_empty(local_cfg.model) {
                            env.insert(model_key.to_string(), value);
                        }
                    }
                }
            }
        }
        let sort_order = setting.map(|m| m.sort_order).unwrap_or(idx as i32);
        // Persist detected version to DB for binary, system and native agents
        // (npx written during install/upgrade). They are probed on every
        // list, so the probe is the authority and the row only mirrors it.
        // Only when it changed: this runs on every list.
        if matches!(dist_type, "binary" | "system" | "native")
            && setting.is_some_and(|m| m.installed_version != local_installed_version)
        {
            let _ = agent_setting_service::set_installed_version(
                &db.conn,
                agent_type,
                local_installed_version.clone(),
            )
            .await;
        }
        let codex_auth_json = if agent_type == AgentType::Codex {
            load_codex_auth_json_raw(&overlay)
        } else {
            None
        };
        let codex_config_toml = if agent_type == AgentType::Codex {
            load_codex_config_toml_raw(&overlay)
        } else {
            None
        };
        let codex_model_catalog = if agent_type == AgentType::Codex {
            load_codex_model_catalog_source_raw(&overlay)
        } else {
            None
        };
        // Parsed sandbox / approval keys backing the Codex panel's structured
        // controls. Derived from the same raw text as the advanced editor so the
        // two stay in sync; an absent config file still yields defaults (all
        // "unset") so the controls render.
        let codex_sandbox_settings = if agent_type == AgentType::Codex {
            Some(parse_codex_sandbox_settings(
                codex_config_toml.as_deref().unwrap_or(""),
            ))
        } else {
            None
        };
        let cline_secrets_json = if agent_type == AgentType::Cline {
            load_cline_secrets_json_raw(&overlay)
        } else {
            None
        };
        // Hermes is self-managed: project its own ~/.hermes/.env + config.yaml
        // into config_json (read-only) and attach the raw config.yaml for the
        // advanced editor. The env-merge block above is skipped because
        // `load_agent_local_config_json` returns None for Hermes (no codeg
        // local config path), so no Hermes credential leaks into process env.
        let (config_json, hermes_config_yaml) = if agent_type == AgentType::Hermes {
            (
                load_hermes_local_config_json().await,
                fs::read_to_string(hermes_config_yaml_path()).ok(),
            )
        } else {
            (local_config_json, None)
        };
        let (system_instructions_file_path, system_instructions_content) =
            load_agent_system_instructions(agent_type, &overlay);
        let grok_config_toml = if agent_type == AgentType::Grok {
            load_grok_config_toml_raw(&overlay)
        } else {
            None
        };
        // Parsed scalar settings backing the Grok panel's structured controls
        // (mode / reasoning effort). Derived from the same raw text so the
        // dropdowns and the advanced editor stay in sync.
        let grok_settings = grok_config_toml.as_deref().map(parse_grok_settings);
        let cursor_cli_config_json = if agent_type == AgentType::Cursor {
            load_cursor_cli_config_raw(&overlay)
        } else {
            None
        };
        // Parsed scalar settings backing the Cursor panel's structured controls
        // (approval mode / sandbox / permission rules); an absent config file
        // still yields defaults so the panel renders its editors.
        // The `/model` picker ids kept for an unbound Claude panel; a bound
        // provider's own are in its model JSON, which the page already has.
        let claude_model_picker = if agent_type == AgentType::ClaudeCode {
            crate::db::service::app_metadata_service::get_value(
                &db.conn,
                crate::acp::claude_model_picker::METADATA_KEY,
            )
            .await
            .ok()
            .flatten()
            .map(|raw| crate::acp::claude_model_picker::decode(&raw))
        } else {
            None
        };
        let cursor_settings = if agent_type == AgentType::Cursor {
            Some(parse_cursor_settings(
                cursor_cli_config_json.as_deref().unwrap_or(""),
            ))
        } else {
            None
        };
        agents.push(AcpAgentInfo {
            agent_type,
            registry_id: registry::registry_id_for(agent_type).to_string(),
            registry_version: recommended_version(&meta),
            supports_custom_version: meta.supports_custom_version(),
            name: meta.name.to_string(),
            description: meta.description.to_string(),
            available,
            distribution_type: dist_type.to_string(),
            is_acp_adapter: registry::acp_adapter_relation(agent_type).is_some(),
            install_url: match &meta.distribution {
                registry::AgentDistribution::System { install_url, .. } => {
                    Some((*install_url).to_string())
                }
                _ => None,
            },
            supports_self_update: matches!(
                meta.distribution,
                registry::AgentDistribution::System {
                    update_args: Some(_),
                    ..
                }
            ),
            custom_source: agent_type
                .custom_id()
                .and_then(crate::acp::custom_registry::source_of)
                .map(|s| s.as_str().to_string()),
            enabled: setting.map(|m| m.enabled).unwrap_or(true),
            sort_order,
            installed_version: local_installed_version,
            host_tools_agent_mode: !crate::acp::host_tools_policy::HostToolsPolicy::from_env(&env)
                .hosts_channels(),
            env,
            config_json,
            config_file_path: agent_local_config_path(agent_type, &overlay)
                .map(|path| path.display().to_string()),
            system_instructions_file_path,
            system_instructions_content,
            codex_auth_json,
            codex_config_toml,
            codex_sandbox_settings,
            codex_model_catalog,
            cline_secrets_json,
            hermes_config_yaml,
            grok_config_toml,
            grok_settings,
            cursor_cli_config_json,
            cursor_settings,
            claude_model_picker,
            model_provider_id: setting.and_then(|m| m.model_provider_id),
            model_provider_protocol: setting.and_then(|m| {
                m.model_provider_protocol
                    .as_deref()
                    .and_then(crate::models::model_provider::ProviderProtocol::parse)
            }),
            model_provider_model: setting.and_then(|m| m.model_provider_model.clone()),
            icon_url: agent_type
                .custom_id()
                .and_then(custom_registry::icon_for)
                .map(ToString::to_string),
            // Derived server-side so the skills surfaces need no frontend
            // knowledge of which agents keep a skill store: all builtins do
            // today, customs only when the user declared the shared
            // `.agents/skills` store.
            skills_capable: skill_storage_spec(agent_type).is_some(),
            // Extension agents are merged in afterwards (`ext_agent`).
            extension: None,
        });
    }
    // Extension seam (§3.3): the agents active extensions contribute, which
    // the custom registry never holds; none while extensions are off.
    if crate::acp::ext_agent::lists_extension_agents() {
        crate::acp::ext_agent::merge_extension_agents(db, &mut agents).await?;
    }

    agents.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(agents)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_agents(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<AcpAgentInfo>, AcpError> {
    acp_list_agents_core(&db).await
}

#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_preferences_core(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    config_json: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let default = agent_setting_service::AgentDefaultInput {
        agent_type,
        registry_id: registry::registry_id_for(agent_type).to_string(),
        default_sort_order: i32::MAX / 2,
    };

    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let env_json = serialize_env_map(&env)?;
    let config_json = config_json.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    // OpenCode's file may carry comments and trailing commas; its own branch
    // below validates it the way OpenCode parses it.
    if let Some(raw) = config_json
        .as_deref()
        .filter(|_| agent_type != AgentType::OpenCode)
    {
        let parsed = serde_json::from_str::<serde_json::Value>(raw)
            .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
        if !parsed.is_object() {
            return Err(AcpError::protocol(
                "invalid config_json: root must be a JSON object",
            ));
        }
    }

    // Preferences are not a binding: the model provider column is left alone
    // (binding and unbinding go through `acp_update_agent_env_core`).
    agent_setting_service::update_preferences(&db.conn, agent_type, enabled, env_json)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    if agent_type == AgentType::Codex {
        // Through the coordinator like every codex write, so the keys codeg
        // manages are recomputed rather than taken from the submitted text.
        if codex_auth_json.is_some() || codex_config_toml.is_some() {
            let change = crate::commands::codex_catalog::CodexUserChange {
                panel_intent: None,
                toml_base: codex_config_toml,
                toml_baseline: None,
                sandbox: None,
                auth_text: codex_auth_json,
                fetch: crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            };
            // Into the home of the env just saved, which the next launch uses.
            commit_codex_change(db, &env, &change).await?;
        }
        emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::OpenCode {
        if let Some(raw) = config_json.as_deref() {
            persist_opencode_config_text(&env, raw)?;
        }
        emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Cline {
        if let Some(raw) = config_json.as_deref() {
            persist_cline_local_config(&env, Some(raw))?;
        }
        emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
        return Ok(());
    }

    let mut local_patch_value = config_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    if !env.is_empty() {
        let env_json_value =
            serde_json::to_value(&env).map_err(|e| AcpError::protocol(e.to_string()))?;
        if let Some(obj) = local_patch_value.as_object_mut() {
            obj.insert("env".to_string(), env_json_value);
        }
    }
    let local_patch_json = serde_json::to_string(&local_patch_value)
        .map_err(|e| AcpError::protocol(format!("serialize local patch failed: {e}")))?;
    persist_agent_local_config_json(agent_type, &env, Some(local_patch_json.as_str()))?;
    emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_preferences(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    config_json: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_agent_preferences_and_refresh(
        agent_type,
        enabled,
        env,
        config_json,
        codex_auth_json,
        codex_config_toml,
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}

/// What a settings save asks to bind: the provider, the format to talk to it
/// in (the agent's first one the provider serves, when omitted), and the
/// agent's own model value for it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBindingRequest {
    pub provider_id: i32,
    #[serde(default)]
    pub protocol: Option<crate::models::model_provider::ProviderProtocol>,
    #[serde(default)]
    pub model: Option<String>,
}

impl ProviderBindingRequest {
    /// The request the flat command arguments make.
    pub fn from_args(
        provider_id: Option<i32>,
        protocol: Option<crate::models::model_provider::ProviderProtocol>,
        model: Option<String>,
    ) -> Option<Self> {
        provider_id.map(|provider_id| Self {
            provider_id,
            protocol,
            model,
        })
    }
}

pub async fn acp_update_agent_env_core(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    binding: Option<ProviderBindingRequest>,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    use crate::acp::provider_binding;

    let default = agent_setting_service::AgentDefaultInput {
        agent_type,
        registry_id: registry::registry_id_for(agent_type).to_string(),
        default_sort_order: i32::MAX / 2,
    };

    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    // If a provider is bound, the binding's model value is authoritative: each
    // relevant env key is set when it has a value and cleared (removed) when
    // empty. Codex's own files follow the binding below.
    let mut merged_env = env;
    // When a Claude provider is bound, capture the inputs to also rewrite the
    // on-disk config.env below. Claude's model fields live in config.env, which
    // the runtime overlays OVER db env_json (see `build_runtime_env_from_setting`),
    // so clearing a key from db env alone is not enough — a stale value left in
    // `~/.claude/settings.json` (e.g. ANTHROPIC_CUSTOM_MODEL_OPTION) would win at
    // launch. Binding must therefore be authoritative on disk too, matching the
    // provider-edit cascade.
    let mut claude_local_cascade: Option<(String, String, BTreeMap<String, Option<String>>)> = None;
    let mut columns = agent_setting_service::ProviderBindingColumns::none();
    if let Some(request) = binding {
        let pid = request.provider_id;
        // An agent that only talks to its own service, or keeps its providers
        // in its own configuration (MiniMax Code, OpenCode), takes none.
        if !provider_binding::accepts_provider(agent_type) {
            return Err(AcpError::protocol(format!(
                "{agent_type} uses its own provider configuration; model provider {pid} cannot be bound to it"
            )));
        }
        let provider = crate::db::service::model_provider_service::get_by_id(&db.conn, pid)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?
            .ok_or_else(|| AcpError::protocol(format!("model provider not found: {pid}")))?;

        // The format must be one this agent talks and the provider serves;
        // the model value is in this agent's own format.
        let protocol = match request.protocol {
            Some(protocol) => protocol,
            None => provider_binding::default_protocol(agent_type, &provider).ok_or_else(|| {
                AcpError::protocol(format!(
                    "model provider {pid} serves no API format {agent_type} can use"
                ))
            })?,
        };
        if !provider_binding::binding_protocols(agent_type).contains(&protocol) {
            return Err(AcpError::protocol(format!(
                "{agent_type} cannot talk {protocol} to model provider {pid}"
            )));
        }
        let Some(base_url) = crate::models::model_provider::endpoint_url(&provider, protocol)
        else {
            return Err(AcpError::protocol(format!(
                "model provider {pid} has no {protocol} endpoint"
            )));
        };
        let model = request
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        crate::commands::model_provider::validate_model(&agent_type.as_wire(), model.as_deref())
            .map_err(|e| AcpError::protocol(e.message))?;

        let model_env = parse_provider_model(agent_type, model.as_deref());
        for (k, v) in &model_env {
            match v {
                Some(value) => {
                    merged_env.insert(k.clone(), value.clone());
                }
                None => {
                    merged_env.remove(k);
                }
            }
        }
        // Codex's files follow the binding through the commit coordinator
        // below; Gemini's analogous config.env gap is pre-existing and out of
        // scope here. Only Claude needs the local-config cascade on bind.
        if agent_type == AgentType::ClaudeCode {
            claude_local_cascade = Some((base_url, provider.api_key.clone(), model_env));
        }
        columns = agent_setting_service::ProviderBindingColumns {
            provider_id: Some(pid),
            protocol: Some(protocol.as_str().to_string()),
            model,
        };
    }
    let bound = columns.provider_id.is_some();

    let patch = agent_setting_service::AgentSettingsUpdate {
        enabled,
        env_json: serialize_env_map(&merged_env)?,
        binding: columns,
    };
    agent_setting_service::update(&db.conn, agent_type, patch)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    // Authoritatively rewrite the local config.env so a stale model key (e.g. the
    // custom model option) cannot survive a bind/rebind via any save path. `None`
    // entries become JSON-null and are removed by `merge_json_values`.
    if let Some((api_url, api_key, model_env)) = claude_local_cascade {
        if let Err(e) =
            cascade_update_agent_config(agent_type, &merged_env, &api_url, &api_key, &model_env)
        {
            eprintln!(
                "[acp_update_agent_env] cascade_update_agent_config({agent_type}) failed: {e}"
            );
        }
    }

    // Codex bound to a provider: its endpoint, key and model list reach
    // codex's files, the list fetched from the provider when it is the
    // source. Unbinding leaves them to the panel save that follows.
    if agent_type == AgentType::Codex && bound {
        let change = crate::commands::codex_catalog::CodexUserChange::reapply(
            crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
        );
        commit_codex_change(db, &merged_env, &change).await?;
    }

    emit_acp_agents_updated(emitter, "env_updated", Some(agent_type));
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_env(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    model_provider_id: Option<i32>,
    model_provider_protocol: Option<crate::models::model_provider::ProviderProtocol>,
    model_provider_model: Option<String>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_agent_env_and_refresh(
        agent_type,
        enabled,
        env,
        ProviderBindingRequest::from_args(
            model_provider_id,
            model_provider_protocol,
            model_provider_model,
        ),
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_config_core(
    agent_type: AgentType,
    config_json: Option<String>,
    system_instructions_content: Option<String>,
    system_instructions_file_path: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    codex_config_toml_baseline: Option<String>,
    codex_model_catalog: Option<String>,
    codex_sandbox: Option<CodexSandboxStructuredConfig>,
    grok_config_toml: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
    cursor_cli_config_json: Option<String>,
    cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let config_json = config_json.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    // OpenCode's file may carry comments and trailing commas; its own branch
    // below validates it the way OpenCode parses it.
    if let Some(raw) = config_json
        .as_deref()
        .filter(|_| agent_type != AgentType::OpenCode)
    {
        let parsed = serde_json::from_str::<serde_json::Value>(raw)
            .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
        if !parsed.is_object() {
            return Err(AcpError::protocol(
                "invalid config_json: root must be a JSON object",
            ));
        }
    }

    // Every file below is the one the agent this env launches reads.
    let agent_env = agent_env_overlay_from_db(db, agent_type).await?;

    if let Some(instructions) = system_instructions_content.as_deref() {
        persist_agent_system_instructions(
            agent_type,
            &agent_env,
            instructions,
            system_instructions_file_path.as_deref(),
        )?;
        // The instructions panel saves on its own: nothing else was sent, so
        // no native config file may be touched — the generic tail below would
        // re-serialize the agent's settings file (and reset it to `{}` when it
        // does not parse).
        if config_json.is_none()
            && codex_auth_json.is_none()
            && codex_config_toml.is_none()
            && codex_model_catalog.is_none()
            && codex_sandbox.is_none()
            && grok_config_toml.is_none()
            && grok_structured.is_none()
            && cursor_cli_config_json.is_none()
            && cursor_structured.is_none()
        {
            emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
            return Ok(());
        }
    }

    if agent_type == AgentType::Codex {
        // Every write to codex's files goes through the commit coordinator,
        // which owns the keys codeg manages (`model_catalog_json`, and root
        // `model` while it publishes a catalog) and, with a provider bound,
        // the endpoint and key. The advanced raw editor sends the whole file,
        // checked against the text it was loaded from (`…_baseline`) so a
        // hand edit of a managed key is refused rather than lost; the sandbox
        // / approval controls send only a patch, applied to the file on disk.
        if codex_auth_json.is_some()
            || codex_config_toml.is_some()
            || codex_sandbox.is_some()
            || codex_model_catalog.is_some()
        {
            let change = crate::commands::codex_catalog::CodexUserChange {
                panel_intent: codex_model_catalog,
                toml_base: codex_config_toml,
                toml_baseline: codex_config_toml_baseline,
                sandbox: codex_sandbox,
                auth_text: codex_auth_json,
                fetch: crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            };
            commit_codex_change(db, &agent_env, &change).await?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Grok {
        // Two independent save paths share this command:
        //  - Advanced raw editor  → `grok_config_toml = Some(text)`: the user
        //    authored the whole file, so it is the verbatim base.
        //  - Structured controls  → `grok_config_toml = None`: merge the mode /
        //    reasoning-effort selections onto the CURRENT on-disk config (read
        //    fresh, failing loudly on a real read error) so a stale in-memory
        //    snapshot can't silently drop config written by another window / the
        //    MCP settings path since the panel opened.
        if grok_config_toml.is_some() || grok_structured.is_some() {
            // From the read to the write: `[mcp_servers]` lives in this file.
            let _mcp_lock = mcp_write_lock()?;
            let base = match grok_config_toml {
                Some(text) => text,
                None => read_grok_config_or_empty(&agent_env)?,
            };
            let merged = match &grok_structured {
                Some(settings) => apply_grok_structured_config(&base, settings)?,
                None => base,
            };
            persist_grok_native_config_files(&agent_env, Some(&merged))?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Cursor {
        // Mirrors the Grok flow: the advanced raw editor sends the whole file
        // (`cursor_cli_config_json = Some(text)`); the structured controls send
        // only a patch, merged onto the CURRENT on-disk config (read fresh) so
        // a stale in-memory snapshot can't drop keys written by the CLI's own
        // `/config` UI since the panel opened.
        if cursor_cli_config_json.is_some() || cursor_structured.is_some() {
            let base = match cursor_cli_config_json {
                Some(text) => text,
                None => load_cursor_cli_config_raw(&agent_env).unwrap_or_default(),
            };
            let merged = match &cursor_structured {
                Some(patch) => apply_cursor_structured_config(&base, patch)?,
                None => base,
            };
            if !merged.trim().is_empty() {
                persist_cursor_cli_config(&agent_env, &merged)?;
            }
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Qoder {
        // The Qoder panel edits `<QODER_CONFIG_DIR>/settings.json` as a whole
        // document, and that file IS Qoder's `agent_local_config_path` — so it
        // arrives through the generic `config_json` channel but must NOT fall
        // through to the merge-persist at the end of this function, which cannot
        // delete a key. Hence the early return: the user authored the whole
        // document, so it is written verbatim.
        if let Some(text) = config_json.as_deref() {
            persist_qoder_settings(&agent_env, text)?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::OpenCode {
        if let Some(raw) = config_json.as_deref() {
            persist_opencode_config_text(&agent_env, raw)?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Cline {
        if let Some(raw) = config_json.as_deref() {
            persist_cline_local_config(&agent_env, Some(raw))?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Antigravity {
        if let Some(raw) = config_json.as_deref() {
            let path = native_path_for_write(
                agent_type,
                agent_local_config_path(agent_type, &agent_env),
            )?;
            persist_antigravity_settings(&path, raw)?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    // Claude Code, Gemini, OpenClaw — write config JSON to local file without merging env
    let local_patch_value = config_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    let local_patch_json = serde_json::to_string(&local_patch_value)
        .map_err(|e| AcpError::protocol(format!("serialize local patch failed: {e}")))?;
    persist_agent_local_config_json(agent_type, &agent_env, Some(local_patch_json.as_str()))?;
    emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
    Ok(())
}

/// `acp_update_agent_config_core` (native config file write) followed by a
/// staleness refresh. Shared by the Tauri command and the web handler; returns
/// the count of running sessions left on stale config.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_update_agent_config_and_refresh(
    agent_type: AgentType,
    config_json: Option<String>,
    system_instructions_content: Option<String>,
    system_instructions_file_path: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    codex_config_toml_baseline: Option<String>,
    codex_model_catalog: Option<String>,
    codex_sandbox: Option<CodexSandboxStructuredConfig>,
    grok_config_toml: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
    cursor_cli_config_json: Option<String>,
    cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_config_core(
        agent_type,
        config_json,
        system_instructions_content,
        system_instructions_file_path,
        codex_auth_json,
        codex_config_toml,
        codex_config_toml_baseline,
        codex_model_catalog,
        codex_sandbox,
        grok_config_toml,
        grok_structured,
        cursor_cli_config_json,
        cursor_structured,
        db,
        emitter,
    )
    .await?;
    Ok(refresh_config_staleness(manager, db, data_dir, &[agent_type], ConfigStaleKind::AgentConfig).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_config(
    agent_type: AgentType,
    config_json: Option<String>,
    system_instructions_content: Option<String>,
    system_instructions_file_path: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    codex_config_toml_baseline: Option<String>,
    codex_model_catalog: Option<String>,
    codex_sandbox: Option<CodexSandboxStructuredConfig>,
    grok_config_toml: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
    cursor_cli_config_json: Option<String>,
    cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_agent_config_and_refresh(
        agent_type,
        config_json,
        system_instructions_content,
        system_instructions_file_path,
        codex_auth_json,
        codex_config_toml,
        codex_config_toml_baseline,
        codex_model_catalog,
        codex_sandbox,
        grok_config_toml,
        grok_structured,
        cursor_cli_config_json,
        cursor_structured,
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}

/// Keep the `/model` picker ids of an unbound Claude agent. Desktop command;
/// the web handler calls `acp_update_claude_model_picker_core` directly.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_update_claude_model_picker(
    models: Vec<String>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    acp_update_claude_model_picker_core(models, &db, &manager, &app_data_dir).await
}

#[codeg_macros::boxed_async]
pub async fn acp_reorder_agents_core(
    agent_types: &[AgentType],
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    if agent_types.is_empty() {
        return Ok(());
    }
    agent_setting_service::reorder(&db.conn, agent_types)
        .await
        .map_err(|e| {
            let message = e.to_string();
            if message.contains("database or disk is full") || message.contains("(code: 13)") {
                AcpError::protocol("无法保存排序：数据库可写空间不足。请释放磁盘空间后重试。")
            } else {
                AcpError::protocol(message)
            }
        })?;
    emit_acp_agents_updated(emitter, "agent_reordered", None);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_reorder_agents(
    agent_types: Vec<AgentType>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_reorder_agents_core(&agent_types, &db, &emitter).await
}

/// The plugins OpenCode's global config declares (`plugins`, plus 1.x
/// `plugin` entries). OpenCode 2 installs package plugins itself when a
/// session starts, so this lists declarations; it checks no cache.
pub async fn opencode_list_plugins_core() -> Result<PluginList, AcpError> {
    opencode_plugins::list_plugins().map_err(AcpError::Protocol)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_list_plugins() -> Result<PluginList, AcpError> {
    opencode_list_plugins_core().await
}

#[codeg_macros::boxed_async]
pub async fn opencode_provider_catalog_core(
    data_dir: &Path,
    force_refresh: bool,
) -> Vec<crate::acp::opencode_catalog::CatalogProvider> {
    crate::acp::opencode_catalog::provider_catalog(data_dir, force_refresh).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_provider_catalog(
    force_refresh: Option<bool>,
    app_handle: tauri::AppHandle,
) -> Result<Vec<crate::acp::opencode_catalog::CatalogProvider>, AcpError> {
    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."));
    Ok(opencode_provider_catalog_core(&data_dir, force_refresh.unwrap_or(false)).await)
}

/// The official codex model catalog (full `ModelInfo` entries), sourced at
/// runtime from the codex codeg actually launches (cache + bundled fallback),
/// used by the settings editor for the official list, "quick-add official", and
/// as the clone template for custom entries' heavy required fields.
#[codeg_macros::boxed_async]
pub async fn codex_bundled_catalog_core(force_refresh: bool) -> Vec<serde_json::Value> {
    crate::acp::codex_catalog_source::runtime_catalog(force_refresh).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn codex_bundled_catalog(
    force_refresh: Option<bool>,
) -> Result<Vec<serde_json::Value>, AcpError> {
    Ok(codex_bundled_catalog_core(force_refresh.unwrap_or(false)).await)
}

/// Declare `spec` in OpenCode's `plugins`; OpenCode installs a package plugin
/// the next time a session starts.
pub async fn opencode_add_plugin_core(spec: String) -> Result<PluginList, AcpError> {
    opencode_plugins::add_plugin(&spec).map_err(AcpError::Protocol)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_add_plugin(spec: String) -> Result<PluginList, AcpError> {
    opencode_add_plugin_core(spec).await
}

/// Remove every declaration of `spec` from OpenCode's plugin lists.
pub async fn opencode_remove_plugin_core(spec: String) -> Result<PluginList, AcpError> {
    opencode_plugins::remove_plugin(&spec).map_err(AcpError::Protocol)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_remove_plugin(spec: String) -> Result<PluginList, AcpError> {
    opencode_remove_plugin_core(spec).await
}
