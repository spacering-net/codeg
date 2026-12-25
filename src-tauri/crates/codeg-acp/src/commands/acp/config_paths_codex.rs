//! Codex's native config: auth.json, config.toml projection, model catalog source, sandbox / approval settings.

use super::*;

/// `<CODEX_HOME>/auth.json` of the Codex launched with `env`.
pub(super) fn load_codex_auth_json_raw(env: &BTreeMap<String, String>) -> Option<String> {
    fs::read_to_string(agent_native_home(AgentType::Codex, env)?.join("auth.json")).ok()
}

/// `<CODEX_HOME>/config.toml` of the Codex launched with `env`.
pub(super) fn load_codex_config_toml_raw(env: &BTreeMap<String, String>) -> Option<String> {
    fs::read_to_string(agent_native_home(AgentType::Codex, env)?.join("config.toml")).ok()
}

/// Read the compact codex model-catalog *source* sidecar (written next to the
/// generated catalog) so the structured editor can round-trip the list in
/// api-key mode, where no DB provider owns it.
pub(super) fn load_codex_model_catalog_source_raw(env: &BTreeMap<String, String>) -> Option<String> {
    let home = agent_native_home(AgentType::Codex, env)?;
    // 1. codeg's own source sidecar → an exact, byte-stable round-trip.
    if let Ok(raw) = fs::read_to_string(home.join(crate::acp::codex_model_catalog::SOURCE_REL)) {
        return Some(raw);
    }
    // 2. No sidecar: adopt a pre-existing `model_catalog_json` the user (or an
    //    older codeg) wrote by hand, so the editor shows those models instead of
    //    appearing empty — and the next save reproduces them rather than dropping
    //    the reference.
    let user_home = crate::acp::file_system_runtime::child_home_dir(env);
    import_existing_codex_catalog_source(&home, user_home.as_deref())
}

/// Resolve a `model_catalog_json` value into an absolute path the way codex does:
/// `~/…` against the home dir (`user_home`, the launched codex's; `None` when
/// it cannot be located), absolute paths verbatim, and everything else
/// relative to `CODEX_HOME`.
pub(super) fn resolve_codex_home_relative(
    value: &str,
    codex_home: &Path,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    if value == "~" {
        return user_home.map(Path::to_path_buf);
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return user_home.map(|home| home.join(rest));
    }
    let p = Path::new(value);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        Some(codex_home.join(value))
    }
}

/// Read a pre-existing `model_catalog_json` catalog referenced by
/// `~/.codex/config.toml` and project it into codeg's compact source shape.
/// Returns `None` when there is no reference, the file is missing/oversized/not
/// valid JSON, or it yields no usable models.
pub(super) fn import_existing_codex_catalog_source(
    codex_home: &Path,
    user_home: Option<&Path>,
) -> Option<String> {
    let toml_value = fs::read_to_string(codex_home.join("config.toml"))
        .ok()?
        .parse::<toml::Value>()
        .ok()?;
    let rel = toml_value
        .get("model_catalog_json")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let catalog_path = resolve_codex_home_relative(rel, codex_home, user_home)?;
    // Guard against pathological files (the shape is a small models array).
    let meta = fs::metadata(&catalog_path).ok()?;
    if meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    let catalog: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&catalog_path).ok()?).ok()?;

    let root_model = toml_value.get("model").and_then(toml::Value::as_str);
    let snapshot = crate::acp::codex_catalog_source::cached_or_bundled_snapshot();
    let config = crate::acp::codex_model_catalog::import_catalog(&catalog, root_model, &snapshot);
    if crate::acp::codex_model_catalog::is_effectively_empty(&config, &snapshot) {
        return None;
    }
    serde_json::to_string(&config).ok()
}

