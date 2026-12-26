//! Kimi Code's native config.toml managed block, synthetic credential, config update.

use super::settings::{own_settings_saved, unmask_config};
use super::*;
use crate::sources::mask::{mask, mask_text, unmask};

// ---------------------------------------------------------------------------
// Kimi Code config helpers
//
// IMPORTANT — how `kimi acp` actually authenticates (reverse-engineered &
// empirically verified against @moonshot-ai/kimi-code 0.19.1; still the exact
// behaviour on 0.39.0, where the managed block + seeded token below were driven
// through a real `session/new` + `session/prompt` again):
//
// `kimi acp` gates EVERY `session/new` on an OAuth-style token: it calls
// `harnessIsAuthed`, which is true iff `~/.kimi-code/credentials/kimi-code.json`
// holds a token whose `access_token` is non-empty. It NEVER validates that token
// for the gate (no network, no signature check). API keys — whether injected via
// the `KIMI_MODEL_*` env family OR written into `config.toml` `[providers].api_key`
// — do NOT create this token, so on their own they yield `Authentication
// required`. The only advertised ACP auth method is a terminal device-code login
// (`kimi acp --login`), which requires a Kimi *subscription* account.
//
// To support plain API-key users, codeg therefore manages BOTH halves:
//   1. `config.toml` — a codeg-managed `[providers."codeg"]` + `[models."codeg-managed"]`
//      + `default_model` block that ROUTES INFERENCE to the user's API key
//      (any of the six native interface types: kimi / openai / openai_responses /
//      anthropic / google-genai / vertexai).
//   2. `credentials/kimi-code.json` — a synthetic gate token codeg seeds so the
//      ACP session opens. It is purely local: because `default_model` points at
//      the API-key provider, the managed/OAuth endpoint is never called and this
//      token is never transmitted. It carries a `_codeg_synthetic` marker so we
//      only ever remove OUR token, never a real login the user performed.
//
// The codeg-managed block is keyed by the fixed names `codeg` / `codeg-managed`
// so it is recognizable and removable without disturbing any provider/model the
// user added by hand. The raw config.toml editor is the comment/format escape
// hatch. A stale `KIMI_MODEL_*` env override would silently win over config.toml,
// so every save also clears it.
// ---------------------------------------------------------------------------

pub(super) const KIMI_MANAGED_PROVIDER: &str = "codeg";
pub(super) const KIMI_MANAGED_MODEL_ALIAS: &str = "codeg-managed";
pub(super) const KIMI_MODEL_API_KEY_ENV: &str = "KIMI_MODEL_API_KEY";
pub(super) const KIMI_MODEL_BASE_URL_ENV: &str = "KIMI_MODEL_BASE_URL";
pub(super) const KIMI_MODEL_NAME_ENV: &str = "KIMI_MODEL_NAME";
/// Sentinel `access_token` value (and `_codeg_synthetic` marker) identifying the
/// gate token codeg seeds, so we never clobber a real OAuth login.
pub(super) const KIMI_SYNTHETIC_TOKEN_ACCESS: &str = "codeg-local-gate";
/// Fallback context window for the managed model. Kimi's config schema **requires**
/// `[models.<alias>].max_context_size` to be a positive integer — omitting it makes
/// kimi discard the whole model block ("Ignored invalid config … models.codeg-managed"),
/// which leaves `default_model` dangling and every prompt ends with no reply. So we
/// always write one, defaulting to the kimi-k2 256K window when the user leaves it blank.
///
/// This deliberately does NOT track `parsers::infer_context_window_max_tokens`, which
/// puts `kimi-k3` on a 1M lane. The two answer different questions: that one reads a
/// past session's model id to draw a gauge, while this one is the budget codeg DECLARES
/// for a bring-your-own provider whose model is unknown — the managed block routes to
/// any of the six interface types, so the model behind it may be GPT or Claude, not a
/// Kimi model at all. Kimi spends the declared number rather than checking it: a live
/// run with this default reports `usage_update {size: 262144}`, so it is the
/// compaction budget, not a fact about the model. Up to 2.1.1 Kimi also turned it
/// into the request's output cap (`llm.request.maxTokens = 262144`), which an
/// OpenAI-compatible server rejects when it is above the model's own output limit.
/// From 2.2.0 it no longer sets the cap: an `openai` / `openai_responses` block
/// sends none. A `kimi` block capped output at this window minus the context in
/// use through 2.10.1, and from 2.10.2 sends the whole window
/// (`max_completion_tokens = 262144`). Users on a bigger window raise it in the
/// config panel.
pub(super) const KIMI_DEFAULT_MAX_CONTEXT_SIZE: i64 = 262_144;
/// The six native provider `type` values Kimi accepts in `[providers.<name>]`.
pub(super) const KIMI_INTERFACE_TYPES: &[&str] = &[
    "kimi",
    "openai",
    "openai_responses",
    "anthropic",
    "google-genai",
    "vertexai",
];

