//! Grok's selectors: the model and reasoning-effort pickers built from the
//! session answer's `x.ai/sessionConfig`, the `session/set_model` that moves
//! either, and the `_x.ai/models/update` catalog broadcast folded into them.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

use crate::acp::connection::{current_config_option_values, SetterOutcome};
use crate::acp::dialect::selectors::{
    edit_options, model_selector, select_offers_other, set_select_current, EFFORT_OPTION_ID,
    MODEL_OPTION_ID,
};
use crate::acp::dialect::{AgentRequests, DialectHost, SelectorSource, SessionEvents};
use crate::acp::provider_binding::LaunchProvider;
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    AcpEvent, GrokModelCatalog, GrokModelSpec, SessionConfigKindInfo, SessionConfigOptionInfo,
    SessionConfigSelectInfo, SessionConfigSelectOptionInfo,
};

/// Synthesized config-option id for Grok's model picker (drives the composer's
/// grouped model selector via the frontend's `isModelConfigOption`).
pub(crate) const GROK_MODEL_OPTION_ID: &str = MODEL_OPTION_ID;

/// Synthesized config-option id for Grok's per-session reasoning-effort selector.
/// Grok ships effort choices in `x.ai/sessionConfig` under `category:"mode"`
/// (ids `low`/`medium`/`high`), and applies a live override via the
/// `session/set_model` request's `_meta.reasoningEffort` — so effort is a live
/// composer control, not just a global config.toml default.
pub(crate) const GROK_EFFORT_OPTION_ID: &str = EFFORT_OPTION_ID;

/// Grok partitions its models by `agentType` (e.g. `grok-4.5` → `grok-build-plan`,
/// `grok-composer-2.5-fast` → `cursor`). A session may switch models freely until
/// its first turn, after which it is locked to the agent type it started with;
/// a later cross-agent-type `session/set_model` is then rejected with a stable
/// `data.code` of `MODEL_SWITCH_INCOMPATIBLE_AGENT` (`suggestion: start_new_session`).
/// Grok's own `x.ai/sessionConfig` still lists every model regardless of type, so
/// the composer offers them all and we detect this specific rejection to handle
/// it gracefully rather than leaking a raw JSON-RPC error.
pub(crate) fn is_grok_incompatible_agent_switch(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|d| d.get("code"))
        .and_then(|c| c.as_str())
        == Some("MODEL_SWITCH_INCOMPATIBLE_AGENT")
}

/// Canonical, composer-facing label for a Grok reasoning-effort tier id. Aligns
/// the composer with the settings panel's `grok.effort*` wording
/// (Low/Medium/High/Max); unknown ids fall back to the id itself. Grok's own
/// richer per-tier text (e.g. "Highest implementation quality…") is kept as the
/// option *description*, not the name.
pub(crate) fn grok_effort_label(id: &str) -> &str {
    match id {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Max",
        other => other,
    }
}

/// Canonical composer-facing *description* (sub-text) for a Grok reasoning-effort
/// tier. Grok ships its own per-tier `description` only for the models switchable
/// `reasoningEfforts`; the model default that lives OUTSIDE that list — grok-4.5's
/// `xhigh`/Max — carries none, so the front-injected option would otherwise be the
/// only tier with no sub-text. This supplies a fitting one (and doubles as a
/// fallback if grok ever omits a switchable tier's description). Unknown ids get
/// `None`. Grok's own, more specific text always takes precedence over this.
pub(crate) fn grok_effort_description(id: &str) -> Option<&'static str> {
    match id {
        "low" => Some("Quick, fast responses"),
        "medium" => Some("Balanced speed and quality"),
        "high" => Some("Extensive reasoning for high quality"),
        "xhigh" => Some("Maximum reasoning for the most complex tasks"),
        _ => None,
    }
}