/// Project codex `config.toml` text into the launch-relevant config map shared
/// by the settings read-back and the staleness fingerprint. Pure (no I/O) so it
/// is unit-testable; [`load_codex_local_config_json`] is the on-disk wrapper
/// that also folds in the api key from `auth.json`.
///
/// `apiBaseUrl` / `model` / `env` mirror back into the codex runtime env via
/// [`build_runtime_env_from_setting`] (they map to `OPENAI_*`); `modelProvider`
/// deliberately does NOT (it is not an `AgentRuntimeConfig` field). It is still
/// included so a provider switch is visible to the fingerprint even when the
/// resolved `base_url` is unchanged — two providers can share one endpoint yet
/// differ in `wire_api` / auth. Before codex-acp 1.0.1 this was caught only
/// incidentally by the injected `MODEL_PROVIDER` launch env; that injection is
/// gone now that resume reads `model_provider` from config.toml (#224), so the
/// fingerprint must carry the name itself.
pub(super) fn codex_config_projection_from_toml(raw_toml: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut merged = serde_json::Map::new();
    let Ok(value) = raw_toml.parse::<toml::Value>() else {
        return merged;
    };

    if let Some(model) = value
        .get("model")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        merged.insert(
            "model".to_string(),
            serde_json::Value::String(model.to_string()),
        );
    }

    let model_provider = value
        .get("model_provider")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string);

    if let Some(provider) = &model_provider {
        merged.insert(
            "modelProvider".to_string(),
            serde_json::Value::String(provider.clone()),
        );
    }

    let mut api_base_url: Option<String> = None;
    if let Some(provider) = &model_provider {
        api_base_url = value
            .get("model_providers")
            .and_then(|table| table.get(provider.as_str()))
            .and_then(|table| table.get("base_url"))
            .and_then(|item| item.as_str())
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string);
    }
    if api_base_url.is_none() {
        api_base_url = value
            .get("model_providers")
            .and_then(|table| table.as_table())
            .and_then(|providers| {
                providers.values().find_map(|item| {
                    item.get("base_url")
                        .and_then(|base| base.as_str())
                        .map(str::trim)
                        .filter(|base| !base.is_empty())
                        .map(str::to_string)
                })
            });
    }
    if let Some(base_url) = api_base_url {
        merged.insert(
            "apiBaseUrl".to_string(),
            serde_json::Value::String(base_url),
        );
    }

    if let Some(env) = value.get("env").and_then(|item| item.as_table()) {
        let mut env_map = serde_json::Map::new();
        for (key, item) in env {
            let Some(raw) = item.as_str() else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            env_map.insert(
                key.to_string(),
                serde_json::Value::String(trimmed.to_string()),
            );
        }
        if !env_map.is_empty() {
            merged.insert("env".to_string(), serde_json::Value::Object(env_map));
        }
    }

    // `[features].default_mode_request_user_input` — the flag that lets codex
    // call `request_user_input` outside Plan mode, i.e. whether codeg's
    // question cards can appear in an ordinary turn at all
    // (openai/codex#24750). Feature flags are resolved when the thread is
    // created, so flipping this only reaches a session that starts afterwards;
    // folding it into the fingerprint is what tells the user their RUNNING
    // sessions need a restart. Same false-is-default rule as the sandbox keys
    // below: absent and `false` both stay out, so a config nobody touched keeps
    // its historical fingerprint.
    if value
        .get("features")
        .and_then(|table| table.get("default_mode_request_user_input"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
    {
        merged.insert(
            "defaultModeRequestUserInput".to_string(),
            serde_json::Value::Bool(true),
        );
    }

    // Sandbox / approval keys. codex reads these when a thread is created
    // (`thread/start`), never mid-session, so a panel edit must mark running
    // sessions restart-required — and the fingerprint is the only channel that
    // does that. Like `modelProvider` above, they deliberately do NOT mirror
    // into the runtime env; `AgentRuntimeConfig` simply ignores them (it has no
    // `deny_unknown_fields`). Only non-default values are folded in so an
    // untouched config keeps its historical fingerprint.
    let sandbox = parse_codex_sandbox_settings(raw_toml);
    if let Some(policy) = sandbox.approval_policy {
        merged.insert(
            "approvalPolicy".to_string(),
            serde_json::Value::String(policy),
        );
    }
    if let Some(granular) = sandbox.granular {
        if let Ok(value) = serde_json::to_value(granular) {
            merged.insert("approvalGranular".to_string(), value);
        }
    }
    if let Some(mode) = sandbox.sandbox_mode {
        merged.insert("sandboxMode".to_string(), serde_json::Value::String(mode));
    }
    let ws = sandbox.workspace_write;
    if !ws.writable_roots.is_empty()
        || ws.network_access
        || ws.exclude_tmpdir_env_var
        || ws.exclude_slash_tmp
    {
        if let Ok(value) = serde_json::to_value(&ws) {
            merged.insert("sandboxWorkspaceWrite".to_string(), value);
        }
    }

    merged
}

pub(super) fn load_codex_local_config_json(env: &BTreeMap<String, String>) -> Option<String> {
    let mut merged = match load_codex_config_toml_raw(env) {
        Some(raw_toml) => codex_config_projection_from_toml(&raw_toml),
        None => serde_json::Map::new(),
    };

    if let Some(raw_auth) = load_codex_auth_json_raw(env) {
        if let Ok(auth) = serde_json::from_str::<serde_json::Value>(&raw_auth) {
            if let Some(api_key) = auth
                .get("OPENAI_API_KEY")
                .and_then(|item| item.as_str())
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                merged.insert(
                    "apiKey".to_string(),
                    serde_json::Value::String(api_key.to_string()),
                );
            }
        }
    }

    if merged.is_empty() {
        return None;
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(merged)).ok()
}