/// `<KIMI_CODE_HOME>/config.toml` of the Kimi launched with `env`.
pub(super) fn kimi_code_config_toml_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(agent_native_home(AgentType::KimiCode, env)?.join("config.toml"))
}

/// The synthetic-gate-token file `kimi acp` checks to decide a session is
/// authenticated (`<KIMI_CODE_HOME>/credentials/kimi-code.json`).
pub(super) fn kimi_code_credentials_token_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(
        agent_native_home(AgentType::KimiCode, env)?
            .join("credentials")
            .join("kimi-code.json"),
    )
}

/// The `[providers.<name>].env` variable Kimi reads each interface type's API key
/// from when the user picks "env sub-table" auth. `None` for vertexai, whose
/// credentials come from GCP Application Default Credentials (no inline key).
pub(super) fn kimi_provider_key_env_var(interface_type: &str) -> Option<&'static str> {
    match interface_type {
        "kimi" => Some("KIMI_API_KEY"),
        "openai" | "openai_responses" => Some("OPENAI_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "google-genai" => Some("GOOGLE_API_KEY"),
        _ => None,
    }
}

/// The resolved codeg-managed provider/model block to write into config.toml.
pub(super) struct KimiManagedSpec {
    pub(super) interface_type: String,
    pub(super) base_url: Option<String>,
    /// Direct `api_key` field (when the user picks "direct key" auth).
    pub(super) api_key: Option<String>,
    /// `[providers.codeg.env]` sub-table entries — the env-sub-table API key, or
    /// Vertex's `GOOGLE_CLOUD_PROJECT` / `GOOGLE_CLOUD_LOCATION`.
    pub(super) env: BTreeMap<String, String>,
    pub(super) model: String,
    pub(super) max_context_size: Option<i64>,
    /// `[models.<alias>].capabilities`: [`KIMI_BASE_CAPABILITIES`], after
    /// `thinking` or `always_thinking` when reasoning is on.
    pub(super) capabilities: Vec<String>,
    /// `[models.<alias>].support_efforts` — the reasoning levels the composer's
    /// Thinking picker offers. Empty ⇒ omit (kimi degrades to an Off/On toggle).
    pub(super) support_efforts: Vec<String>,
    /// `[models.<alias>].default_effort`. Only written when it is one of
    /// `support_efforts`; kimi otherwise falls back to the middle entry anyway.
    pub(super) default_effort: Option<String>,
}

/// Input modalities declared on the managed model whatever the reasoning
/// setting, after any thinking capability.
///
/// Kimi ORs a declared capability with what it detects for the model name, so
/// declaring these changes nothing for a model it recognizes and adds no
/// Thinking picker. Through 2.10.0 an absent `capabilities` key let a prompt
/// image through to any model; from 2.10.1 an image reaches only a model with
/// `image_in`, and one Kimi does not recognize gets "[image omitted: …]"
/// instead (see the 2.10.1 note in `acp::registry`). `tool_use` mirrors kimi's
/// own `capabilitiesForModel`, which defaults it on
/// (`model.supportsToolUse ?? true`). Users who need a narrower set can
/// hand-edit config.toml.
pub(super) const KIMI_BASE_CAPABILITIES: &[&str] = &["image_in", "video_in", "tool_use"];
/// Capability that makes kimi advertise the Thinking picker over ACP at all
/// (`supportsThinking` = capabilities ∋ thinking | always_thinking).
pub(super) const KIMI_CAPABILITY_THINKING: &str = "thinking";
/// Same, but kimi drops the `Off` row: the model cannot stop reasoning.
pub(super) const KIMI_CAPABILITY_ALWAYS_THINKING: &str = "always_thinking";