/// Parse Grok's raw top-level `models` (from a session-establishment response)
/// into a per-`modelId` spec map: reasoning-effort capability plus the model's
/// own context window. Absent `models` / `availableModels` → empty map (caller
/// falls back to the flat `x.ai/sessionConfig` effort list). Missing `_meta`
/// fields degrade gracefully (`supports=false` / `default=None` / `options=[]` /
/// `context_window=None`).
pub(crate) fn parse_grok_model_specs(models: Option<&Value>) -> HashMap<String, GrokModelSpec> {
    let mut out = HashMap::new();
    let Some(list) = models
        .and_then(|m| m.get("availableModels"))
        .and_then(|v| v.as_array())
    else {
        return out;
    };
    for m in list {
        let Some(model_id) = m.get("modelId").and_then(|v| v.as_str()) else {
            continue;
        };
        let meta = m.get("_meta");
        let supports = meta
            .and_then(|x| x.get("supportsReasoningEffort"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let default = meta
            .and_then(|x| x.get("reasoningEffort"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let mut options = Vec::new();
        if let Some(efforts) = meta
            .and_then(|x| x.get("reasoningEfforts"))
            .and_then(|v| v.as_array())
        {
            for e in efforts {
                let Some(id) = e.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let label = e
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or(id)
                    .to_string();
                let description = e
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                options.push((id.to_string(), label, description));
            }
        }
        out.insert(
            model_id.to_string(),
            GrokModelSpec {
                options,
                default,
                supports,
                context_window: meta
                    .and_then(|x| x.get("totalContextTokens"))
                    .and_then(|v| v.as_u64())
                    .filter(|window| *window > 0),
            },
        );
    }
    out
}

/// Build the reasoning-effort selector for `model_id` from the per-model spec
/// map, or `None` if the model is absent from the map or does not support
/// effort. Options are the model's switchable `reasoningEfforts` (relabeled via
/// [`grok_effort_label`], keeping grok's own copy as the description); the model
/// default is injected at the FRONT when it isn't already listed, so a default
/// that lives OUTSIDE the switchable set — grok-4.5's `xhigh` — stays selectable
/// and the current value is always representable. `current_value` = the model
/// default (or the first option).
pub(crate) fn build_grok_effort_option(
    model_id: &str,
    specs: &HashMap<String, GrokModelSpec>,
) -> Option<SessionConfigOptionInfo> {
    let spec = specs.get(model_id)?;
    if !spec.supports {
        return None;
    }
    let mut options: Vec<SessionConfigSelectOptionInfo> = spec
        .options
        .iter()
        .map(|(id, _grok_label, desc)| SessionConfigSelectOptionInfo {
            value: id.clone(),
            name: grok_effort_label(id).to_string(),
            // Grok's own per-tier text wins; canonical fallback fills any gap.
            description: desc
                .clone()
                .or_else(|| grok_effort_description(id).map(str::to_string)),
            reasoning_efforts: None,
        })
        .collect();
    if let Some(def) = &spec.default {
        if !options.iter().any(|o| &o.value == def) {
            options.insert(
                0,
                SessionConfigSelectOptionInfo {
                    value: def.clone(),
                    name: grok_effort_label(def).to_string(),
                    // The injected default (grok-4.5's `xhigh`) is absent from grok's
                    // switchable list, so it has no grok description — supply ours.
                    description: grok_effort_description(def).map(str::to_string),
                    reasoning_efforts: None,
                },
            );
        }
    }
    if options.is_empty() {
        return None;
    }
    let current_value = spec
        .default
        .clone()
        .unwrap_or_else(|| options[0].value.clone());
    Some(SessionConfigOptionInfo {
        id: GROK_EFFORT_OPTION_ID.to_string(),
        name: "Reasoning effort".to_string(),
        description: None,
        category: Some("mode".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value,
            options,
            groups: Vec::new(),
        }),
        // Grok's per-model default IS `current_value` here, so a recommendation
        // would only repeat the checkmark.
        recommended_value: None,
    })
}

/// Re-point the effort selector in `opts` at `model_id`: drop any existing
/// effort selector, then append a freshly-built one iff the model supports
/// effort. The model selector is untouched and effort stays LAST (matching
/// `synthesize_grok_config_options`' ordering). Used on a mid-session model
/// switch, where grok never re-sends per-model effort data.
pub(crate) fn set_grok_effort_selector_for_model(
    opts: &mut Vec<SessionConfigOptionInfo>,
    model_id: &str,
    specs: &HashMap<String, GrokModelSpec>,
) {
    opts.retain(|o| o.id != GROK_EFFORT_OPTION_ID);
    if let Some(effort) = build_grok_effort_option(model_id, specs) {
        opts.push(effort);
    }
}

/// `_x.ai/models/update` — Grok's model catalog broadcast. Connection-level: it
/// carries NO `sessionId` (see [`apply_grok_model_catalog`]).
pub(crate) const GROK_MODELS_UPDATE_METHOD: &str = "_x.ai/models/update";

/// Read a `_x.ai/models/update` broadcast. As grok 1.0.40 sends it (captured
/// live):
///
///   {"currentModelId": "grok-4.7",
///    "availableModels": [{"modelId", "name", "description",
///                         "_meta": {"totalContextTokens", "agentType",
///                                   "supportsReasoningEffort", "reasoningEffort",
///                                   "reasoningEfforts": [{"id", "value", "label",
///                                                         "description",
///                                                         "default"}]}}]}
///
/// — the entry shape of a handshake's `models`, custom `[model.<id>]` endpoints
/// included. `None` when it names no usable model (`availableModels` missing,
/// malformed or empty, or no entry with a model id), so a bad frame can never
/// wipe the picker. `currentModelId` is deliberately not read; see
/// [`fold_grok_catalog_into_picker`].
pub(crate) fn parse_grok_model_catalog(params: &Value) -> Option<GrokModelCatalog> {
    let entries = params.get("availableModels")?.as_array()?;
    let mut models: Vec<SessionConfigSelectOptionInfo> = Vec::new();
    for entry in entries {
        let Some(model_id) = entry
            .get("modelId")
            .and_then(|v| v.as_str())
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if models.iter().any(|row| row.value == model_id) {
            continue;
        }
        let name = entry
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(model_id);
        models.push(SessionConfigSelectOptionInfo {
            value: model_id.to_string(),
            name: name.to_string(),
            description: None,
            reasoning_efforts: None,
        });
    }
    if models.is_empty() {
        return None;
    }
    Some(GrokModelCatalog {
        models,
        specs: parse_grok_model_specs(Some(params)),
    })
}

/// Fold a catalog broadcast's specs into the session's.
///
/// What a model OFFERS — its efforts, whether it takes one, its window — comes
/// from the broadcast: it is the newer catalog, and the only source for a model
/// the handshake did not know. A `default` the session already had for a model
/// is kept, though: a handshake's per-model `reasoningEffort` folds in the
/// session's own effort (`default_reasoning_effort` included — a live 1.0.40
/// handshake said `xhigh` where the broadcast after it said `high`), while the
/// broadcast's is the bare catalog default. Models the broadcast no longer
/// lists keep their spec: the session may still be running on one.
pub(crate) fn fold_grok_catalog_specs(
    specs: &mut HashMap<String, GrokModelSpec>,
    catalog: &HashMap<String, GrokModelSpec>,
) {
    for (model_id, fresh) in catalog {
        let default = specs
            .get(model_id)
            .and_then(|known| known.default.clone())
            .or_else(|| fresh.default.clone());
        specs.insert(
            model_id.clone(),
            GrokModelSpec {
                default,
                ..fresh.clone()
            },
        );
    }
}

/// Fold a catalog broadcast into a Grok picker: the model rows become the
/// catalog's, and nothing the session chose moves.
///
/// * The checkmark stays on the model the picker shows, and nothing here sends
///   `session/set_model`. The broadcast's `currentModelId` is grok's
///   process-wide pick, not a switch of this session; grok's own pager does not
///   move its selection on it either. A session whose model the catalog no
///   longer lists is still running on it, so its row is kept, first, rather
///   than dropped — the pager keeps it displayed too.
/// * The effort selector is rebuilt from the current model's refreshed spec but
///   keeps the value it shows — the user's pick, or the session's own effort —
///   even if the refreshed list no longer offers it, the way
///   [`build_grok_effort_option`] keeps an out-of-list default. The catalog's
///   default only fills in where there was no effort selector to keep a value
///   from. A model with no spec keeps its effort selector as it is.
///
/// A list with no model selector is left alone: a broadcast refreshes a
/// picker, it never invents one.
pub(crate) fn fold_grok_catalog_into_picker(
    opts: &mut Vec<SessionConfigOptionInfo>,
    catalog: &GrokModelCatalog,
    specs: &HashMap<String, GrokModelSpec>,
) {
    let Some(model) = opts
        .iter_mut()
        .filter(|o| o.id == GROK_MODEL_OPTION_ID)
        .find_map(|o| match &mut o.kind {
            SessionConfigKindInfo::Select(sel) => Some(sel),
            SessionConfigKindInfo::Boolean(_) => None,
        })
    else {
        return;
    };
    let current = model.current_value.clone();
    let mut rows = catalog.models.clone();
    if !rows.iter().any(|row| row.value == current) {
        rows.insert(
            0,
            kept_select_row(&model.options, &current, || current.clone(), None),
        );
    }
    model.options = rows;

    if !specs.contains_key(&current) {
        return;
    }
    let kept_effort = opts
        .iter()
        .filter(|o| o.id == GROK_EFFORT_OPTION_ID)
        .find_map(|o| match &o.kind {
            SessionConfigKindInfo::Select(sel) => Some((
                sel.current_value.clone(),
                kept_select_row(
                    &sel.options,
                    &sel.current_value,
                    || grok_effort_label(&sel.current_value).to_string(),
                    grok_effort_description(&sel.current_value),
                ),
            )),
            SessionConfigKindInfo::Boolean(_) => None,
        });
    opts.retain(|o| o.id != GROK_EFFORT_OPTION_ID);
    let Some(mut effort) = build_grok_effort_option(&current, specs) else {
        return;
    };
    if let (Some((value, row)), SessionConfigKindInfo::Select(sel)) =
        (kept_effort, &mut effort.kind)
    {
        if !sel.options.iter().any(|o| o.value == value) {
            sel.options.insert(0, row);
        }
        sel.current_value = value;
    }
    opts.push(effort);
}

/// The row `value` already has in `rows`, or a fresh one named by `name` — for
/// a value a refreshed list no longer offers but the picker still shows.
pub(crate) fn kept_select_row(
    rows: &[SessionConfigSelectOptionInfo],
    value: &str,
    name: impl FnOnce() -> String,
    description: Option<&str>,
) -> SessionConfigSelectOptionInfo {
    rows.iter()
        .find(|row| row.value == value)
        .cloned()
        .unwrap_or_else(|| SessionConfigSelectOptionInfo {
            value: value.to_string(),
            name: name(),
            description: description.map(str::to_string),
            reasoning_efforts: None,
        })
}

/// Grok does not emit the standard ACP `config_options` / `modes` channels that
/// codeg's generic composer-selector pipeline reads (which is why the composer
/// showed no selectors for Grok). Instead it ships its selectors in a
/// non-standard `_meta["x.ai/sessionConfig"].options` list — a flat array of
/// `{id, category, label, description?, selected}` covering both model choices
/// (`category:"model"`) and reasoning-effort choices (`category:"mode"`). Fold
/// that list into the same `SessionConfigOptionInfo` shape every other agent's
/// selectors flow through, so Grok reaches selector parity with zero new
/// frontend code. Returns `None` when there is no usable sessionConfig.
///
/// `reported_model` is the answer's `models.currentModelId`. It decides the
/// current model when no row is `selected`: since 1.0.88 a loaded or resumed
/// session keeps its saved model even when that model is no longer listed
/// (renamed or removed `[model.<id>]`, or a failed first catalog fetch), and
/// the answer then marks no row and sends no effort rows, where 1.0.77
/// switched the session to the default model. The first row would show a model
/// the session is not using, so the saved one is listed and shown instead.
pub(crate) fn synthesize_grok_config_options(
    meta: Option<&Map<String, Value>>,
    specs: &HashMap<String, GrokModelSpec>,
    reported_model: Option<&str>,
) -> Option<Vec<SessionConfigOptionInfo>> {
    let options = meta?
        .get("x.ai/sessionConfig")?
        .get("options")?
        .as_array()?;

    let mut model_opts: Vec<SessionConfigSelectOptionInfo> = Vec::new();
    let mut model_current: Option<String> = None;
    let mut effort_opts: Vec<SessionConfigSelectOptionInfo> = Vec::new();
    let mut effort_current: Option<String> = None;

    for opt in options {
        let Some(id) = opt.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        // Grok ships two composer selectors here: the MODEL list
        // (`category:"model"`) and the reasoning-EFFORT list (`category:"mode"`,
        // ids low/medium/high). Both are live over ACP — model via
        // `session/set_model`, effort via that request's `_meta.reasoningEffort`
        // (see `set_grok_model` / `set_grok_config_option`). Effort options only
        // appear when the current model advertises `supportsReasoningEffort`, so
        // the selector self-gates. Anything else is ignored.
        let (opts_vec, current) = match opt.get("category").and_then(|v| v.as_str()) {
            Some("model") => (&mut model_opts, &mut model_current),
            Some("mode") => (&mut effort_opts, &mut effort_current),
            _ => continue,
        };
        let label = opt.get("label").and_then(|v| v.as_str()).unwrap_or(id);
        if opt
            .get("selected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            *current = Some(id.to_string());
        }
        opts_vec.push(SessionConfigSelectOptionInfo {
            value: id.to_string(),
            name: label.to_string(),
            description: opt
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            reasoning_efforts: None,
        });
    }

    if model_current.is_none() {
        if let Some(id) = reported_model.filter(|id| !id.is_empty()) {
            if !model_opts.iter().any(|o| o.value == id) {
                model_opts.push(SessionConfigSelectOptionInfo {
                    value: id.to_string(),
                    name: id.to_string(),
                    description: None,
                    reasoning_efforts: None,
                });
            }
            model_current = Some(id.to_string());
        }
    }

    let mut result: Vec<SessionConfigOptionInfo> = Vec::new();
    // Current model id (the `selected` one, else the reported one, else the
    // first) — needed both for
    // the model selector's `current_value` and to pick the per-model effort spec.
    let current_model = model_current
        .clone()
        .or_else(|| model_opts.first().map(|o| o.value.clone()));
    if !model_opts.is_empty() {
        let current = current_model
            .clone()
            .unwrap_or_else(|| model_opts[0].value.clone());
        result.push(SessionConfigOptionInfo {
            id: GROK_MODEL_OPTION_ID.to_string(),
            name: "Model".to_string(),
            description: None,
            category: Some("model".to_string()),
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: current,
                options: model_opts,
                groups: Vec::new(),
            }),
            // `x.ai/sessionConfig` names no default beyond `selected`.
            recommended_value: None,
        });
    }
    // Effort selector. With per-model `specs` (parsed from the response's
    // top-level `models`), it follows the CURRENT model's advertised capability
    // — present/absent, its option set, and an `xhigh`-style out-of-list default
    // (see `build_grok_effort_option`). Without specs (no `models` in the
    // response) fall back to today's flat `x.ai/sessionConfig` "mode" list so
    // nothing regresses.
    if !specs.is_empty() {
        if let Some(effort) = current_model
            .as_deref()
            .and_then(|m| build_grok_effort_option(m, specs))
        {
            result.push(effort);
        }
    } else if !effort_opts.is_empty() {
        let current = effort_current.unwrap_or_else(|| effort_opts[0].value.clone());
        result.push(SessionConfigOptionInfo {
            id: GROK_EFFORT_OPTION_ID.to_string(),
            name: "Reasoning effort".to_string(),
            description: None,
            category: Some("mode".to_string()),
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: current,
                options: effort_opts,
                groups: Vec::new(),
            }),
            recommended_value: None,
        });
    }
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// Emit the picker a Grok session establishment built (grok's selectors are
/// synthesized as `Info` directly rather than mapped from schema
/// `SessionConfigOption`s), folded with the model catalog broadcast that came in
/// while it was being built, if one did.
///
/// The broadcast can land anywhere in an establishment — after the handshake
/// answered but before this emit, for one, when applying the saved preferences
/// awaits `session/set_model` — and the handshake may predate the catalog it
/// brings, so it waits in `SessionState::grok_catalog_broadcast`. It is taken
/// under the emit's own lock, so a broadcast either lands before (and is folded
/// in here) or after (and [`apply_grok_model_catalog`] folds it into this
/// picker), never in between.
pub(crate) async fn emit_grok_established_picker<E: SessionEvents + ?Sized>(
    events: &E,
    mut opts: Vec<SessionConfigOptionInfo>,
) {
    let build = move |s: &mut SessionState| {
        if let Some(catalog) = s.grok_catalog_broadcast.take() {
            let specs = s.grok_model_specs.get_or_insert_with(HashMap::new);
            fold_grok_catalog_specs(specs, &catalog.specs);
            fold_grok_catalog_into_picker(&mut opts, &catalog, specs);
        }
        Some(AcpEvent::SessionConfigOptions {
            config_options: opts,
        })
    };
    events.emit_built(Box::new(build)).await;
}