/// The plain-string `approval_policy` values codex accepts.
/// `AskForApproval` also has a `Granular(GranularApprovalConfig)` variant, which
/// is a TOML *table* rather than a string and is handled separately.
pub(super) const CODEX_APPROVAL_POLICIES: &[&str] = &["on-request", "never"];

/// The string `approval_policy` codex retired: from 0.160 at the latest, a
/// config.toml carrying it makes codex refuse to load the config at all
/// ("approval_policy = \"untrusted\" is no longer supported; remove this
/// setting"), so no Codex session starts — in codeg or in the Codex CLI.
/// Still READ, so the panel can show the value it found and say it has to go;
/// never written.
pub(super) const CODEX_RETIRED_APPROVAL_POLICY: &str = "untrusted";

/// `SandboxMode` — the complete upstream vocabulary.
pub(super) const CODEX_SANDBOX_MODES: &[&str] = &["read-only", "workspace-write", "danger-full-access"];

/// Parse the sandbox / approval keys backing the Codex panel's structured
/// controls from a raw `~/.codex/config.toml`. Read-only; uses the `toml` crate
/// so inline tables (`approval_policy = { granular = { … } }`), dotted keys and
/// arrays all read correctly. A malformed file yields defaults — the panel then
/// shows "unset" and the raw editor below it is where the user fixes the syntax.
pub(super) fn parse_codex_sandbox_settings(raw_toml: &str) -> CodexSandboxSettings {
    let Ok(table) = raw_toml.parse::<toml::Table>() else {
        return CodexSandboxSettings::default();
    };

    // `approval_policy` is an externally tagged enum: a bare string for the unit
    // variants, or a single-key table for `granular`. `on-failure` is a serde
    // alias of `on-request` upstream, so it is folded here rather than shown as
    // a fourth option the panel would have to round-trip.
    let approval_item = table.get("approval_policy");
    let approval_policy = approval_item
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .map(|value| match value {
            "on-failure" => "on-request",
            other => other,
        })
        .filter(|value| {
            CODEX_APPROVAL_POLICIES.contains(value) || *value == CODEX_RETIRED_APPROVAL_POLICY
        })
        .map(str::to_string);
    let granular = approval_item
        .and_then(toml::Value::as_table)
        .and_then(|policy| policy.get("granular"))
        .and_then(toml::Value::as_table)
        .map(|granular| {
            let flag = |key: &str| {
                granular
                    .get(key)
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false)
            };
            CodexGranularApproval {
                sandbox_approval: flag("sandbox_approval"),
                rules: flag("rules"),
                skill_approval: flag("skill_approval"),
                request_permissions: flag("request_permissions"),
                mcp_elicitations: flag("mcp_elicitations"),
            }
        });

    let sandbox_mode = table
        .get("sandbox_mode")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|value| CODEX_SANDBOX_MODES.contains(value))
        .map(str::to_string);

    let ws = table
        .get("sandbox_workspace_write")
        .and_then(toml::Value::as_table);
    let ws_flag = |key: &str| {
        ws.and_then(|t| t.get(key))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    };
    let writable_roots = ws
        .and_then(|t| t.get("writable_roots"))
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    CodexSandboxSettings {
        approval_policy,
        granular,
        sandbox_mode,
        workspace_write: CodexWorkspaceWrite {
            writable_roots,
            network_access: ws_flag("network_access"),
            exclude_tmpdir_env_var: ws_flag("exclude_tmpdir_env_var"),
            exclude_slash_tmp: ws_flag("exclude_slash_tmp"),
        },
        shadowed_by_default_permissions: table.contains_key("default_permissions"),
        has_permissions_table: table
            .get("permissions")
            .and_then(toml::Value::as_table)
            .is_some_and(|profiles| !profiles.is_empty()),
    }
}

/// A `writable_roots` entry codex will accept as-is. Upstream types the field as
/// `AbsolutePathBuf`, but a relative entry does NOT error — it is resolved
/// against `CODEX_HOME`, so `"rel/dir"` silently becomes `~/.codex/rel/dir`.
/// Rejecting it here is the only way the user learns their path was not what
/// they meant. Both POSIX (`/x`) and Windows (`C:\x`, `\\server\share`) shapes
/// are accepted regardless of the host, since the config file is portable.
pub(super) fn is_absolute_config_path(value: &str) -> bool {
    let value = value.trim();
    if value.starts_with('/') || value.starts_with("\\\\") {
        return true;
    }
    let mut chars = value.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(drive), Some(':'), Some('\\' | '/')) => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Apply the Codex panel's sandbox / approval PATCH to the raw config.toml text,