/// Upsert (`Some`) or remove (`None`) the codeg-managed `[providers.codeg]` +
/// `[models.codeg-managed]` block in a parsed config.toml document, preserving
/// every other section the user authored. Removal also resets `default_model`
/// only when it points at our managed alias.
pub(super) fn apply_kimi_managed_block(
    toml_value: &mut toml::Value,
    spec: Option<&KimiManagedSpec>,
) -> Result<(), AcpError> {
    let table = toml_value
        .as_table_mut()
        .ok_or_else(|| AcpError::protocol("kimi config root must be a TOML table"))?;
    match spec {
        Some(spec) => {
            let providers = table
                .entry("providers".to_string())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !providers.is_table() {
                *providers = toml::Value::Table(toml::map::Map::new());
            }
            let providers = providers.as_table_mut().expect("providers set to table");
            let mut provider_table = toml::map::Map::new();
            provider_table.insert(
                "type".to_string(),
                toml::Value::String(spec.interface_type.clone()),
            );
            if let Some(url) = spec.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                provider_table.insert("base_url".to_string(), toml::Value::String(url.to_string()));
            }
            if let Some(key) = spec.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                provider_table.insert("api_key".to_string(), toml::Value::String(key.to_string()));
            }
            if !spec.env.is_empty() {
                let mut env_table = toml::map::Map::new();
                for (k, v) in &spec.env {
                    let trimmed = v.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    env_table.insert(k.clone(), toml::Value::String(trimmed.to_string()));
                }
                if !env_table.is_empty() {
                    provider_table.insert("env".to_string(), toml::Value::Table(env_table));
                }
            }
            providers.insert(
                KIMI_MANAGED_PROVIDER.to_string(),
                toml::Value::Table(provider_table),
            );

            let models = table
                .entry("models".to_string())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !models.is_table() {
                *models = toml::Value::Table(toml::map::Map::new());
            }
            let models = models.as_table_mut().expect("models set to table");
            let mut model_table = toml::map::Map::new();
            model_table.insert(
                "provider".to_string(),
                toml::Value::String(KIMI_MANAGED_PROVIDER.to_string()),
            );
            model_table.insert("model".to_string(), toml::Value::String(spec.model.clone()));
            // Always emit a positive `max_context_size`: kimi's schema requires it and
            // silently drops the entire model block otherwise (→ empty turns). Fall back
            // to the default window when the user did not specify one.
            let ctx = spec
                .max_context_size
                .filter(|c| *c > 0)
                .unwrap_or(KIMI_DEFAULT_MAX_CONTEXT_SIZE);
            model_table.insert("max_context_size".to_string(), toml::Value::Integer(ctx));
            // Reasoning metadata. `support_efforts` and `default_effort` are
            // omitted when reasoning is off (kimi reads an absent
            // `support_efforts` as "no effort levels"); `capabilities` is empty
            // only for a spec built by hand.
            if !spec.capabilities.is_empty() {
                model_table.insert(
                    "capabilities".to_string(),
                    toml::Value::Array(
                        spec.capabilities
                            .iter()
                            .map(|c| toml::Value::String(c.clone()))
                            .collect(),
                    ),
                );
            }
            if !spec.support_efforts.is_empty() {
                model_table.insert(
                    "support_efforts".to_string(),
                    toml::Value::Array(
                        spec.support_efforts
                            .iter()
                            .map(|e| toml::Value::String(e.clone()))
                            .collect(),
                    ),
                );
            }
            if let Some(effort) = &spec.default_effort {
                model_table.insert(
                    "default_effort".to_string(),
                    toml::Value::String(effort.clone()),
                );
            }
            models.insert(
                KIMI_MANAGED_MODEL_ALIAS.to_string(),
                toml::Value::Table(model_table),
            );

            table.insert(
                "default_model".to_string(),
                toml::Value::String(KIMI_MANAGED_MODEL_ALIAS.to_string()),
            );
        }
        None => {
            let providers_empty = if let Some(providers) =
                table.get_mut("providers").and_then(toml::Value::as_table_mut)
            {
                providers.remove(KIMI_MANAGED_PROVIDER);
                providers.is_empty()
            } else {
                false
            };
            if providers_empty {
                table.remove("providers");
            }
            let models_empty = if let Some(models) =
                table.get_mut("models").and_then(toml::Value::as_table_mut)
            {
                models.remove(KIMI_MANAGED_MODEL_ALIAS);
                models.is_empty()
            } else {
                false
            };
            if models_empty {
                table.remove("models");
            }
            if table.get("default_model").and_then(toml::Value::as_str) == Some(KIMI_MANAGED_MODEL_ALIAS)
            {
                table.remove("default_model");
            }
        }
    }
    Ok(())
}