/// What a session answer makes of Grok's selectors.
pub(crate) struct GrokPicker {
    options: Vec<SessionConfigOptionInfo>,
    /// The per-model effort capability and window out of the answer's `models`;
    /// empty when it carries none (a typed `session/load` drops the field).
    specs: HashMap<String, GrokModelSpec>,
}

impl GrokPicker {
    /// `None` when the answer has no `x.ai/sessionConfig` to build one from.
    pub(crate) fn from_answer(source: &SelectorSource<'_>) -> Option<Self> {
        let specs = parse_grok_model_specs(source.models);
        let reported_model = source
            .models
            .and_then(|models| models.get("currentModelId"))
            .and_then(Value::as_str);
        let options = synthesize_grok_config_options(source.meta, &specs, reported_model)?;
        Some(Self { options, specs })
    }
}

/// Establish a session's selectors from its answer's picker: replay the saved
/// model and effort on Grok's own channel, then emit.
pub(crate) async fn establish_grok_selectors(
    host: &dyn DialectHost,
    source: SelectorSource<'_>,
    picker: GrokPicker,
) {
    let GrokPicker { mut options, specs } = picker;
    // Cache the per-model effort map so a later model switch can rebuild the
    // effort selector for the target model (grok ships it only at session
    // birth, and on a catalog broadcast). `None` when empty keeps the switch
    // path on the flat-fallback branch.
    host.state().write().await.grok_model_specs = (!specs.is_empty()).then(|| specs.clone());
    // Grok's picker comes from its handshake, not a config-option list: its
    // values are what the agent picked on its own, read before the replay below
    // rewrites them (see `SessionState::agent_chosen_config_values`).
    host.state().write().await.agent_chosen_config_values = current_config_option_values(&options);
    let (provider, from_elsewhere) = {
        let state = host.state().read().await;
        (state.launch_provider.clone(), state.from_elsewhere)
    };
    let saved = source.preferred_config_values;
    let left = (provider.is_some() || from_elsewhere)
        .then(|| leave_model(provider.as_ref(), saved, &options, &specs))
        .flatten();
    let choices = left.as_ref().map_or(saved, |(_, choices)| choices);
    apply_grok_preferred_options(host, source.session_id, &mut options, choices, &specs).await;
    if let Some((model, _)) = left {
        let on = current_grok_model_id_from_opts(&options);
        // On a provider the session is refused when it is still on it.
        if provider.is_some() || on.as_ref() != Some(&model) {
            take_off_menu(&mut options, &model);
        }
    }
    emit_grok_established_picker(host, options).await;
}

