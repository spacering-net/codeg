//! Agent settings: list / status, env and config saves, config fingerprints.
//! What it answers holds no key: credentials are masked, and a mask that comes
//! back stands for the stored one ([`crate::sources::mask`]).

use super::*;
use crate::app_error::AppCommandError;
use crate::sources::mask::{
    mask, mask_env, mask_text, secret_shown_as, unmask, unmask_env, unmask_text,
};

/// Keep the `/model` picker ids of Claude Code's own settings
/// ([`crate::acp::claude_model_picker`]); none clears them.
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
/// differ from. A source of a model provider keeps its own ids, in its model
/// JSON.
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
    // picker (a model the provider's gateway serves).
    ("customOption", "ANTHROPIC_CUSTOM_MODEL_OPTION"),
    ("customOptionName", "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
    (
        "customOptionDescription",
        "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
    ),
];

/// The env variables a source's model value for its provider sets, in the
/// agent's own format. Every variable the agent reads a model from is there:
/// `Some` means "set", `None` "clear", so that nothing left in the env stands
/// in for a value the source leaves out.
///
/// - Claude: returns one entry per `CLAUDE_MODEL_KEY_MAP` row — the six
///   ANTHROPIC_*_MODEL fields plus the ANTHROPIC_CUSTOM_MODEL_OPTION trio. Each
///   entry is `None` when the provider's JSON omits that key or has an empty
///   value.
/// - Gemini: returns `GEMINI_MODEL`.
/// - DeepSeek: returns `DEEPSEEK_ACP_MODEL`.
/// - Antigravity: returns `AGY_ACP_DEFAULT_MODEL`.
/// - Codex: returns `OPENAI_MODEL`.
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

/// After a CLI's own settings or env were written: look again at the source
/// they make, and tell the lists.
#[codeg_macros::boxed_async]
pub async fn own_settings_changed(
    agent_type: AgentType,
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
) {
    if let Err(e) = crate::sources::own::settle(db, data_dir, emitter, agent_type).await {
        tracing::warn!(
            target: "codeg_lib::commands::acp",
            "[sources] what {agent_type} is set up with could not be read after a save: {e}"
        );
    }
    crate::sources::announce(emitter, agent_type);
}