/// Read-modify-write `config.toml`, upserting (`Some`) or clearing (`None`) the
/// codeg-managed block. A clear on a non-existent file is a no-op (never creates
/// an empty file). Reuses the existing `toml` crate: data in other sections is
/// preserved; comments/formatting are not (the raw editor covers that). A file
/// that isn't TOML refuses the save; the raw editor is where it is mended.
pub(super) fn mutate_kimi_config_toml(
    env: &BTreeMap<String, String>,
    spec: Option<&KimiManagedSpec>,
) -> Result<(), AcpError> {
    let path = native_path_for_write(AgentType::KimiCode, kimi_code_config_toml_path(env))?;
    if spec.is_none() && !path.exists() {
        return Ok(());
    }
    let text = text_to_change(&path)?;
    let table = toml::from_str::<toml::Table>(&text)
        .map_err(|e| not_changed(&path, "valid TOML", toml_place(&text, e.span())))?;
    let mut toml_value = toml::Value::Table(table);
    apply_kimi_managed_block(&mut toml_value, spec)?;
    let serialized = toml::to_string_pretty(&toml_value)
        .map_err(|e| AcpError::protocol(format!("serialize kimi config.toml failed: {e}")))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create kimi config directory failed: {e}")))?;
    }
    fs::write(&path, format!("{serialized}\n"))
        .map_err(|e| AcpError::protocol(format!("write kimi config.toml failed: {e}")))?;
    Ok(())
}

/// Read and parse a token file, if present and valid JSON.
pub(super) fn read_kimi_token_at(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

pub(super) fn read_kimi_token(env: &BTreeMap<String, String>) -> Option<serde_json::Value> {
    read_kimi_token_at(&kimi_code_credentials_token_path(env)?)
}

/// Whether a token document is codeg's synthetic gate token (vs a real OAuth
/// login the user performed via `kimi login`). Matches either the sentinel
/// `access_token` or the explicit `_codeg_synthetic` marker.
pub(super) fn kimi_token_is_synthetic(token: &serde_json::Value) -> bool {
    token
        .get("_codeg_synthetic")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        || token.get("access_token").and_then(serde_json::Value::as_str)
            == Some(KIMI_SYNTHETIC_TOKEN_ACCESS)
}

/// Whether a token document carries a non-empty `access_token` — i.e. would pass
/// `kimi acp`'s session gate.
pub(super) fn kimi_token_has_access(token: &serde_json::Value) -> bool {
    token
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Whether any usable credential (real or synthetic) is present.
pub(super) fn kimi_credential_present(env: &BTreeMap<String, String>) -> bool {
    read_kimi_token(env).map(|t| kimi_token_has_access(&t)).unwrap_or(false)
}

/// Whether the present credential is codeg's synthetic gate token.
pub(super) fn kimi_credential_is_synthetic(env: &BTreeMap<String, String>) -> bool {
    read_kimi_token(env)
        .map(|t| kimi_token_is_synthetic(&t))
        .unwrap_or(false)
}

/// Seed codeg's synthetic gate token at `path` so `kimi acp` treats the session
/// as authenticated. No-op (preserves) when a REAL OAuth login token is already
/// present — that already satisfies the gate and must never be clobbered.
pub(super) fn seed_kimi_synthetic_credential_at(path: &Path) -> Result<(), AcpError> {
    if let Some(existing) = read_kimi_token_at(path) {
        if kimi_token_has_access(&existing) && !kimi_token_is_synthetic(&existing) {
            return Ok(());
        }
    }
    let token = serde_json::json!({
        "access_token": KIMI_SYNTHETIC_TOKEN_ACCESS,
        "refresh_token": "",
        "expires_at": 9_999_999_999i64,
        "expires_in": 9_999_999i64,
        "scope": "",
        "token_type": "Bearer",
        "_codeg_synthetic": true,
    });
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            AcpError::protocol(format!("create kimi credentials directory failed: {e}"))
        })?;
    }
    let body = serde_json::to_string_pretty(&token)
        .map_err(|e| AcpError::protocol(format!("serialize kimi credential failed: {e}")))?;
    fs::write(path, format!("{body}\n"))
        .map_err(|e| AcpError::protocol(format!("write kimi credential failed: {e}")))?;
    Ok(())
}

pub(super) fn seed_kimi_synthetic_credential(env: &BTreeMap<String, String>) -> Result<(), AcpError> {
    seed_kimi_synthetic_credential_at(&native_path_for_write(
        AgentType::KimiCode,
        kimi_code_credentials_token_path(env),
    )?)
}

/// Remove the gate token at `path` ONLY when it is codeg's synthetic one —
/// leaving any real OAuth login the user performed untouched.
pub(super) fn remove_kimi_synthetic_credential_if_ours_at(path: &Path) -> Result<(), AcpError> {
    match read_kimi_token_at(path) {
        Some(token) if kimi_token_is_synthetic(&token) => fs::remove_file(path)
            .map_err(|e| AcpError::protocol(format!("remove kimi credential failed: {e}"))),
        _ => Ok(()),
    }
}