/// For a session that goes on with a model that isn't among those here (it ran
/// on another source): that model, and the choices to replay instead, with the
/// `saved` model where that is here, else the one the `provider`'s launch
/// names, else the first on the menu. `None` when its model is here, or nothing
/// is known to take its place.
fn leave_model(
    provider: Option<&LaunchProvider>,
    saved: &BTreeMap<String, String>,
    options: &[SessionConfigOptionInfo],
    specs: &HashMap<String, GrokModelSpec>,
) -> Option<(String, BTreeMap<String, String>)> {
    let menu = model_selector(options)?;
    if specs.is_empty() || specs.contains_key(&menu.current_value) {
        return None;
    }
    let is_here = |model: &&String| specs.contains_key(*model);
    let model = saved
        .get(GROK_MODEL_OPTION_ID)
        .filter(is_here)
        .or(provider.map(|provider| &provider.model))
        .or_else(|| menu.options.iter().map(|row| &row.value).find(is_here))?;
    let mut choices = saved.clone();
    choices.insert(GROK_MODEL_OPTION_ID.to_string(), model.clone());
    Some((menu.current_value.clone(), choices))
}

fn take_off_menu(options: &mut [SessionConfigOptionInfo], model: &str) {
    let picker = options.iter_mut().find(|option| option.id == GROK_MODEL_OPTION_ID);
    if let Some(SessionConfigKindInfo::Select(select)) = picker.map(|picker| &mut picker.kind) {
        select.options.retain(|row| row.value != model);
    }
}