/// format-preservingly (comments and unmanaged keys are kept). Values are
/// validated against the upstream vocabularies first, so a UI bug can never
/// write a config codex refuses to load.
///
/// Only the fields the patch actually carries are touched — see
/// [`CodexSandboxStructuredConfig`] for why that matters. Within a carried
/// field the removal rules match codex's own defaults: an unset approval/sandbox
/// drops its key; a `false` flag or empty `writable_roots` drops that key; and a
/// `[sandbox_workspace_write]` left with no keys at all drops the section.
pub fn apply_codex_sandbox_config(
    base_toml: &str,
    settings: &CodexSandboxStructuredConfig,
) -> Result<String, AcpError> {
    let mut doc = base_toml
        .parse::<toml_edit::Document>()
        .map_err(|e| AcpError::protocol(format!("invalid codex config.toml: {e}")))?;

    // `approval_policy` is one externally tagged key, so the preset and the
    // granular table travel together: either both absent (leave the key alone)
    // or both present with at most one carrying a value.
    let approval = settings
        .approval_policy
        .as_ref()
        .map(|policy| policy.as_deref());
    let granular = settings.granular;
    if approval.is_some() || granular.is_some() {
        let preset = approval.flatten();
        let granular = granular.flatten();
        if preset.is_some() && granular.is_some() {
            return Err(AcpError::protocol(
                "approval_policy cannot be both a preset and a granular table",
            ));
        }
        match (preset, granular) {
            (Some(policy), _) => {
                let policy = policy.trim();
                if !CODEX_APPROVAL_POLICIES.contains(&policy) {
                    return Err(AcpError::protocol(
                        if policy == CODEX_RETIRED_APPROVAL_POLICY {
                            "codex no longer accepts approval_policy = \"untrusted\": \
                             it refuses to start with it"
                                .to_string()
                        } else {
                            format!("unsupported codex approval_policy: {policy}")
                        },
                    ));
                }
                // Assigning a value over an existing `[approval_policy.granular]`
                // table replaces the whole item, which is what switching away
                // from granular must do — an emptied table would fail to
                // deserialize.
                doc["approval_policy"] = toml_edit::value(policy);
            }
            (None, Some(granular)) => {
                // All five keys are always written: `sandbox_approval`, `rules`
                // and `mcp_elicitations` have no upstream default, so a partial
                // table makes codex refuse to load the config.
                let mut table = toml_edit::Table::new();
                table.insert(
                    "sandbox_approval",
                    toml_edit::value(granular.sandbox_approval),
                );
                table.insert("rules", toml_edit::value(granular.rules));
                table.insert("skill_approval", toml_edit::value(granular.skill_approval));
                table.insert(
                    "request_permissions",
                    toml_edit::value(granular.request_permissions),
                );
                table.insert(
                    "mcp_elicitations",
                    toml_edit::value(granular.mcp_elicitations),
                );
                let mut parent = toml_edit::Table::new();
                parent.insert("granular", toml_edit::Item::Table(table));
                doc["approval_policy"] = toml_edit::Item::Table(parent);
            }
            (None, None) => {
                doc.remove("approval_policy");
            }
        }
    }

    if let Some(mode) = settings.sandbox_mode.as_ref() {
        match mode.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            Some(mode) => {
                if !CODEX_SANDBOX_MODES.contains(&mode) {
                    return Err(AcpError::protocol(format!(
                        "unsupported codex sandbox_mode: {mode}"
                    )));
                }
                doc["sandbox_mode"] = toml_edit::value(mode);
            }
            None => {
                doc.remove("sandbox_mode");
            }
        }
    }

    let roots = match settings.writable_roots.as_ref() {
        Some(roots) => {
            let roots: Vec<String> = roots
                .iter()
                .map(|root| root.trim().to_string())
                .filter(|root| !root.is_empty())
                .collect();
            if let Some(bad) = roots.iter().find(|root| !is_absolute_config_path(root)) {
                return Err(AcpError::protocol(format!(
                    "writable_roots entries must be absolute paths (codex resolves relative entries against CODEX_HOME): {bad}"
                )));
            }
            Some(roots)
        }
        None => None,
    };
    let ws_flags = [
        ("network_access", settings.network_access),
        ("exclude_tmpdir_env_var", settings.exclude_tmpdir_env_var),
        ("exclude_slash_tmp", settings.exclude_slash_tmp),
    ];
    if roots.is_some() || ws_flags.iter().any(|(_, flag)| flag.is_some()) {
        let item = &mut doc["sandbox_workspace_write"];
        if item.is_none() {
            *item = toml_edit::Item::Table(toml_edit::Table::new());
        } else if item.as_table_like_mut().is_none() {
            return Err(AcpError::protocol(
                "cannot set [sandbox_workspace_write]: it exists but is not a table",
            ));
        }
        if let Some(table) = item.as_table_like_mut() {
            if let Some(roots) = roots {
                if roots.is_empty() {
                    table.remove("writable_roots");
                } else {
                    let mut array = toml_edit::Array::new();
                    for root in &roots {
                        array.push(root.as_str());
                    }
                    table.insert("writable_roots", toml_edit::value(array));
                }
            }
            for (key, flag) in ws_flags {
                match flag {
                    Some(true) => {
                        table.insert(key, toml_edit::value(true));
                    }
                    // `false` is codex's own default for every flag here, so
                    // removing the key and writing `= false` are equivalent —
                    // removing keeps the file minimal.
                    Some(false) => {
                        table.remove(key);
                    }
                    None => {}
                }
            }
        }
        // Prune a section the patch just emptied — including one that was
        // already empty in the base — so no bare `[sandbox_workspace_write]`
        // header is left behind.
        if doc
            .get("sandbox_workspace_write")
            .and_then(|item| item.as_table_like())
            .is_some_and(|table| table.is_empty())
        {
            doc.remove("sandbox_workspace_write");
        }
    }

    Ok(doc.to_string())
}