pub(super) fn remove_kimi_synthetic_credential_if_ours(
    env: &BTreeMap<String, String>,
) -> Result<(), AcpError> {
    remove_kimi_synthetic_credential_if_ours_at(&native_path_for_write(
        AgentType::KimiCode,
        kimi_code_credentials_token_path(env),
    )?)
}

/// Project the codeg-managed config.toml block into a flat JSON object for the
/// settings panel, plus the raw file text for the advanced editor. Uses keys
/// (`baseUrl` / `key` / `modelId`, never `apiBaseUrl` / `apiKey` / `model` /
/// `env`) that do NOT match `AgentRuntimeConfig`, so `build_runtime_env_from_setting`
/// never mirrors these file values back into the `KIMI_MODEL_*` runtime env.
pub(super) fn project_kimi_managed_config(value: &toml::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut merged = serde_json::Map::new();

    if let Some(provider) = value
        .get("providers")
        .and_then(|t| t.get(KIMI_MANAGED_PROVIDER))
        .and_then(toml::Value::as_table)
    {
        let interface_type = provider
            .get("type")
            .and_then(toml::Value::as_str)
            .map(str::to_string);
        if let Some(itype) = &interface_type {
            merged.insert(
                "interfaceType".to_string(),
                serde_json::Value::String(itype.clone()),
            );
        }
        if let Some(url) = provider
            .get("base_url")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert(
                "baseUrl".to_string(),
                serde_json::Value::String(url.to_string()),
            );
        }
        if let Some(key) = provider
            .get("api_key")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert("key".to_string(), serde_json::Value::String(key.to_string()));
            merged.insert(
                "authType".to_string(),
                serde_json::Value::String("api_key".to_string()),
            );
        }
        if let Some(env) = provider.get("env").and_then(toml::Value::as_table) {
            if let Some(project) = env.get("GOOGLE_CLOUD_PROJECT").and_then(toml::Value::as_str) {
                merged.insert(
                    "vertexProject".to_string(),
                    serde_json::Value::String(project.to_string()),
                );
            }
            if let Some(location) = env.get("GOOGLE_CLOUD_LOCATION").and_then(toml::Value::as_str) {
                merged.insert(
                    "vertexLocation".to_string(),
                    serde_json::Value::String(location.to_string()),
                );
            }
            if let Some(var) = interface_type.as_deref().and_then(kimi_provider_key_env_var) {
                if let Some(key) = env
                    .get(var)
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    merged.insert("key".to_string(), serde_json::Value::String(key.to_string()));
                    merged.insert(
                        "authType".to_string(),
                        serde_json::Value::String("env".to_string()),
                    );
                }
            }
        }
    }
    if let Some(model) = value
        .get("models")
        .and_then(|t| t.get(KIMI_MANAGED_MODEL_ALIAS))
        .and_then(toml::Value::as_table)
    {
        if let Some(model_id) = model
            .get("model")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert(
                "modelId".to_string(),
                serde_json::Value::String(model_id.to_string()),
            );
        }
        if let Some(ctx) = model.get("max_context_size").and_then(toml::Value::as_integer) {
            merged.insert(
                "maxContextSize".to_string(),
                serde_json::Value::Number(ctx.into()),
            );
        }
        // Reasoning metadata. `capabilities` round-trips so the panel can tell
        // whether reasoning is on (and whether it is the always-on flavour)
        // without re-deriving it from the effort list.
        let string_array = |key: &str| -> Option<Vec<serde_json::Value>> {
            Some(
                model
                    .get(key)?
                    .as_array()?
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| serde_json::Value::String(s.to_string()))
                    .collect(),
            )
        };
        if let Some(caps) = string_array("capabilities") {
            merged.insert("capabilities".to_string(), serde_json::Value::Array(caps));
        }
        if let Some(efforts) = string_array("support_efforts") {
            merged.insert(
                "supportEfforts".to_string(),
                serde_json::Value::Array(efforts),
            );
        }
        if let Some(effort) = model
            .get("default_effort")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert(
                "defaultEffort".to_string(),
                serde_json::Value::String(effort.to_string()),
            );
        }
    }

    let has_managed = merged.contains_key("interfaceType");
    merged.insert("hasManagedBlock".to_string(), serde_json::Value::Bool(has_managed));
    merged
}