/// Switch Grok's active model — and, optionally, its reasoning effort — via the
/// `session/set_model`, a method the stable ACP schema no longer carries (the
/// unstable session-model API was dropped in favour of config options), so it
/// goes out by name — grok still implements it.
///
/// Reasoning effort IS live-settable (verified against grok 0.2.99): a
/// `reasoning_effort` value carried in the request's `_meta.reasoningEffort`
/// (string `low`/`medium`/`high`) is applied on top of the model — grok logs
/// `applying reasoning_effort override from meta` and emits a `model_changed`
/// session notification echoing the effort. Passing `None` leaves the current
/// effort untouched (e.g. a pure model switch). The `~/.grok/config.toml`
/// `default_reasoning_effort` remains the at-birth global default this overrides.
async fn set_grok_model<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    model_id: &str,
    reasoning_effort: Option<&str>,
) -> Result<(), agent_client_protocol::Error> {
    let params = build_grok_set_model_params(session_id, model_id, reasoning_effort);
    agent.request("session/set_model", params).await?;
    Ok(())
}

/// Build the `session/set_model` params. A reasoning-effort override rides in
/// `_meta.reasoningEffort` (the exact key grok's sampling layer reads — verified
/// against 0.2.99); `None` omits `_meta` for a pure model switch.
pub(crate) fn build_grok_set_model_params(
    session_id: &str,
    model_id: &str,
    reasoning_effort: Option<&str>,
) -> Value {
    let mut params = serde_json::json!({
        "sessionId": session_id,
        "modelId": model_id,
    });
    if let Some(effort) = reasoning_effort {
        params["_meta"] = serde_json::json!({ "reasoningEffort": effort });
    }
    params
}