/// The model providers Codex's managed policy allows: `allowed_model_providers`
/// in the managed `requirements.toml` Codex reads, from the system file
/// (`/etc/codex/requirements.toml`, `%ProgramData%\OpenAI\Codex\requirements.toml`
/// on Windows) and, on macOS, an administrator's forced preference
/// (`com.openai.codex`, `requirements_toml_base64`), which Codex layers over
/// the system file (`load_requirements_from_sources`: a later layer's key
/// wins). `None` when neither lists them. The requirements a ChatGPT
/// workspace delivers from the cloud aren't read: Codex keeps them only in a
/// signed cache of the signed-in account's own.
pub(super) fn codex_managed_allowed_providers() -> Option<Vec<String>> {
    let system = fs::read_to_string(codex_system_requirements_path()).ok();
    let forced = codex_forced_requirements();
    forced
        .as_deref()
        .and_then(allowed_model_providers)
        .or_else(|| system.as_deref().and_then(allowed_model_providers))
}

/// `allowed_model_providers` of a `requirements.toml`, if it has one.
pub(super) fn allowed_model_providers(raw: &str) -> Option<Vec<String>> {
    let table = raw.parse::<toml::Table>().ok()?;
    let list = table.get("allowed_model_providers")?.as_array()?;
    Some(
        list.iter()
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

fn codex_system_requirements_path() -> PathBuf {
    if cfg!(windows) {
        let program_data = std::env::var_os("ProgramData")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        program_data
            .join("OpenAI")
            .join("Codex")
            .join("requirements.toml")
    } else {
        PathBuf::from("/etc/codex/requirements.toml")
    }
}

/// The `requirements.toml` a macOS administrator forces on Codex through a
/// configuration profile: the managed preferences of `com.openai.codex`, the
/// user's over the computer's, as `CFPreferences` reads a forced value.
/// `plutil` runs only when such a profile is installed.
#[cfg(target_os = "macos")]
fn codex_forced_requirements() -> Option<String> {
    use base64::Engine;

    const MANAGED: &str = "/Library/Managed Preferences";
    const PLIST: &str = "com.openai.codex.plist";
    let user = std::env::var("USER").ok().filter(|user| !user.is_empty());
    let mut plists: Vec<PathBuf> = user
        .map(|user| Path::new(MANAGED).join(user).join(PLIST))
        .into_iter()
        .collect();
    plists.push(Path::new(MANAGED).join(PLIST));
    plists
        .into_iter()
        .filter(|plist| plist.is_file())
        .find_map(|plist| {
            let output = crate::process::std_command("/usr/bin/plutil")
                .args(["-extract", "requirements_toml_base64", "raw", "-o", "-"])
                .arg(&plist)
                .stderr(std::process::Stdio::null())
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let encoded: String = String::from_utf8_lossy(&output.stdout)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()?;
            String::from_utf8(decoded).ok()
        })
}

#[cfg(not(target_os = "macos"))]
fn codex_forced_requirements() -> Option<String> {
    None
}