pub(super) fn load_kimi_code_config_json(env: &BTreeMap<String, String>) -> Option<String> {
    let raw = kimi_code_config_toml_path(env).and_then(|path| fs::read_to_string(path).ok());
    let mut merged = match raw.as_deref().and_then(|text| text.parse::<toml::Value>().ok()) {
        Some(value) => project_kimi_managed_config(&value),
        None => {
            let mut m = serde_json::Map::new();
            m.insert("hasManagedBlock".to_string(), serde_json::Value::Bool(false));
            m
        }
    };
    // Surface the gate-credential state so the panel can show whether `kimi acp`
    // is currently authenticated and whether that came from codeg's synthetic
    // token or a real OAuth login.
    merged.insert(
        "credentialPresent".to_string(),
        serde_json::Value::Bool(kimi_credential_present(env)),
    );
    merged.insert(
        "credentialSynthetic".to_string(),
        serde_json::Value::Bool(kimi_credential_is_synthetic(env)),
    );
    if let Some(text) = raw {
        merged.insert("rawConfigToml".to_string(), serde_json::Value::String(text));
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(merged)).ok()
}

/// [`load_kimi_code_config_json`] as the settings page gets it: the key, and
/// the ones in the file's text, masked.
pub(super) fn mask_kimi_projection(projection: &str) -> String {
    let mut fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(projection).unwrap_or_default();
    if let Some(serde_json::Value::String(key)) = fields.get_mut("key") {
        *key = mask(key);
    }
    if let Some(serde_json::Value::String(text)) = fields.get_mut("rawConfigToml") {
        *text = mask_text(text);
    }
    serde_json::to_string_pretty(&fields).unwrap_or_default()
}

/// Put back the stored key, and the ones in the file's text, where `update`
/// has their masks.
pub(super) fn unmask_kimi_update(
    update: &mut KimiCodeConfigUpdate,
    env: &BTreeMap<String, String>,
) -> Result<(), AcpError> {
    let read = || kimi_code_config_toml_path(env).and_then(|path| fs::read_to_string(path).ok());
    if let Some(key) = update.api_key.as_deref().map(str::trim) {
        let stored = read()
            .and_then(|text| text.parse::<toml::Value>().ok())
            .and_then(|file| {
                let shown = project_kimi_managed_config(&file);
                shown.get("key")?.as_str().map(str::to_owned)
            });
        let key = unmask("The API key", key, stored.as_deref())
            .map_err(|e| AcpError::protocol(e.message))?;
        update.api_key = Some(key);
    }
    update.raw_config_toml = unmask_config(update.raw_config_toml.take(), read)?;
    Ok(())
}

/// Structured Kimi Code config update from the settings UI. `mode` is one of:
/// `apikey` — write the codeg-managed `config.toml` provider/model block AND seed
/// the synthetic gate token, so the API key actually authenticates `kimi acp`;
/// `login` — clear the managed block + remove our synthetic token so a real OAuth
/// login governs; `raw` — write a verbatim config.toml then seed the gate token.
/// Every mode also clears any stale `KIMI_MODEL_*` env override (it would
/// silently win over config.toml).
#[derive(Debug, Clone)]
pub struct KimiCodeConfigUpdate {
    pub mode: String,
    pub interface_type: Option<String>,
    pub auth_type: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub max_context_size: Option<i64>,
    pub vertex_project: Option<String>,
    pub vertex_location: Option<String>,
    pub raw_config_toml: Option<String>,
    /// Declare a thinking capability so `kimi acp` advertises its Thinking
    /// picker at all. `None`/`false` declares only [`KIMI_BASE_CAPABILITIES`]
    /// (and no picker).
    pub reasoning_enabled: Option<bool>,
    /// Use `always_thinking` instead of `thinking`, dropping the `Off` row.
    pub always_thinking: Option<bool>,
    /// The reasoning levels offered in the composer. Passed through to the
    /// provider verbatim — kimi does no client-side mapping for non-Kimi
    /// providers, so an unsupported level fails at request time, not here.
    pub support_efforts: Option<Vec<String>>,
    pub default_effort: Option<String>,
}

