//! Cline's native config: providers.json, models.json, legacy globalState / secrets.

use super::*;

// ---------------------------------------------------------------------------
// Cline config helpers
// ---------------------------------------------------------------------------
//
// WHERE CLINE 3.x ACTUALLY KEEPS PROVIDER CREDENTIALS (reverse-engineered from
// the 3.0.62 bun binary and confirmed by driving `cline --acp` over stdio).
//
// (a) The store moved. `globalState.json` + `secrets.json` are the VSCode-era
//     files; the CLI's own store is `<data>/settings/providers.json` (path
//     overridable with `CLINE_PROVIDER_SETTINGS_PATH`) plus a sibling
//     `models.json` that registers custom model ids. The CLI migrates the
//     legacy pair into `providers.json` on startup — but that migration is
//     PER-PROVIDER AND ONE-SHOT (`if (H.providers[R]) continue;`). Once a
//     provider has an entry, later edits to `globalState.json`/`secrets.json`
//     are read by nobody. codeg used to write only the legacy pair, so the
//     Cline settings panel silently stopped taking effect after the first
//     launch — hence [`persist_cline_provider_settings_at`] writing the native
//     store directly. The legacy pair is still READ as a fallback so a user
//     whose config predates this lands on their existing values.
//
// (b) `providers.json` is zod-validated on read, and a failed parse silently
//     yields an EMPTY store (every provider gone, base URL and key with it).
//     The schema that matters here:
//       { version: 1 (literal), lastUsedProvider?: string, modes: {},
//         providers: Record<string, { settings: {...}, updatedAt: <RFC3339>,
//                                     tokenSource: "manual"|"oauth"|"migration" }> }
//     `settings.baseUrl` is `z.string().url()`. So an out-of-enum tokenSource,
//     a non-`Z` timestamp or a malformed base URL does not degrade — it wipes
//     the whole file's effect. [`persist_cline_provider_settings_at`],
//     [`cline_timestamp_now`] and [`validate_cline_base_url`] exist to keep
//     codeg on the valid side of that cliff.
//
// (c) `models.json` is what makes a CUSTOM model id selectable. Without it the
//     agent falls back to the provider's built-in default (`gpt-4o` for
//     `openai-compatible`) even though `providers.json` names the model — the
//     ACP `newSession` resolver only accepts a model id present in the
//     provider's known-model list. Cline's own migration writes this entry for
//     `openai-compatible` only, and so do we.
//
// (d) Provider ids are cline's, not VSCode's. The CLI aliases `openai` →
//     `openai-compatible` in its `auth` subcommand, but the ACP path does NOT:
//     `CLINE_PROVIDER=openai` yields an empty model list. See
//     [`normalize_cline_provider_id`].
//
// The ACP auth gate that forces the launch-env half of this lives in
// [`apply_cline_launch_env`].

/// Cline's data dir as the Cline launched with `env` resolves it
/// ([`agent_native_home`]).
pub(super) fn cline_data_dir(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    agent_native_home(AgentType::Cline, env)
}

/// `<data>/settings/providers.json` — the CLI's real credential store, honouring
/// the same `CLINE_PROVIDER_SETTINGS_PATH` override the CLI itself reads (from
/// the launch's env, trimmed as the CLI trims it). A relative override names no
/// file codeg can locate.
pub(super) fn cline_provider_settings_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(custom) = crate::acp::file_system_runtime::child_env_value(
        env,
        "CLINE_PROVIDER_SETTINGS_PATH",
        true,
    ) {
        let path = PathBuf::from(custom);
        return path.is_absolute().then_some(path);
    }
    Some(cline_data_dir(env)?.join("settings").join("providers.json"))
}

/// `models.json` — resolved as a SIBLING of `providers.json`, exactly as the
/// CLI resolves it, so a `CLINE_PROVIDER_SETTINGS_PATH` override moves both.
pub(super) fn cline_models_catalog_path(providers_path: &Path) -> PathBuf {
    providers_path.with_file_name("models.json")
}

pub(super) fn cline_global_state_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(cline_data_dir(env)?.join("globalState.json"))
}