/// [`own_settings_changed`], then flag the running sessions that started on
/// what was there before. Returns how many of those there are, for the
/// settings page's "N sessions need restart" toast.
pub(super) async fn own_settings_saved(
    agent_type: AgentType,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> usize {
    own_settings_changed(agent_type, db, data_dir, emitter).await;
    refresh_config_staleness(
        manager,
        db,
        data_dir,
        &[agent_type],
        ConfigStaleKind::AgentConfig,
    )
    .await
}

/// `acp_update_agent_env_core`, then [`own_settings_saved`]. Shared by the
/// Tauri command and the web handler.
#[codeg_macros::boxed_async]
pub async fn acp_update_agent_env_and_refresh(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_env_core(agent_type, enabled, env, db, emitter).await?;
    Ok(own_settings_saved(agent_type, db, manager, data_dir, emitter).await)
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
        let local_config_json = load_agent_local_config_json(agent_type, &overlay);
        // The launch lays the `env` of the agent's local config over the row's.
        // Not for OpenCode, whose local config is its own file (see
        // `build_runtime_env_from_setting`).
        let mut launch_env = overlay.clone();
        if let Some(local) = local_config_json
            .as_deref()
            .filter(|_| agent_type != AgentType::OpenCode)
            .and_then(|raw| serde_json::from_str::<AgentRuntimeConfig>(raw).ok())
        {
            launch_env.extend(
                local
                    .env
                    .into_iter()
                    .filter(|(_, value)| !value.trim().is_empty())
                    .map(|(key, value)| (key, value.trim().to_string())),
            );
        }
        let config_file_path = agent_local_config_path(agent_type, &overlay)
            .map(|path| path.display().to_string());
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
        // The `/model` picker ids of Claude Code's own settings; a provider
        // source's are in its model JSON.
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
        // Parsed scalar settings backing the Cursor panel's structured controls
        // (approval mode / sandbox / permission rules); an absent config file
        // still yields defaults so the panel renders its editors.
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
            host_tools_agent_mode: !crate::acp::host_tools_policy::HostToolsPolicy::from_env(
                &launch_env,
            )
            .hosts_channels(),
            env: overlay,
            config_json,
            config_file_path,
            system_instructions_file_path,
            system_instructions_content,
            codex_auth_json,
            codex_config_toml,
            codex_sandbox_settings,
            codex_model_catalog,
            hermes_config_yaml,
            grok_config_toml,
            grok_settings,
            cursor_cli_config_json,
            cursor_settings,
            claude_model_picker,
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
    Ok(agents.into_iter().map(without_keys).collect())
}

/// `agent` as it leaves the backend: every key in it masked.
pub(super) fn without_keys(agent: AcpAgentInfo) -> AcpAgentInfo {
    let text = |raw: Option<String>| raw.as_deref().map(mask_text);
    AcpAgentInfo {
        env: mask_env(&agent.env),
        config_json: if agent.agent_type == AgentType::KimiCode {
            agent.config_json.as_deref().map(mask_kimi_projection)
        } else {
            text(agent.config_json)
        },
        codex_auth_json: text(agent.codex_auth_json),
        codex_config_toml: text(agent.codex_config_toml),
        hermes_config_yaml: text(agent.hermes_config_yaml),
        grok_config_toml: text(agent.grok_config_toml),
        grok_settings: agent.grok_settings.map(|settings| GrokSettings {
            custom_api_key: settings.custom_api_key.as_deref().map(mask),
            ..settings
        }),
        cursor_cli_config_json: text(agent.cursor_cli_config_json),
        ..agent
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_agents(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<AcpAgentInfo>, AcpError> {
    acp_list_agents_core(&db).await
}

/// Save an agent's env and whether it is offered. The env is the agent's own,
/// passed to whatever source a session runs on; a source's address and key
/// are on the source.
pub async fn acp_update_agent_env_core(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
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

    let stored = agent_env_overlay_from_db(db, agent_type).await?;
    let env = unmask_env(&env, &stored).map_err(|e| AcpError::protocol(e.message))?;
    let env_json = serialize_env_map(&env)?;
    agent_setting_service::update_preferences(&db.conn, agent_type, enabled, env_json)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    emit_acp_agents_updated(emitter, "env_updated", Some(agent_type));
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_update_agent_env(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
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
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}

/// The key of `agent_type`'s own settings that its page has as `masked`: in
/// its env, or in the config files the page shows. `None` when there is none,
/// or more than one it could be.
#[codeg_macros::boxed_async]
pub async fn own_key_shown_as(
    agent_type: AgentType,
    masked: &str,
    db: &AppDatabase,
) -> Result<Option<String>, AcpError> {
    let mut env = agent_env_overlay_from_db(db, agent_type).await?;
    let texts = match agent_type {
        AgentType::Codex => vec![
            load_codex_auth_json_raw(&env),
            load_codex_config_toml_raw(&env),
        ],
        AgentType::Grok => vec![load_grok_config_toml_raw(&env)],
        AgentType::Cursor => vec![load_cursor_cli_config_raw(&env)],
        AgentType::KimiCode => vec![
            kimi_code_config_toml_path(&env).and_then(|path| fs::read_to_string(path).ok()),
        ],
        AgentType::Hermes => {
            if let Ok(raw) = fs::read_to_string(hermes_env_path()) {
                env.extend(parse_env_file(&raw));
            }
            vec![fs::read_to_string(hermes_config_yaml_path()).ok()]
        }
        _ => vec![load_agent_local_config_json(agent_type, &env)],
    };
    let texts: Vec<String> = texts.into_iter().flatten().collect();
    Ok(secret_shown_as(masked, &env, &texts))
}

/// A config text as it is to be written: its masks are the secrets of
/// `stored`, the text the page was shown.
pub(super) fn unmask_config(
    text: Option<String>,
    stored: impl FnOnce() -> Option<String>,
) -> Result<Option<String>, AcpError> {
    text.map(|text| unmask_text(&text, &stored().unwrap_or_default()))
        .transpose()
        .map_err(|e: AppCommandError| AcpError::protocol(e.message))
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
    let config_json = unmask_config(config_json, || {
        load_agent_local_config_json(agent_type, &agent_env)
    })?;

    if let Some(instructions) = system_instructions_content.as_deref() {
        persist_agent_system_instructions(
            agent_type,
            &agent_env,
            instructions,
            system_instructions_file_path.as_deref(),
        )?;
        // The instructions panel saves on its own: nothing else was sent, so
        // no native config file may be touched — the generic tail below would
        // re-serialize the agent's settings file (and refuse the save when it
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
        // `model` while it publishes a catalog). The advanced raw editor sends
        // the whole file,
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
                toml_base: unmask_config(codex_config_toml, || {
                    load_codex_config_toml_raw(&agent_env)
                })?,
                toml_baseline: unmask_config(codex_config_toml_baseline, || {
                    load_codex_config_toml_raw(&agent_env)
                })?,
                sandbox: codex_sandbox,
                auth_text: unmask_config(codex_auth_json, || {
                    load_codex_auth_json_raw(&agent_env)
                })?,
                fetch: crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            };
            commit_codex_change(&agent_env, &change).await?;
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
            let shown = || load_grok_config_toml_raw(&agent_env);
            let base = match unmask_config(grok_config_toml, shown)? {
                Some(text) => text,
                None => read_grok_config_or_empty(&agent_env)?,
            };
            let merged = match grok_structured {
                Some(mut settings) => {
                    if let Some(key) = &settings.custom_api_key {
                        let stored = parse_grok_settings(&base).custom_api_key;
                        let key = unmask("The API key", key, stored.as_deref())
                            .map_err(|e| AcpError::protocol(e.message))?;
                        settings.custom_api_key = Some(key);
                    }
                    apply_grok_structured_config(&base, &settings)?
                }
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
            let shown = || load_cursor_cli_config_raw(&agent_env);
            let base = match unmask_config(cursor_cli_config_json, shown)? {
                Some(text) => text,
                None => cursor_cli_config_to_change(&agent_env)?,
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

/// `acp_update_agent_config_core` (native config file write), then
/// [`own_settings_saved`]. Shared by the Tauri command and the web handler.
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
    Ok(own_settings_saved(agent_type, db, manager, data_dir, emitter).await)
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

/// Keep the `/model` picker ids of Claude Code's own settings. Desktop command;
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