/// Validate + resolve a `native`-mode update into the managed block to write.
pub(super) fn build_kimi_managed_spec(update: &KimiCodeConfigUpdate) -> Result<KimiManagedSpec, AcpError> {
    let interface_type = update.interface_type.as_deref().map(str::trim).unwrap_or("");
    if !KIMI_INTERFACE_TYPES.contains(&interface_type) {
        return Err(AcpError::protocol(format!(
            "unknown kimi interface type: '{interface_type}'"
        )));
    }
    let model = update
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AcpError::protocol("kimi native config requires a model id"))?
        .to_string();
    let base_url = update
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(url) = &base_url {
        if url.contains(['\n', '\r']) {
            return Err(AcpError::protocol("kimi base url must not contain newlines"));
        }
    }

    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut api_key: Option<String> = None;

    if interface_type == "vertexai" {
        // Vertex AI: no API key (GCP Application Default Credentials). Persist the
        // project/location into the provider env sub-table.
        if let Some(project) = update
            .vertex_project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env.insert("GOOGLE_CLOUD_PROJECT".to_string(), project.to_string());
        }
        if let Some(location) = update
            .vertex_location
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env.insert("GOOGLE_CLOUD_LOCATION".to_string(), location.to_string());
        }
    } else if let Some(key) = update
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if key.contains(['\n', '\r']) {
            return Err(AcpError::protocol("kimi api key must not contain newlines"));
        }
        // "env" auth writes the key into the provider env sub-table under the
        // interface's canonical key var; otherwise it goes in the inline `api_key`.
        if update.auth_type.as_deref() == Some("env") {
            match kimi_provider_key_env_var(interface_type) {
                Some(var) => {
                    env.insert(var.to_string(), key.to_string());
                }
                None => api_key = Some(key.to_string()),
            }
        } else {
            api_key = Some(key.to_string());
        }
    }

    // ---- Reasoning metadata ----
    // `kimi acp` suppresses its Thinking picker unless the model declares a
    // thinking capability, and sources the picker's rows from `support_efforts`
    // ("the single source of truth for efforts"). Both only apply when the user
    // turned reasoning on; otherwise only the input modalities are declared
    // (`KIMI_BASE_CAPABILITIES`).
    let reasoning_enabled = update.reasoning_enabled.unwrap_or(false);
    let mut capabilities: Vec<String> = Vec::new();
    let mut support_efforts: Vec<String> = Vec::new();
    let mut default_effort: Option<String> = None;

    if reasoning_enabled {
        capabilities.push(
            if update.always_thinking.unwrap_or(false) {
                KIMI_CAPABILITY_ALWAYS_THINKING
            } else {
                KIMI_CAPABILITY_THINKING
            }
            .to_string(),
        );

        for raw in update.support_efforts.iter().flatten() {
            let effort = raw.trim();
            if effort.is_empty() {
                continue;
            }
            if effort.contains(['\n', '\r']) {
                return Err(AcpError::protocol(
                    "kimi thinking effort must not contain newlines",
                ));
            }
            if !support_efforts.iter().any(|e| e == effort) {
                support_efforts.push(effort.to_string());
            }
        }

        // kimi clamps an out-of-range default back to the middle entry, so an
        // unlisted value is dropped rather than rejected — writing it would
        // only misrepresent what the composer will actually show.
        default_effort = update
            .default_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| support_efforts.iter().any(|e| e == s))
            .map(str::to_string);
    }
    // Always declared: from 2.10.1 kimi sends an image only to a model whose
    // capabilities include `image_in` (or that it recognizes by name).
    capabilities.extend(KIMI_BASE_CAPABILITIES.iter().map(|c| c.to_string()));

    Ok(KimiManagedSpec {
        interface_type: interface_type.to_string(),
        base_url,
        api_key,
        env,
        model,
        max_context_size: update.max_context_size.filter(|c| *c > 0),
        capabilities,
        support_efforts,
        default_effort,
    })
}

/// Clear any `KIMI_MODEL_*` env override from the DB `env_json`, preserving every
/// other env key and the agent's enabled state. `kimi acp` reads that
/// env family BEFORE config.toml, so a stale entry would silently override the
/// codeg-managed provider; every save clears it to keep config.toml authoritative.
/// Ensures the settings row exists first. No-op fast path when nothing to clear.
pub(super) async fn clear_kimi_model_env(db: &AppDatabase) -> Result<(), AcpError> {
    let default = agent_setting_service::AgentDefaultInput {
        agent_type: AgentType::KimiCode,
        registry_id: registry::registry_id_for(AgentType::KimiCode).to_string(),
        default_sort_order: i32::MAX / 2,
    };
    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::KimiCode)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let enabled = setting.as_ref().map(|m| m.enabled).unwrap_or(true);
    let mut env: BTreeMap<String, String> = setting
        .and_then(|m| m.env_json)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let had = env.remove(KIMI_MODEL_BASE_URL_ENV).is_some()
        | env.remove(KIMI_MODEL_API_KEY_ENV).is_some()
        | env.remove(KIMI_MODEL_NAME_ENV).is_some();
    if !had {
        return Ok(());
    }
    let env_json = serde_json::to_string(&env)
        .map_err(|e| AcpError::protocol(format!("serialize kimi env failed: {e}")))?;
    agent_setting_service::update_preferences(
        &db.conn,
        AgentType::KimiCode,
        enabled,
        Some(env_json),
    )
    .await
    .map_err(|e| AcpError::protocol(e.to_string()))?;
    Ok(())
}