/// On reconnect, re-apply the user's last-picked Grok model AND reasoning effort
/// (both saved per agent by the frontend and shipped back as preferred config
/// values), reflecting each in its selector's `current_value`. Model is applied
/// first (a pure switch, effort untouched); effort is then re-applied on top of
/// the now-current model via `set_model`'s `_meta.reasoningEffort`.
async fn apply_grok_preferred_options<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    opts: &mut Vec<SessionConfigOptionInfo>,
    preferred_config_values: &BTreeMap<String, String>,
    specs: &HashMap<String, GrokModelSpec>,
) {
    // Model preference — a pure `set_model` (no effort override). On success we
    // also re-point the effort selector at the newly-preferred model (grok ships
    // per-model effort only at birth, never on set_model).
    // Skipped when it is already current, or the saved model is no longer offered.
    if let Some(pref) = preferred_config_values
        .get(GROK_MODEL_OPTION_ID)
        .filter(|pref| select_offers_other(opts, GROK_MODEL_OPTION_ID, pref))
    {
        match set_grok_model(agent, session_id, pref, None).await {
            Ok(()) => {
                set_select_current(opts, GROK_MODEL_OPTION_ID, pref);
                if !specs.is_empty() {
                    set_grok_effort_selector_for_model(opts, pref, specs);
                }
            }
            Err(e) => tracing::error!(target: "codeg_lib::acp::connection",
                "[ACP] failed to apply preferred grok model '{pref}' on connect: {e}"
            ),
        }
    }
    // Effort preference — re-applied on top of the (possibly just-switched)
    // current model. The effort selector was rebuilt above for that model, so an
    // unsupported model (no selector) or an unoffered value is skipped here.
    if let Some(pref) = preferred_config_values
        .get(GROK_EFFORT_OPTION_ID)
        .filter(|pref| select_offers_other(opts, GROK_EFFORT_OPTION_ID, pref))
    {
        if let Some(model_id) = current_grok_model_id_from_opts(opts) {
            match set_grok_model(agent, session_id, &model_id, Some(pref)).await {
                Ok(()) => set_select_current(opts, GROK_EFFORT_OPTION_ID, pref),
                Err(e) => tracing::error!(target: "codeg_lib::acp::connection",
                    "[ACP] failed to apply preferred grok effort '{pref}' on connect: {e}"
                ),
            }
        }
    }
}