pub(super) fn cline_secrets_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(cline_data_dir(env)?.join("secrets.json"))
}

pub(super) fn load_cline_secrets_json_raw(env: &BTreeMap<String, String>) -> Option<String> {
    fs::read_to_string(cline_secrets_path(env)?).ok()
}

/// The one provider whose model ids are user-authored rather than catalogued,
/// so a `models.json` entry is required for the chosen model to be selectable.
/// Mirrors cline's own migration, which writes that entry for this id alone.
pub(super) const CLINE_CUSTOM_MODEL_PROVIDER: &str = "openai-compatible";

/// Default context window cline's migration stamps on a custom model entry when
/// the legacy config carried no `openAiModelInfo` (`pc0` in the 3.0.62 bundle).
pub(super) const CLINE_CUSTOM_MODEL_CONTEXT_WINDOW: u64 = 128_000;

/// Map the ids codeg (and the VSCode extension before it) used onto the ids the
/// CLI's provider registry actually keys on.
///
/// Only `openai` is genuinely renamed — but it matters: `cline auth` silently
/// aliases it while the ACP path does not, so an un-normalized `openai` reaches
/// `session/new` as an unknown provider with zero models and the session starts
/// on an empty model id.
pub(super) fn normalize_cline_provider_id(provider: &str) -> String {
    match provider.trim() {
        "" => "anthropic".to_string(),
        "openai" => CLINE_CUSTOM_MODEL_PROVIDER.to_string(),
        other => other.to_string(),
    }
}

/// Providers cline authenticates without an API key (local inference). They
/// still have to clear the ACP auth gate, which only looks at
/// `process.env.CLINE_API_KEY` being non-empty — see
/// [`apply_cline_launch_env`].
pub(super) fn cline_provider_is_keyless(provider: &str) -> bool {
    matches!(provider, "ollama" | "lmstudio")
}

/// Cline's own sign-in providers — the three `authMethods` its ACP `initialize`
/// advertises, and the only three its auth gate inspects.
///
/// Their credential is an OAuth token cline obtains through a device-code flow
/// (`cline auth <id>`, or the ACP `authenticate` request, which prints a code
/// and a `authkit.cline.bot/device` URL and blocks until the browser half
/// finishes) and stores itself. codeg neither holds nor refreshes it, which has
/// two consequences it must respect: never write over these entries' secrets,
/// and never export `CLINE_PROVIDER`/`CLINE_API_KEY` for them — the env would
/// shadow the very credential `tryRestoreAuth` is meant to find, and would
/// additionally freeze the provider selector (see
/// `env_pinned_config_option_ids`).
pub(super) fn cline_provider_is_agent_managed(provider: &str) -> bool {
    matches!(provider, "cline" | "cline-pass" | "openai-codex")
}

/// `providers.json` rejects a `settings.baseUrl` that is not a `z.string().url()`,
/// and a rejected file reads back EMPTY — so a typo in this field would silently
/// cost the user every provider they had configured. Fail the save instead.
pub(super) fn validate_cline_base_url(base_url: &str) -> Result<(), AcpError> {
    let rest = base_url
        .split_once("://")
        .filter(|(scheme, _)| {
            !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        })
        .map(|(_, rest)| rest);
    match rest {
        Some(rest) if !rest.trim_start_matches('/').is_empty() => Ok(()),
        _ => Err(AcpError::protocol(format!(
            "invalid Cline base URL {base_url:?}: expected an absolute URL such as https://example.com/v1"
        ))),
    }
}

/// Cline provider → secrets.json field name for the API key.
pub(super) fn cline_api_key_field_for_provider(provider: &str) -> &'static str {
    match provider {
        "anthropic" => "apiKey",
        "openrouter" => "openRouterApiKey",
        "openai-native" => "openAiNativeApiKey",
        "openai" => "openAiApiKey",
        "gemini" => "geminiApiKey",
        "deepseek" => "deepSeekApiKey",
        "mistral" => "mistralApiKey",
        "xai" => "xaiApiKey",
        _ => "openAiApiKey",
    }
}