/// Apply a structured Kimi config update across both stores (DB `env_json` +
/// `~/.kimi-code/config.toml`), keeping exactly one authoritative. Validates the
/// whole request before any write, then writes config.toml first so an env-write
/// failure can never leave the file pointing at credentials that were rolled back.
pub async fn acp_update_kimi_code_config_core(
    mut update: KimiCodeConfigUpdate,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    enum FileAction {
        Managed(Option<KimiManagedSpec>),
        Raw(String),
    }
    // What to do with the synthetic gate token after the config write. `kimi acp`
    // won't open a session without it, so API-key/raw seed it; OAuth-login removes
    // only OUR token (never a real login).
    enum CredentialAction {
        Seed,
        RemoveIfOurs,
    }

    // The files of the Kimi this agent's env launches, not codeg's default.
    let agent_env = agent_env_overlay_from_db(db, AgentType::KimiCode).await?;
    unmask_kimi_update(&mut update, &agent_env)?;

    // ---- Plan + validate (no writes yet) ----
    let (file_action, credential_action) = match update.mode.trim() {
        "apikey" => (
            FileAction::Managed(Some(build_kimi_managed_spec(&update)?)),
            CredentialAction::Seed,
        ),
        "login" => (FileAction::Managed(None), CredentialAction::RemoveIfOurs),
        "raw" => {
            let raw = update.raw_config_toml.as_deref().unwrap_or("");
            toml::from_str::<toml::Table>(raw).map_err(|e| {
                let fault = toml_fault(raw, e.span(), e.message());
                AcpError::protocol(format!("invalid kimi config.toml: {fault}"))
            })?;
            (FileAction::Raw(raw.to_string()), CredentialAction::Seed)
        }
        other => {
            return Err(AcpError::protocol(format!("unknown kimi config mode: '{other}'")));
        }
    };

    // ---- Apply: config.toml, then the gate token, then clear the env override ----
    match file_action {
        FileAction::Managed(spec) => mutate_kimi_config_toml(&agent_env, spec.as_ref())?,
        FileAction::Raw(raw) => {
            let path =
                native_path_for_write(AgentType::KimiCode, kimi_code_config_toml_path(&agent_env))?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    AcpError::protocol(format!("create kimi config directory failed: {e}"))
                })?;
            }
            fs::write(&path, raw)
                .map_err(|e| AcpError::protocol(format!("write kimi config.toml failed: {e}")))?;
        }
    }
    match credential_action {
        CredentialAction::Seed => seed_kimi_synthetic_credential(&agent_env)?,
        CredentialAction::RemoveIfOurs => remove_kimi_synthetic_credential_if_ours(&agent_env)?,
    }
    clear_kimi_model_env(db).await?;
    emit_acp_agents_updated(emitter, "config_updated", Some(AgentType::KimiCode));
    Ok(())
}

/// `acp_update_kimi_code_config_core`, then [`own_settings_saved`]. Shared by
/// the Tauri command and the web handler.
#[codeg_macros::boxed_async]
pub async fn acp_update_kimi_code_config_and_refresh(
    update: KimiCodeConfigUpdate,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_kimi_code_config_core(update, db, emitter).await?;
    Ok(own_settings_saved(AgentType::KimiCode, db, manager, data_dir, emitter).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_kimi_code_config(
    mode: String,
    interface_type: Option<String>,
    auth_type: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
    max_context_size: Option<i64>,
    vertex_project: Option<String>,
    vertex_location: Option<String>,
    raw_config_toml: Option<String>,
    reasoning_enabled: Option<bool>,
    always_thinking: Option<bool>,
    support_efforts: Option<Vec<String>>,
    default_effort: Option<String>,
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
    acp_update_kimi_code_config_and_refresh(
        KimiCodeConfigUpdate {
            mode,
            interface_type,
            auth_type,
            base_url,
            api_key,
            model,
            max_context_size,
            vertex_project,
            vertex_location,
            raw_config_toml,
            reasoning_enabled,
            always_thinking,
            support_efforts,
            default_effort,
        },
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}
