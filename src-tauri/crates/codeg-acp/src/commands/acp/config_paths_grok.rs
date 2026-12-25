//! Grok's native config.toml: read, persist, structured controls, custom and extra models.

use super::*;

/// `<GROK_HOME>/config.toml` (default `~/.grok/config.toml`) of the Grok
/// launched with `env`.
pub(super) fn grok_config_toml_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(agent_native_home(AgentType::Grok, env)?.join("config.toml"))
}

/// Read the raw `~/.grok/config.toml` for the Grok settings panel's config-file
/// editor. `GROK_HOME` is honored, from the agent's env too. Returns `None`
/// when the file is absent (Grok writes it lazily on first `grok login`/run).
pub(super) fn load_grok_config_toml_raw(env: &BTreeMap<String, String>) -> Option<String> {
    fs::read_to_string(grok_config_toml_path(env)?).ok()
}

/// Read `~/.grok/config.toml` for use as the base of a structured merge. A
/// missing file yields an empty base (the merge then creates it), but any OTHER
/// read error is propagated rather than collapsed to `""` — collapsing would let
/// a transient failure clobber the user's real config with a 2-key file.
pub(super) fn read_grok_config_or_empty(env: &BTreeMap<String, String>) -> Result<String, AcpError> {
    let path = native_path_for_write(AgentType::Grok, grok_config_toml_path(env))?;
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(AcpError::protocol(format!(
            "read grok config.toml failed: {e}"
        ))),
    }
}

/// Persist the Grok settings panel's edited `~/.grok/config.toml` back to disk.
/// Validates it parses as TOML first so a malformed edit never truncates the
/// user's real config. Unlike Codex there is no companion auth.json — Grok auth
/// lives in `~/.grok/auth.json` written by `grok login`, untouched here.
pub(super) fn persist_grok_native_config_files(
    env: &BTreeMap<String, String>,
    grok_config_toml: Option<&str>,
) -> Result<(), AcpError> {
    if let Some(raw_toml) = grok_config_toml {
        toml::from_str::<toml::Table>(raw_toml)
            .map_err(|e| AcpError::protocol(format!("invalid grok config.toml: {e}")))?;
        let path = native_path_for_write(AgentType::Grok, grok_config_toml_path(env))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| AcpError::protocol(format!("create grok directory failed: {e}")))?;
        }
        fs::write(&path, raw_toml)
            .map_err(|e| AcpError::protocol(format!("write grok config.toml failed: {e}")))?;
    }

    Ok(())
}