/// Cline provider → globalState model ID key suffix.
/// Providers in ProviderKeyMap use `actMode{Suffix}` / `planMode{Suffix}`,
/// others use `actModeApiModelId` / `planModeApiModelId`.
pub(super) fn cline_model_id_keys_for_provider(provider: &str) -> (&'static str, &'static str) {
    match provider {
        "openrouter" | "cline" => ("actModeOpenRouterModelId", "planModeOpenRouterModelId"),
        "openai" => ("actModeOpenAiModelId", "planModeOpenAiModelId"),
        "ollama" => ("actModeOllamaModelId", "planModeOllamaModelId"),
        "lmstudio" => ("actModeLmStudioModelId", "planModeLmStudioModelId"),
        "litellm" => ("actModeLiteLlmModelId", "planModeLiteLlmModelId"),
        "requesty" => ("actModeRequestyModelId", "planModeRequestyModelId"),
        "groq" => ("actModeGroqModelId", "planModeGroqModelId"),
        _ => ("actModeApiModelId", "planModeApiModelId"),
    }
}

/// Project cline's native `providers.json` into codeg's unified config shape
/// (`apiProvider` / `model` / `apiKey` / `apiBaseUrl`).
///
/// Picks `lastUsedProvider` when it names a present entry — that is the provider
/// the CLI itself would resume on — and otherwise the sole entry, so a store
/// written by `cline auth` reads back correctly. With several entries and no
/// usable `lastUsedProvider` there is no defensible "current" provider, so this
/// reports none rather than guessing one and overwriting it on the next save.
pub(super) fn load_cline_provider_settings_at(path: &Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    let root = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())?;
    let providers = root.get("providers")?.as_object()?;

    let selected = root
        .get("lastUsedProvider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| providers.contains_key(*id))
        .map(str::to_string)
        .or_else(|| match providers.len() {
            1 => providers.keys().next().cloned(),
            _ => None,
        })?;

    let settings = providers.get(&selected)?.get("settings")?.as_object()?;
    let mut merged = serde_json::Map::new();
    merged.insert(
        "apiProvider".to_string(),
        serde_json::Value::String(normalize_cline_provider_id(&selected)),
    );
    for (source, target) in [("apiKey", "apiKey"), ("model", "model"), ("baseUrl", "apiBaseUrl")] {
        if let Some(value) = settings
            .get(source)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            merged.insert(target.to_string(), serde_json::Value::String(value.to_string()));
        }
    }
    // The models a session can pick for the provider whose ids are the user's
    // own: its table in the sibling `models.json`. Shown whichever provider is
    // selected, so a panel switching to that one edits the table it has.
    let ids = cline_model_table_ids(
        &path.with_file_name("models.json"),
        CLINE_CUSTOM_MODEL_PROVIDER,
    );
    if !ids.is_empty() {
        merged.insert("models".to_string(), serde_json::json!(ids));
    }
    Some(merged)
}

/// The ids of `provider`'s table in `models.json`, in the file's order.
pub(super) fn cline_model_table_ids(models_path: &Path, provider: &str) -> Vec<String> {
    read_json_object(models_path)
        .as_ref()
        .and_then(|root| root.get("providers")?.get(provider)?.get("models")?.as_object())
        .map(|models| models.keys().cloned().collect())
        .unwrap_or_default()
}

/// The Cline panel's view of the agent's credentials, as a unified config JSON
/// with keys: apiProvider, model, apiKey, apiBaseUrl.
///
/// Reads cline's native `providers.json` first and only falls back to the legacy
/// `globalState.json` + `secrets.json` pair when that store holds nothing usable
/// — the legacy pair is what a pre-3.x install (or an older codeg) left behind,
/// and surfacing it keeps those users' settings visible until their first save
/// promotes them into the native store.
pub(super) fn load_cline_local_config_json(env: &BTreeMap<String, String>) -> Option<String> {
    if let Some(from_native) =
        cline_provider_settings_path(env).and_then(|path| load_cline_provider_settings_at(&path))
    {
        return serde_json::to_string_pretty(&serde_json::Value::Object(from_native)).ok();
    }
    load_legacy_cline_local_config_json(env)
}