/// The Grok model selector's current value, read from an in-memory options list.
pub(crate) fn current_grok_model_id_from_opts(opts: &[SessionConfigOptionInfo]) -> Option<String> {
    opts.iter()
        .find(|o| o.id == GROK_MODEL_OPTION_ID)
        .and_then(|o| {
            let SessionConfigKindInfo::Select(sel) = &o.kind else {
                return None;
            };
            Some(sel.current_value.clone())
        })
}

/// The Grok model selector's current value, read from the authoritative
/// `SessionState.config_options` snapshot — needed to carry a reasoning-effort
/// override on `session/set_model` (effort is applied relative to a model).
async fn current_grok_model_id<E: SessionEvents + ?Sized>(events: &E) -> Option<String> {
    let state = events.state().read().await;
    current_grok_model_id_from_opts(state.config_options.as_deref()?)
}

/// Route a composer config-option change for Grok. Both live selectors go
/// through `session/set_model`: the model selector switches the model, and the
/// reasoning-effort selector re-sends the current model with an
/// `_meta.reasoningEffort` override (the `~/.grok/config.toml`
/// `default_reasoning_effort` stays the at-birth global default). Re-emits the
/// options with the new `current_value` so the backend snapshot stays authoritative.
///
/// A cross-agent-type switch rejected on an established conversation
/// (`is_grok_incompatible_agent_switch`) is handled in-band: re-emit the
/// authoritative options to revert the composer's optimistic pick and surface a
/// friendly, recoverable `AcpEvent::Error` (localized by the frontend via
/// `GROK_INCOMPATIBLE_AGENT_ERROR_CODE`), returning `Ok` so the caller does not
/// also emit the raw JSON-RPC error. The saved model preference is left intact,
/// so the suggested "start a new session" actually lands on the picked model
/// (a fresh session applies the preference pre-turn, where the switch succeeds).
pub(crate) async fn set_grok_config_option<H: DialectHost + ?Sized>(
    host: &H,
    session_id: &str,
    config_id: &str,
    value_id: &str,
) -> Result<SetterOutcome, agent_client_protocol::Error> {
    // Resolve the `set_model` args for whichever selector changed. A model pick
    // is the model itself (no effort override); an effort pick re-sends the
    // current model carrying the new `_meta.reasoningEffort`. Any other id is a
    // no-op (defensive — the composer only offers these two).
    let (model_id, effort) = if config_id == GROK_MODEL_OPTION_ID {
        (value_id.to_string(), None)
    } else if config_id == GROK_EFFORT_OPTION_ID {
        match current_grok_model_id(host).await {
            Some(model_id) => (model_id, Some(value_id)),
            // No model known yet — nothing to carry the effort override on.
            None => return Ok(SetterOutcome::NotExecuted),
        }
    } else {
        return Ok(SetterOutcome::NotExecuted);
    };
    match set_grok_model(host, session_id, &model_id, effort).await {
        Ok(()) => {
            // Edited under the emit's own lock, from the picker as it is now: a
            // model catalog broadcast refreshes it from the connection's
            // dispatch task, and re-emitting a list read before that would
            // undo the refresh (see `apply_grok_model_catalog`).
            edit_options(host, |opts, state| {
                set_select_current(opts, config_id, value_id);
                // A MODEL switch must re-point the effort selector at the new
                // model — grok never re-sends per-model effort data on
                // set_model. An EFFORT change leaves the list shape alone; no
                // specs ⇒ leave as-is (flat-fallback session).
                if config_id == GROK_MODEL_OPTION_ID {
                    if let Some(specs) = &state.grok_model_specs {
                        set_grok_effort_selector_for_model(opts, value_id, specs);
                    }
                }
                true
            })
            .await;
            // `set_model` succeeded, but grok's answer carries no option list.
            Ok(SetterOutcome::Accepted)
        }
        Err(e) if is_grok_incompatible_agent_switch(&e) => {
            emit_grok_incompatible_agent_switch(host).await;
            Ok(SetterOutcome::Refused {
                message: GROK_INCOMPATIBLE_AGENT_SWITCH_MESSAGE.to_string(),
            })
        }
        Err(e) => Err(e),
    }
}