/// Parse the scalar keys that back the Grok settings panel's structured controls
/// from a raw `~/.grok/config.toml`. Read-only; uses the `toml` crate. Absent
/// keys (or a malformed file) yield `None` fields — the panel then shows the
/// "unset / default" option. Keys mirror docs.x.ai/build/settings/reference.
pub(super) fn parse_grok_settings(raw_toml: &str) -> GrokSettings {
    let table = raw_toml.parse::<toml::Table>().ok();
    let get = |section: &str, key: &str| -> Option<String> {
        // `as_table` here also matches TOML inline tables, so
        // `models = { default_reasoning_effort = "high" }` reads correctly too.
        table
            .as_ref()?
            .get(section)?
            .as_table()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    };

    // Read a scalar / integer from a `[model.<id>]` block for a given id.
    let model_str = |id: &str, key: &str| -> Option<String> {
        table
            .as_ref()?
            .get("model")?
            .as_table()?
            .get(id)?
            .as_table()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    };
    let model_int = |id: &str, key: &str| -> Option<i64> {
        table
            .as_ref()?
            .get("model")?
            .as_table()?
            .get(id)?
            .as_table()?
            .get(key)?
            .as_integer()
    };

    // The codeg-managed custom model = `[models].default`, but only when a
    // matching `[model.<default>]` table exists — a hand-set stock default that
    // has no `[model.*]` block is left untracked (the panel shows it empty).
    let custom_model_id = get("models", "default").filter(|id| {
        table
            .as_ref()
            .and_then(|t| t.get("model"))
            .and_then(|m| m.as_table())
            .and_then(|m| m.get(id.as_str()))
            .and_then(|entry| entry.as_table())
            .is_some()
    });

    let (custom_base_url, custom_api_key, custom_api_backend, custom_context_window) =
        match custom_model_id.as_deref() {
            Some(id) => (
                model_str(id, "base_url"),
                model_str(id, "api_key"),
                model_str(id, "api_backend"),
                model_int(id, "context_window"),
            ),
            None => (None, None, None, None),
        };
    let custom_reasoning_efforts = custom_model_id
        .as_deref()
        .and_then(|id| {
            table
                .as_ref()?
                .get("model")?
                .as_table()?
                .get(id)?
                .as_table()?
                .get(GROK_REASONING_EFFORTS_KEY)?
                .as_array()
        })
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| match entry {
                    toml::Value::String(level) => grok_effort_level(level),
                    toml::Value::Table(t) => grok_effort_level(t.get("value")?.as_str()?),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let auto_compact_threshold_percent = table
        .as_ref()
        .and_then(|t| t.get("session"))
        .and_then(|s| s.as_table())
        .and_then(|s| s.get("auto_compact_threshold_percent"))
        .and_then(|v| v.as_integer());

    let custom_extra_models = match custom_model_id.as_deref() {
        Some(main) => table
            .as_ref()
            .and_then(|t| t.get("model"))
            .and_then(|m| m.as_table())
            .map(|models| {
                models
                    .iter()
                    .filter(|(key, entry)| {
                        key.as_str() != main
                            && entry.get("model_provider").and_then(|v| v.as_str())
                                == Some(GROK_CODEG_PROVIDER)
                    })
                    .map(|(key, _)| key.clone())
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    };

    GrokSettings {
        default_reasoning_effort: get("models", "default_reasoning_effort"),
        permission_mode: get("ui", "permission_mode")
            .map(|v| migrate_grok_permission_mode(&v).to_string()),
        custom_model_id,
        custom_base_url,
        custom_api_key,
        custom_api_backend,
        custom_context_window,
        custom_reasoning_efforts,
        custom_extra_models,
        auto_compact_threshold_percent,
    }
}

/// `[model.<id>].reasoning_efforts` — the per-model reasoning-effort levels
/// (Grok's config reference: "Allowed reasoning-effort values for this model.
/// When omitted, the menu comes from the endpoint's `/v1/models` row"). That
/// endpoint is Grok's model catalog (xAI's, or `[endpoints].models_base_url`),
/// matched by model id: grok 1.0.62, 1.0.70 and 1.0.77 never fetch the list of
/// a model's own `base_url`, so a custom model the catalog lacks has levels
/// only from here.
pub(super) const GROK_REASONING_EFFORTS_KEY: &str = "reasoning_efforts";

/// One `reasoning_efforts` level as the panel compares it: trimmed and
/// lowercased, since Grok parses levels case-insensitively. `None` for an empty
/// string, which no level can be.
pub(super) fn grok_effort_level(raw: &str) -> Option<String> {
    let level = raw.trim().to_ascii_lowercase();
    (!level.is_empty()).then_some(level)
}

/// Legacy → real `permission_mode` value mapping (see [`GROK_PERMISSION_MODES`]).
/// Unknown values pass through untouched (a user hand-editing config.toml to a
/// real grok mode is preserved).
pub(super) fn migrate_grok_permission_mode(value: &str) -> &str {
    match value {
        "always-approve" => "bypassPermissions",
        "ask" => "default",
        other => other,
    }
}

/// Merge the Grok panel's structured control values into the raw config.toml
/// text, format-preservingly (comments/layout of unmanaged keys are kept). Each
/// `Some(value)` sets its documented key; each `None` removes it. Returns the
/// new TOML text (still validated on the way to disk by
/// `persist_grok_native_config_files`).
pub(super) fn apply_grok_structured_config(
    base_toml: &str,
    settings: &GrokStructuredConfig,
) -> Result<String, AcpError> {
    let mut doc = base_toml
        .parse::<toml_edit::Document>()
        .map_err(|e| AcpError::protocol(format!("invalid grok config.toml: {e}")))?;
    set_or_remove_grok_key(
        &mut doc,
        "ui",
        "permission_mode",
        settings.permission_mode.as_deref(),
    )?;
    set_or_remove_grok_key(
        &mut doc,
        "models",
        "default_reasoning_effort",
        settings.default_reasoning_effort.as_deref(),
    )?;
    apply_grok_custom_model(&mut doc, settings)?;
    // `[session].auto_compact_threshold_percent` — clamp to the documented 0–100
    // range so an out-of-band value can never write an invalid config.
    set_or_remove_grok_number(
        &mut doc,
        "session",
        "auto_compact_threshold_percent",
        settings
            .auto_compact_threshold_percent
            .map(|n| n.clamp(0, 100)),
    )?;
    Ok(doc.to_string())
}

/// Write / rename / remove the codeg-managed custom Grok model. The managed block
/// is anchored as "the `[model.<id>]` whose id equals `[models].default`":
///  - a non-empty `custom_model_id` writes (or renames the previous managed block
///    to) `[model.<id>]` and points `[models].default` at it;
///  - an empty / absent id removes the previously-managed block and, when it still
///    points there, `[models].default`.
///
/// Within an active block `model = "<id>"` is always set and each empty sub-field
/// OMITS its key (empty `base_url` ⇒ Grok's official endpoint). Unmanaged keys the
/// user hand-added to the block are preserved; a rename starts a fresh block,
/// into which a `reasoning_efforts` the panel left alone (`None`) moves along.
/// How the levels are written otherwise: [`grok_tbl_set_reasoning_efforts`].
pub(super) fn apply_grok_custom_model(
    doc: &mut toml_edit::Document,
    settings: &GrokStructuredConfig,
) -> Result<(), AcpError> {
    // Previously-managed id = current `[models].default`, but only when a matching
    // `[model.<default>]` table exists (so a hand-set stock default is never
    // mistaken for a codeg block and removed).
    let prev_id = doc
        .get("models")
        .and_then(|m| m.as_table_like())
        .and_then(|m| m.get("default"))
        .and_then(|d| d.as_str())
        .filter(|id| grok_model_block_exists(doc, id))
        .map(str::to_string);

    let target_id = settings
        .custom_model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match target_id {
        Some(id) => {
            // A rename removes the stale block before writing the new one. Levels
            // the panel left alone (`None`) move to the new block instead of
            // going with the old one.
            let mut carried_efforts = None;
            if let Some(prev) = prev_id.as_deref() {
                if prev != id {
                    if settings.custom_reasoning_efforts.is_none() {
                        carried_efforts =
                            grok_model_block_value(doc, prev, GROK_REASONING_EFFORTS_KEY);
                    }
                    remove_grok_model_block(doc, prev);
                }
            }
            {
                let tbl = grok_model_table_mut(doc, id)?;
                // `model` is the id sent to the API; always kept in sync with <id>.
                grok_tbl_set_str(tbl, "model", Some(id));
                grok_tbl_set_str(tbl, "base_url", trimmed_opt(settings.custom_base_url.as_deref()));
                grok_tbl_set_str(tbl, "api_key", trimmed_opt(settings.custom_api_key.as_deref()));
                grok_tbl_set_str(
                    tbl,
                    "api_backend",
                    trimmed_opt(settings.custom_api_backend.as_deref()),
                );
                grok_tbl_set_int(
                    tbl,
                    "context_window",
                    settings.custom_context_window.filter(|n| *n > 0),
                );
                grok_tbl_set_reasoning_efforts(tbl, settings.custom_reasoning_efforts.as_deref());
                // A block renamed onto keeps a list of its own.
                if let Some(levels) = carried_efforts {
                    if tbl.get(GROK_REASONING_EFFORTS_KEY).is_none() {
                        tbl.insert(GROK_REASONING_EFFORTS_KEY, levels);
                    }
                }
                // The managed model carries its endpoint itself; one that was
                // an extra before stops leaning on codeg's provider.
                if tbl.get("model_provider").and_then(|v| v.as_str()) == Some(GROK_CODEG_PROVIDER) {
                    tbl.remove("model_provider");
                }
            }
            // Make the managed model the default for new sessions.
            set_or_remove_grok_key(doc, "models", "default", Some(id))?;
            apply_grok_extra_models(doc, id, settings)?;
        }
        None => {
            remove_grok_extra_models(doc);
            if let Some(prev) = prev_id.as_deref() {
                remove_grok_model_block(doc, prev);
                // Clear the default only when it still points at the removed block.
                let default_still_points_here = doc
                    .get("models")
                    .and_then(|m| m.as_table_like())
                    .and_then(|m| m.get("default"))
                    .and_then(|d| d.as_str())
                    == Some(prev);
                if default_still_points_here {
                    set_or_remove_grok_key(doc, "models", "default", None)?;
                }
            }
        }
    }
    Ok(())
}

/// The provider codeg's extra Grok models point at: `[model_providers.codeg]`,
/// holding the managed model's endpoint, key and backend. A `[model.<id>]`
/// naming it is one codeg added, and the only kind codeg removes again.
pub(super) const GROK_CODEG_PROVIDER: &str = "codeg";

/// The `[model.<id>]` tables codeg added for the endpoint's other models.
pub(super) fn grok_codeg_extra_ids(doc: &toml_edit::Document) -> Vec<String> {
    doc.get("model")
        .and_then(|m| m.as_table_like())
        .map(|models| {
            models
                .iter()
                .filter(|(_, entry)| {
                    entry
                        .as_table_like()
                        .and_then(|t| t.get("model_provider"))
                        .and_then(|v| v.as_str())
                        == Some(GROK_CODEG_PROVIDER)
                })
                .map(|(key, _)| key.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Make codeg's extra models those `settings` asks for (beside the managed
/// model `main_id`), on a `[model_providers.codeg]` that follows the managed
/// endpoint. A `[model.<id>]` of the user's own is never taken over.
pub(super) fn apply_grok_extra_models(
    doc: &mut toml_edit::Document,
    main_id: &str,
    settings: &GrokStructuredConfig,
) -> Result<(), AcpError> {
    let owned = grok_codeg_extra_ids(doc);
    let mut wanted: Vec<String> = Vec::new();
    let source: Vec<&str> = match settings.custom_extra_models.as_deref() {
        Some(ids) => ids.iter().map(|id| id.trim()).collect(),
        None => owned.iter().map(String::as_str).collect(),
    };
    for id in source {
        if !id.is_empty() && id != main_id && !wanted.iter().any(|w| w == id) {
            wanted.push(id.to_string());
        }
    }
    for id in owned.iter().filter(|id| id.as_str() != main_id) {
        if !wanted.contains(id) {
            remove_grok_model_block(doc, id);
        }
    }
    // A name the user's own table already holds stays theirs.
    wanted.retain(|id| owned.contains(id) || !grok_model_block_exists(doc, id));
    if wanted.is_empty() {
        remove_grok_codeg_provider(doc);
        return Ok(());
    }
    {
        let provider = grok_codeg_provider_table_mut(doc)?;
        grok_tbl_set_str(provider, "base_url", trimmed_opt(settings.custom_base_url.as_deref()));
        grok_tbl_set_str(provider, "api_key", trimmed_opt(settings.custom_api_key.as_deref()));
        grok_tbl_set_str(
            provider,
            "api_backend",
            trimmed_opt(settings.custom_api_backend.as_deref()),
        );
    }
    for id in &wanted {
        let tbl = grok_model_table_mut(doc, id)?;
        grok_tbl_set_str(tbl, "model", Some(id));
        grok_tbl_set_str(tbl, "model_provider", Some(GROK_CODEG_PROVIDER));
    }
    Ok(())
}

/// Remove every extra model codeg added, and its provider.
pub(super) fn remove_grok_extra_models(doc: &mut toml_edit::Document) {
    for id in grok_codeg_extra_ids(doc) {
        remove_grok_model_block(doc, &id);
    }
    remove_grok_codeg_provider(doc);
}

/// Mutable handle to `[model_providers.codeg]`, creating it (under an implicit
/// `[model_providers]`) as needed.
pub(super) fn grok_codeg_provider_table_mut(
    doc: &mut toml_edit::Document,
) -> Result<&mut dyn toml_edit::TableLike, AcpError> {
    let providers = &mut doc["model_providers"];
    if providers.is_none() {
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        *providers = toml_edit::Item::Table(parent);
    }
    let parent = providers.as_table_like_mut().ok_or_else(|| {
        AcpError::protocol("cannot write [model_providers.codeg]: [model_providers] is not a table")
    })?;
    if parent.get(GROK_CODEG_PROVIDER).is_none() {
        parent.insert(GROK_CODEG_PROVIDER, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    parent
        .get_mut(GROK_CODEG_PROVIDER)
        .and_then(|entry| entry.as_table_like_mut())
        .ok_or_else(|| {
            AcpError::protocol("cannot write [model_providers.codeg]: it exists but is not a table")
        })
}

/// What codeg writes in `[model_providers.codeg]`, and takes back once no
/// extra model rides it.
pub(super) const GROK_CODEG_PROVIDER_KEYS: [&str; 3] = ["base_url", "api_key", "api_backend"];

/// Take codeg's endpoint and key back out of its provider, and drop the
/// table once nothing else is in it. A key the user added
/// (`max_request_bytes`, `extra_headers`, …) stays for the next time codeg's
/// extras ride the provider: Grok accepts a provider no model names, and none
/// does once codeg's extras are gone.
pub(super) fn remove_grok_codeg_provider(doc: &mut toml_edit::Document) {
    let Some(parent) = doc
        .get_mut("model_providers")
        .and_then(|m| m.as_table_like_mut())
    else {
        return;
    };
    let Some(table) = parent
        .get_mut(GROK_CODEG_PROVIDER)
        .and_then(|entry| entry.as_table_like_mut())
    else {
        return;
    };
    for key in GROK_CODEG_PROVIDER_KEYS {
        table.remove(key);
    }
    if table.iter().next().is_some() {
        return;
    }
    parent.remove(GROK_CODEG_PROVIDER);
    if parent.iter().next().is_none() {
        doc.remove("model_providers");
    }
}

/// `[model.<id>].<key>` as a plain value item (an array of tables becomes an
/// inline array), so it can move into another block whatever its layout.
pub(super) fn grok_model_block_value(
    doc: &toml_edit::Document,
    id: &str,
    key: &str,
) -> Option<toml_edit::Item> {
    let item = doc
        .get("model")?
        .as_table_like()?
        .get(id)?
        .as_table_like()?
        .get(key)?
        .clone();
    item.into_value().ok().map(toml_edit::Item::Value)
}

/// True when `[model.<id>]` exists as a table (standard or inline).
pub(super) fn grok_model_block_exists(doc: &toml_edit::Document, id: &str) -> bool {
    doc.get("model")
        .and_then(|m| m.as_table_like())
        .and_then(|m| m.get(id))
        .map(|entry| entry.as_table_like().is_some())
        .unwrap_or(false)
}

/// Mutable handle to `[model.<id>]`, creating the implicit `[model]` parent and
/// the `<id>` sub-table as needed. Errors (rather than clobbering) if either
/// exists but is not a table.
pub(super) fn grok_model_table_mut<'a>(
    doc: &'a mut toml_edit::Document,
    id: &str,
) -> Result<&'a mut dyn toml_edit::TableLike, AcpError> {
    let model = &mut doc["model"];
    if model.is_none() {
        // Implicit so a `[model]` header is never emitted for the sub-tables.
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        *model = toml_edit::Item::Table(parent);
    }
    let parent = model.as_table_like_mut().ok_or_else(|| {
        AcpError::protocol("cannot write [model.<id>]: [model] exists but is not a table")
    })?;
    if parent.get(id).is_none() {
        parent.insert(id, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    parent
        .get_mut(id)
        .and_then(|entry| entry.as_table_like_mut())
        .ok_or_else(|| {
            AcpError::protocol(format!(
                "cannot write [model.{id}]: it exists but is not a table"
            ))
        })
}

/// Remove `[model.<id>]`; drop the now-empty `[model]` parent so no stray header
/// lingers.
pub(super) fn remove_grok_model_block(doc: &mut toml_edit::Document, id: &str) {
    let Some(parent) = doc.get_mut("model").and_then(|m| m.as_table_like_mut()) else {
        return;
    };
    parent.remove(id);
    if parent.iter().next().is_none() {
        doc.remove("model");
    }
}

/// Set (`Some`) / remove (`None`) a scalar string key in a table.
pub(super) fn grok_tbl_set_str(tbl: &mut dyn toml_edit::TableLike, key: &str, value: Option<&str>) {
    match value {
        Some(v) => {
            tbl.insert(key, toml_edit::value(v));
        }
        None => {
            tbl.remove(key);
        }
    }
}

/// Set (`Some`) / remove (`None`) an integer key in a table.
pub(super) fn grok_tbl_set_int(tbl: &mut dyn toml_edit::TableLike, key: &str, value: Option<i64>) {
    match value {
        Some(v) => {
            tbl.insert(key, toml_edit::value(v));
        }
        None => {
            tbl.remove(key);
        }
    }
}

/// Write the custom model's `reasoning_efforts` from the panel's level list.
/// Without it a model Grok's catalog doesn't describe advertises no effort
/// support over ACP, so the composer offers no effort selector for it.
///
///  - `None` leaves the key as it is (see `GrokStructuredConfig`; a rename
///    carries it over in [`apply_grok_custom_model`]);
///  - an empty list removes it, handing the levels back to Grok's catalog (see
///    [`GROK_REASONING_EFFORTS_KEY`]);
///  - a list that already matches the file level for level is left exactly as
///    written, so a save that never touched the levels cannot reformat a
///    hand-written `reasoning_efforts`;
///  - otherwise the key becomes one inline array in which each level still
///    listed keeps its existing entry verbatim (a table with its own `id` /
///    `label` / `description` / `default` stays that table), and each new level
///    is a bare string, which Grok gives its own id and label.
///
/// No per-entry `default` is written: `[models].default_reasoning_effort`, which
/// the panel already sets, outranks it for the default model, and this managed
/// model always is the default. Left unset, Grok starts on the first level.
pub(super) fn grok_tbl_set_reasoning_efforts(tbl: &mut dyn toml_edit::TableLike, levels: Option<&[String]>) {
    let Some(levels) = levels else {
        return;
    };
    let wanted: Vec<String> = levels
        .iter()
        .filter_map(|level| grok_effort_level(level))
        .collect();
    if wanted.is_empty() {
        tbl.remove(GROK_REASONING_EFFORTS_KEY);
        return;
    }
    // The current entries, each paired with the level it declares (`None` when
    // unreadable — such an entry is never kept by a rewrite).
    let mut existing: Vec<(Option<String>, Option<toml_edit::Value>)> =
        match tbl.get(GROK_REASONING_EFFORTS_KEY) {
            Some(toml_edit::Item::Value(toml_edit::Value::Array(entries))) => entries
                .iter()
                .map(|entry| (grok_edit_effort_level(entry), Some(entry.clone())))
                .collect(),
            Some(toml_edit::Item::ArrayOfTables(entries)) => entries
                .iter()
                .map(|entry| {
                    let entry = toml_edit::Value::InlineTable(entry.clone().into_inline_table());
                    (grok_edit_effort_level(&entry), Some(entry))
                })
                .collect(),
            _ => Vec::new(),
        };
    if existing
        .iter()
        .filter_map(|(level, _)| level.as_deref())
        .eq(wanted.iter().map(String::as_str))
    {
        return;
    }
    let mut entries = toml_edit::Array::new();
    for level in &wanted {
        let kept = existing
            .iter_mut()
            .find(|(existing_level, entry)| {
                entry.is_some() && existing_level.as_deref() == Some(level.as_str())
            })
            .and_then(|(_, entry)| entry.take());
        match kept {
            Some(entry) => entries.push(entry),
            None => entries.push(level.as_str()),
        }
    }
    tbl.insert(GROK_REASONING_EFFORTS_KEY, toml_edit::value(entries));
}

/// The level one `reasoning_efforts` entry declares, read the way Grok does: a
/// bare string is its own level, a table declares its `value`.
pub(super) fn grok_edit_effort_level(entry: &toml_edit::Value) -> Option<String> {
    if let Some(level) = entry.as_str() {
        return grok_effort_level(level);
    }
    grok_effort_level(entry.as_inline_table()?.get("value")?.as_str()?)
}

/// `Some(trimmed)` only when non-empty after trimming, else `None` (so an empty
/// field omits its key rather than writing `""`).
pub(super) fn trimmed_opt(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Set (`Some`) or remove (`None`) a scalar `[section].key` in a `toml_edit`
/// document. Uses the table-LIKE accessor so a standard `[section]` table AND an
/// inline `section = { … }` table are both edited in place (preserving their
/// other keys) rather than clobbered. A missing section is auto-created as a
/// table; a section that exists but is a scalar/array (incompatible) is an error
/// rather than a silent overwrite that would drop the user's value. The section
/// table itself is never removed — an empty `[ui]`/`[models]` is harmless.
pub(super) fn set_or_remove_grok_key(
    doc: &mut toml_edit::Document,
    section: &str,
    key: &str,
    value: Option<&str>,
) -> Result<(), AcpError> {
    match value {
        Some(v) => {
            let item = &mut doc[section];
            if item.is_none() {
                *item = toml_edit::Item::Table(toml_edit::Table::new());
            } else if item.as_table_like_mut().is_none() {
                return Err(AcpError::protocol(format!(
                    "cannot set [{section}].{key}: [{section}] exists but is not a table"
                )));
            }
            if let Some(table) = item.as_table_like_mut() {
                table.insert(key, toml_edit::value(v));
            }
        }
        None => {
            if let Some(table) = doc.get_mut(section).and_then(|item| item.as_table_like_mut())
            {
                table.remove(key);
            }
        }
    }
    Ok(())
}

/// Integer twin of [`set_or_remove_grok_key`], for numeric `[section].key`s such
/// as `[session].auto_compact_threshold_percent`. Same table-like handling: a
/// missing section is auto-created; an incompatible non-table section errors
/// rather than being clobbered.
pub(super) fn set_or_remove_grok_number(
    doc: &mut toml_edit::Document,
    section: &str,
    key: &str,
    value: Option<i64>,
) -> Result<(), AcpError> {
    match value {
        Some(v) => {
            let item = &mut doc[section];
            if item.is_none() {
                *item = toml_edit::Item::Table(toml_edit::Table::new());
            } else if item.as_table_like_mut().is_none() {
                return Err(AcpError::protocol(format!(
                    "cannot set [{section}].{key}: [{section}] exists but is not a table"
                )));
            }
            if let Some(table) = item.as_table_like_mut() {
                table.insert(key, toml_edit::value(v));
            }
        }
        None => {
            if let Some(table) = doc.get_mut(section).and_then(|item| item.as_table_like_mut())
            {
                table.remove(key);
            }
        }
    }
    Ok(())
}