pub(super) fn load_legacy_cline_local_config_json(env: &BTreeMap<String, String>) -> Option<String> {
    let mut merged = serde_json::Map::new();
    // The legacy files are keyed by the VSCode-era provider ids, so every lookup
    // below uses `provider` verbatim; only the value handed back to the panel is
    // normalized onto cline 3.x's registry ids.
    let mut legacy_provider = "anthropic".to_string();

    if let Some(raw) = cline_global_state_path(env).and_then(|path| fs::read_to_string(path).ok()) {
        if let Ok(state) = serde_json::from_str::<serde_json::Value>(&raw) {
            // Cline uses actModeApiProvider / planModeApiProvider (prefer actMode)
            let provider = state
                .get("actModeApiProvider")
                .or_else(|| state.get("planModeApiProvider"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or("anthropic")
                .to_string();
            legacy_provider = provider.clone();

            merged.insert(
                "apiProvider".to_string(),
                serde_json::Value::String(normalize_cline_provider_id(&provider)),
            );

            // Read model from provider-specific key
            let (act_key, _plan_key) = cline_model_id_keys_for_provider(&provider);
            if let Some(model_id) = state
                .get(act_key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                merged.insert(
                    "model".to_string(),
                    serde_json::Value::String(model_id.to_string()),
                );
            }

            // Read provider-specific baseUrl key
            let base_url_key = match provider.as_str() {
                "anthropic" => "anthropicBaseUrl",
                "gemini" => "geminiBaseUrl",
                "ollama" => "ollamaBaseUrl",
                "lmstudio" => "lmStudioBaseUrl",
                "litellm" => "liteLlmBaseUrl",
                "requesty" => "requestyBaseUrl",
                _ => "openAiBaseUrl",
            };
            if let Some(base_url) = state
                .get(base_url_key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                merged.insert(
                    "apiBaseUrl".to_string(),
                    serde_json::Value::String(base_url.to_string()),
                );
            }
        }
    }

    // Read API key from secrets.json based on provider
    if let Some(raw) = load_cline_secrets_json_raw(env) {
        if let Ok(secrets) = serde_json::from_str::<serde_json::Value>(&raw) {
            let key_field = cline_api_key_field_for_provider(&legacy_provider);
            if let Some(api_key) = secrets
                .get(key_field)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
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

/// Write the panel's credentials into cline's NATIVE store
/// (`settings/providers.json`, plus `settings/models.json` when the provider
/// needs a custom model registered).
///
/// The legacy `globalState.json` + `secrets.json` pair is deliberately NOT
/// written any more: cline 3.x imports it once per provider and then ignores it
/// forever, so every save after the first was a no-op. See the module note
/// above (b)/(c) for why the exact shape here is load-bearing — an invalid
/// `tokenSource`, timestamp or base URL makes cline read the file as empty.
pub(super) fn persist_cline_local_config(
    env: &BTreeMap<String, String>,
    config_patch_json: Option<&str>,
) -> Result<(), AcpError> {
    let Some(raw_patch) = config_patch_json else {
        return Ok(());
    };
    let runtime = serde_json::from_str::<AgentRuntimeConfig>(raw_patch)
        .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
    let patch = serde_json::from_str::<serde_json::Value>(raw_patch)
        .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;

    let provider = normalize_cline_provider_id(
        patch
            .get("apiProvider")
            .and_then(|v| v.as_str())
            .unwrap_or("anthropic"),
    );

    // The panel's whole `models.json` table, when it sends one; without it the
    // chosen model is added to whatever the table holds.
    let table = patch.get("models").and_then(|v| v.as_array()).map(|ids| {
        ids.iter()
            .filter_map(|id| id.as_str().map(str::trim))
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    });

    let providers_path =
        native_path_for_write(AgentType::Cline, cline_provider_settings_path(env))?;
    persist_cline_provider_settings_at(
        &providers_path,
        &cline_models_catalog_path(&providers_path),
        &provider,
        trim_non_empty(runtime.api_key).as_deref(),
        trim_non_empty(runtime.model).as_deref(),
        trim_non_empty(runtime.api_base_url).as_deref(),
        table.as_deref(),
    )
}

/// Path-explicit half of [`persist_cline_local_config`], so the file shape can
/// be tested without a `$HOME`.
///
/// Merge-preserving on both files: other providers keep their entries, and the
/// edited provider keeps every `settings` field codeg does not own (`reasoning`,
/// `aws`, `headers`, an OAuth `auth` block, …) so a `cline auth` login survives
/// a save from the panel.
pub(super) fn persist_cline_provider_settings_at(
    providers_path: &Path,
    models_path: &Path,
    provider: &str,
    api_key: Option<&str>,
    model: Option<&str>,
    base_url: Option<&str>,
    table: Option<&[String]>,
) -> Result<(), AcpError> {
    if let Some(base_url) = base_url {
        validate_cline_base_url(base_url)?;
    }

    let mut root = serde_json::Value::Object(json_to_change(providers_path)?);
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| AcpError::protocol("cline providers.json root must be an object"))?;
    // `version` is a zod literal — anything else and cline reads the file as empty.
    root_obj.insert("version".to_string(), serde_json::json!(1));
    if !root_obj.get("modes").is_some_and(serde_json::Value::is_object) {
        root_obj.insert("modes".to_string(), serde_json::json!({}));
    }
    root_obj.insert(
        "lastUsedProvider".to_string(),
        serde_json::Value::String(provider.to_string()),
    );

    let providers_item = root_obj
        .entry("providers".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !providers_item.is_object() {
        *providers_item = serde_json::json!({});
    }
    let providers = providers_item
        .as_object_mut()
        .ok_or_else(|| AcpError::protocol("cline providers.json `providers` must be an object"))?;

    let existing = providers.get(provider);
    // Preserve a pre-existing `tokenSource` (an `oauth` entry written by
    // `cline auth` must not be demoted to `manual`), but drop an out-of-enum
    // value rather than round-tripping a file cline would reject.
    let token_source = existing
        .and_then(|entry| entry.get("tokenSource"))
        .and_then(|v| v.as_str())
        .filter(|v| matches!(*v, "manual" | "oauth" | "migration"))
        .unwrap_or("manual")
        .to_string();
    let mut settings = existing
        .and_then(|entry| entry.get("settings"))
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    settings.insert(
        "provider".to_string(),
        serde_json::Value::String(provider.to_string()),
    );
    // Credentials for a sign-in provider belong to `cline auth`, not to codeg:
    // the panel offers no key or endpoint field for them, so there is no user
    // intent to write — and clearing what is not shown would log the user out.
    // `tokenSource: "oauth"` is the same statement made by an entry codeg does
    // not otherwise recognize, and is honoured for the same reason.
    let agent_managed_credential =
        cline_provider_is_agent_managed(provider) || token_source == "oauth";
    for (key, value) in [
        ("apiKey", api_key),
        ("model", model),
        ("baseUrl", base_url),
    ] {
        let credential = key != "model";
        match value {
            Some(value) => {
                if credential && agent_managed_credential {
                    continue;
                }
                settings.insert(key.to_string(), serde_json::Value::String(value.to_string()));
            }
            None => {
                if credential && agent_managed_credential {
                    continue;
                }
                settings.remove(key);
            }
        }
    }

    providers.insert(
        provider.to_string(),
        serde_json::json!({
            "settings": serde_json::Value::Object(settings),
            "updatedAt": cline_timestamp_now(),
            "tokenSource": token_source,
        }),
    );

    // The catalogue first: one that refuses the change leaves both files as
    // they were.
    persist_cline_models_catalog_at(models_path, provider, model, base_url, table)?;
    write_json_pretty(providers_path, &root, "cline providers.json")
}

/// Register the chosen model id in `models.json` so `session/new` can actually
/// select it — and, when the panel sends its whole table, exactly the ids in
/// it (the chosen one always among them).
///
/// Only `openai-compatible` needs this (its model ids are user-authored rather
/// than catalogued) — for every other provider the model comes from cline's
/// built-in catalogue and an entry here would be noise. Without it the ACP
/// session silently starts on the provider's built-in default (`gpt-4o`)
/// regardless of what `providers.json` names.
///
/// Merge-preserving: an entry that stays keeps every field it had, and the
/// provider entry keeps what codeg does not own — its `protocol`, `client`,
/// `capabilities`, `modelsSourceUrl`, and the `discoveredModelIds` cline's own
/// discovery owns (less any id the table no longer holds).
pub(super) fn persist_cline_models_catalog_at(
    models_path: &Path,
    provider: &str,
    model: Option<&str>,
    base_url: Option<&str>,
    table: Option<&[String]>,
) -> Result<(), AcpError> {
    if provider != CLINE_CUSTOM_MODEL_PROVIDER {
        return Ok(());
    }
    let (Some(model), Some(base_url)) = (model, base_url) else {
        // Cline's own migration skips the entry when either half is missing;
        // a half-written one would pin a stale base URL into the catalogue.
        return Ok(());
    };

    let mut root = serde_json::Value::Object(json_to_change(models_path)?);
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| AcpError::protocol("cline models.json root must be an object"))?;
    root_obj.insert("version".to_string(), serde_json::json!(1));

    let providers_item = root_obj
        .entry("providers".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !providers_item.is_object() {
        *providers_item = serde_json::json!({});
    }
    let providers = providers_item
        .as_object_mut()
        .ok_or_else(|| AcpError::protocol("cline models.json `providers` must be an object"))?;

    let mut entry = providers
        .get(provider)
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let existing = entry
        .get("models")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let new_entry = |id: &str| {
        serde_json::json!({
            "id": id,
            "name": id,
            "contextWindow": CLINE_CUSTOM_MODEL_CONTEXT_WINDOW,
            "maxInputTokens": CLINE_CUSTOM_MODEL_CONTEXT_WINDOW,
            "capabilities": ["streaming", "tools", "images"],
        })
    };
    let models = match table {
        Some(ids) => {
            let mut wanted: Vec<&str> = ids.iter().map(String::as_str).collect();
            if !wanted.contains(&model) {
                wanted.push(model);
            }
            let mut out = serde_json::Map::new();
            for id in wanted {
                if !out.contains_key(id) {
                    let kept = existing.get(id).cloned().unwrap_or_else(|| new_entry(id));
                    out.insert(id.to_string(), kept);
                }
            }
            out
        }
        // Keep any extra models the user registered through `cline auth`.
        None => {
            let mut out = existing;
            if !out.contains_key(model) {
                out.insert(model.to_string(), new_entry(model));
            }
            out
        }
    };

    let mut meta = entry
        .get("provider")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if !meta
        .get("name")
        .and_then(|v| v.as_str())
        .is_some_and(|name| !name.trim().is_empty())
    {
        meta.insert("name".to_string(), serde_json::json!("OpenAI Compatible"));
    }
    meta.insert("baseUrl".to_string(), serde_json::json!(base_url));
    meta.insert("defaultModelId".to_string(), serde_json::json!(model));
    entry.insert("provider".to_string(), serde_json::Value::Object(meta));
    if let Some(serde_json::Value::Array(discovered)) = entry.get_mut("discoveredModelIds") {
        discovered.retain(|id| id.as_str().is_some_and(|id| models.contains_key(id)));
    }
    entry.insert("models".to_string(), serde_json::Value::Object(models));
    providers.insert(provider.to_string(), serde_json::Value::Object(entry));

    write_json_pretty(models_path, &root, "cline models.json")
}

/// `updatedAt` must satisfy zod's `z.string().datetime()`, which accepts only a
/// UTC `…Z` instant — a local offset would fail the parse and blank the store.
pub(super) fn cline_timestamp_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(super) fn read_json_object(path: &Path) -> Option<serde_json::Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .filter(serde_json::Value::is_object)
}

pub(super) fn write_json_pretty(path: &Path, value: &serde_json::Value, label: &str) -> Result<(), AcpError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create {label} directory failed: {e}")))?;
    }
    let serialized = serde_json::to_string_pretty(value)
        .map_err(|e| AcpError::protocol(format!("serialize {label} failed: {e}")))?;
    fs::write(path, format!("{serialized}\n"))
        .map_err(|e| AcpError::protocol(format!("write {label} failed: {e}")))
}