/// Stable `AcpEvent::Error` code the frontend localizes when a Grok model switch
/// is rejected because the conversation is already bound to a different agent
/// type (see `is_grok_incompatible_agent_switch`). Recoverable, not terminal.
pub(crate) const GROK_INCOMPATIBLE_AGENT_ERROR_CODE: &str = "grok_model_switch_incompatible_agent";

/// What the recoverable error of a refused cross-agent-type Grok model switch
/// says (localized by the frontend through its code).
pub(crate) const GROK_INCOMPATIBLE_AGENT_SWITCH_MESSAGE: &str =
    "Cannot switch to that model in an existing conversation. Start a new session to use it.";

/// Recover from a Grok cross-agent-type model-switch rejection: revert the
/// composer's optimistic selection by re-emitting the authoritative (unchanged)
/// options, then surface a friendly, recoverable error the frontend localizes
/// via `GROK_INCOMPATIBLE_AGENT_ERROR_CODE`. Split out of `set_grok_config_option`
/// so it can be unit-tested without a live ACP connection.
pub(crate) async fn emit_grok_incompatible_agent_switch<E: SessionEvents + ?Sized>(events: &E) {
    // Re-emit the options as they stand, read under the emit's own write lock:
    // a separate read first would race a model catalog broadcast refreshing the
    // picker in between, and re-emit the list from before it. `current_value`
    // is unchanged because the switch never took effect.
    edit_options(events, |_, _| true).await;
    let error = |state: &mut SessionState| {
        Some(AcpEvent::Error {
            message: GROK_INCOMPATIBLE_AGENT_SWITCH_MESSAGE.to_string(),
            agent_type: state.agent_type.to_string(),
            code: Some(GROK_INCOMPATIBLE_AGENT_ERROR_CODE.to_string()),
            details: None,
            // Recoverable: the conversation continues on its current model.
            terminal: false,
        })
    };
    events.emit_built(Box::new(error)).await;
}

/// Fold one `_x.ai/models/update` ([`GROK_MODELS_UPDATE_METHOD`]) into the
/// connection's state: always into the session's model specs and the
/// establishment slot, and into the picker on screen if there is one — emitted
/// only when that changed it, so a repeated broadcast is a no-op (issue #876).
///
/// Grok fetches its catalog after startup, and again when its login changes —
/// after refreshing an expired token, for one — and announces every fetch on
/// this method, typically several identical frames within milliseconds. A
/// session established before the fetch landed was handed whatever catalog grok
/// had then, which can be only its bundled models: loaded on an expired token,
/// a session showed Grok 4.6 and 4.5 while the catalog that arrived 0.7s later
/// also had both 4.7 models.
///
/// The broadcast names no session. The per-session router matches on
/// `params.sessionId`, so it never claimed this frame, nothing else did either,
/// and the runtime dropped it unhandled: the picker kept the handshake's list
/// for the life of the connection. It has to be claimed on the connection-level
/// chain (`AcpDialect::connection_frame`) — a message without a `sessionId` is
/// never parked for a router added later. A connection drives one grok process
/// and the catalog is that process's, so the broadcast belongs to whatever
/// session the connection holds or is establishing; for the latter it waits in
/// `SessionState::grok_catalog_broadcast`.
///
/// Folded inline on the dispatch loop rather than spawned: in arrival order,
/// each frame folds against the state the one before it left, which is what
/// makes a repeat a no-op. It takes nothing but the session state's lock, which
/// the permission handler on this same loop already takes inline
/// (`handle_permission_request`).
pub(crate) async fn apply_grok_model_catalog<E: SessionEvents + ?Sized>(
    events: &E,
    params: &Value,
) {
    let Some(catalog) = parse_grok_model_catalog(params) else {
        tracing::debug!(target: "codeg_lib::acp::connection", "[ACP][grok] model catalog broadcast lists no usable model; ignored");
        return;
    };
    let models = catalog.models.len();
    let build = move |s: &mut SessionState| {
        let specs = s.grok_model_specs.get_or_insert_with(HashMap::new);
        fold_grok_catalog_specs(specs, &catalog.specs);
        let picker = s.config_options.as_ref().and_then(|shown| {
            let mut next = shown.clone();
            fold_grok_catalog_into_picker(&mut next, &catalog, specs);
            (next != *shown).then_some(next)
        });
        s.grok_catalog_broadcast = Some(catalog);
        picker.map(|config_options| AcpEvent::SessionConfigOptions { config_options })
    };
    if events.emit_built(Box::new(build)).await {
        tracing::info!(target: "codeg_lib::acp::connection",
            models,
            "[ACP][grok] model catalog broadcast refreshed the model picker"
        );
    } else {
        tracing::debug!(target: "codeg_lib::acp::connection",
            models,
            "[ACP][grok] model catalog broadcast left the model picker as it was"
        );
    }
}
