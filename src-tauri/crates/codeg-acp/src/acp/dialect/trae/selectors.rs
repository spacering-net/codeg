//! TRAE CLI's Max Mode on the wire: the setter that moves the session between
//! a model's standard and max variant, and the establishment that restores the
//! saved one.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    trae_max_mode_support, TraeModelSelection, TRAE_CONTEXT_WINDOW_OPTION_ID, TRAE_MAX_MODE_OFF,
    TRAE_MAX_MODE_ON, TRAE_MAX_MODE_OPTION_ID, TRAE_MAX_VARIANT, TRAE_STANDARD_CONTEXT_WINDOW,
};
use crate::acp::connection::{
    current_config_option_values, map_session_config_options, SetterOutcome,
};
use crate::acp::dialect::selectors::{
    session_model_ids, set_session_model, update_option, MODEL_OPTION_ID,
};
use crate::acp::dialect::{DialectHost, SelectorSource};
use crate::models::agent::AgentType;

/// Apply a composer selector change for TRAE CLI. The Max Mode switch
/// ([`TRAE_MAX_MODE_OPTION_ID`]) goes out as `session/set_model`; every other
/// selector is a standard config option. A model or effort change re-sends the
/// max variant afterwards while it is on: `set_config_option` names neither the
/// variant nor the session-model id it lands on, so codeg does not rely on the
/// variant surviving it.
pub(crate) async fn set_trae_config_option(
    host: &dyn DialectHost,
    session_id: &str,
    config_id: &str,
    value_id: &str,
) -> Result<SetterOutcome, agent_client_protocol::Error> {
    if config_id == TRAE_MAX_MODE_OPTION_ID {
        let on = match value_id {
            TRAE_MAX_MODE_ON => true,
            TRAE_MAX_MODE_OFF => false,
            _ => return Ok(SetterOutcome::NotExecuted),
        };
        let selection = {
            let guard = host.state().read().await;
            guard
                .config_options
                .as_deref()
                .and_then(TraeModelSelection::from_options)
        };
        let Some(selection) = selection else {
            return Ok(SetterOutcome::NotExecuted);
        };
        let moved_effort = set_trae_variant(host, session_id, &selection, on).await?;
        host.state().write().await.trae_max_mode = on;
        update_option(host, TRAE_MAX_MODE_OPTION_ID, value_id).await;
        if let Some(effort) = moved_effort {
            show_trae_effort(host, &effort).await;
        }
        return Ok(SetterOutcome::Accepted);
    }
    let reassert_max = {
        let guard = host.state().read().await;
        guard.trae_max_mode
            && guard.config_options.as_deref().is_some_and(|options| {
                options.iter().any(|o| {
                    o.id == config_id
                        && (o.id == MODEL_OPTION_ID
                            || matches!(o.category.as_deref(), Some("model" | "thought_level")))
                })
            })
    };
    let outcome = host
        .set_standard_option(session_id, config_id, value_id)
        .await?;
    // The answer's list has been emitted by now: when its model has no max
    // variant, the dialect's shaping (`attach_trae_max_mode`) has already
    // switched the session to the standard one, and there is nothing to
    // re-send.
    if reassert_max {
        let selection = {
            let guard = host.state().read().await;
            guard
                .trae_max_mode
                .then(|| {
                    guard
                        .config_options
                        .as_deref()
                        .and_then(TraeModelSelection::from_options)
                })
                .flatten()
        };
        if let Some(selection) = selection {
            match set_trae_variant(host, session_id, &selection, true).await {
                Ok(Some(effort)) => show_trae_effort(host, &effort).await,
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(target: "codeg_lib::acp::connection",
                        "[ACP][{}] failed to keep max mode on for '{}': {e}",
                        AgentType::Trae,
                        selection.model
                    );
                    host.state().write().await.trae_max_mode = false;
                    update_option(host, TRAE_MAX_MODE_OPTION_ID, TRAE_MAX_MODE_OFF).await;
                }
            }
        }
    }
    Ok(outcome)
}

/// Put the session in `selection`'s max or standard variant with
/// `session/set_model`. Returns the effort the max variant runs at when it is
/// not the one the selector shows (see
/// [`TraeModelSelection::max_session_model`]), for the caller to show; an
/// error when TRAE lists no max variant of the model.
async fn set_trae_variant(
    host: &dyn DialectHost,
    session_id: &str,
    selection: &TraeModelSelection,
    max: bool,
) -> Result<Option<String>, agent_client_protocol::Error> {
    if !max {
        set_session_model(host, session_id, &selection.session_model_id(false)).await?;
        return Ok(None);
    }
    let listed = host.state().read().await.trae_session_model_ids.clone();
    let (model_id, effort) = selection.max_session_model(&listed).ok_or_else(|| {
        agent_client_protocol::util::internal_error(format!(
            "TRAE CLI lists no max variant of model `{}`",
            selection.model
        ))
    })?;
    // TRAE answers `{}`; an id it lists but cannot run is an error.
    set_session_model(host, session_id, &model_id).await?;
    Ok(effort.filter(|effort| selection.effort.as_ref() != Some(effort)))
}

/// Show `effort` in the session's reasoning-effort selector: the one a max
/// variant runs at in place of the effort picked (TRAE says nothing of the
/// move). The effort set on connect stops being one to defend (see
/// `SessionState::asserted_config_values`): codeg moved it itself.
async fn show_trae_effort(host: &dyn DialectHost, effort: &str) {
    let id = {
        let mut guard = host.state().write().await;
        let id = guard.config_options.as_deref().and_then(|options| {
            options
                .iter()
                .find(|o| o.category.as_deref() == Some("thought_level"))
                .map(|o| o.id.clone())
        });
        if let Some(id) = &id {
            guard.asserted_config_values.remove(id);
        }
        id
    };
    if let Some(id) = id {
        update_option(host, &id, effort).await;
    }
}

/// Establish TRAE CLI's selectors: replay the saved standard options, then put
/// the session in the variant the user asked for — the saved Max Mode pick,
/// or else the one TRAE CLI started in (`traecli.toml`'s
/// `model_backend_variant`, which `session/new` honours) — re-sending it when
/// the replay moved the model or effort under it.
pub(crate) async fn establish_trae_selectors(host: &dyn DialectHost, source: SelectorSource<'_>) {
    let SelectorSource {
        models: session_models,
        preferred_config_values,
        initial_config_options,
        ..
    } = source;
    host.state().write().await.trae_session_model_ids = session_model_ids(session_models)
        .into_iter()
        .map(str::to_string)
        .collect();
    let initial = map_session_config_options(initial_config_options);
    let initial_selection = TraeModelSelection::from_options(&initial);
    let started_max = trae_max_mode_support(initial_config_options).is_some()
        && initial_selection.as_ref().is_some_and(|selection| {
            session_models
                .and_then(|models| models.get("currentModelId"))
                .and_then(Value::as_str)
                .is_some_and(|current| selection.runs_max(current))
        });
    // What the agent picked on its own, read before the replay below rewrites
    // it (see `SessionState::agent_chosen_config_values`), its variant
    // included.
    let mut agent_chosen = current_config_option_values(&initial);
    if trae_max_mode_support(initial_config_options).is_some() {
        let value = if started_max { TRAE_MAX_MODE_ON } else { TRAE_MAX_MODE_OFF };
        agent_chosen.insert(TRAE_MAX_MODE_OPTION_ID.to_string(), value.to_string());
    }
    host.state().write().await.agent_chosen_config_values = agent_chosen;
    // The switch is no TRAE config option: replayed by the shared pipeline it
    // would go out as a `session/set_config_option` TRAE rejects.
    let mut standard_prefs: BTreeMap<String, String> = preferred_config_values
        .iter()
        .filter(|(id, _)| id.as_str() != TRAE_MAX_MODE_OPTION_ID)
        .map(|(id, value)| (id.clone(), value.clone()))
        .collect();
    // Where TRAE has its own `context_window` option (0.225.0), a Max Mode
    // pick saved before it is that option's pick, unless one was saved for it.
    let native_window = initial_config_options
        .iter()
        .any(|option| option.id.to_string() == TRAE_CONTEXT_WINDOW_OPTION_ID);
    if native_window && !standard_prefs.contains_key(TRAE_CONTEXT_WINDOW_OPTION_ID) {
        if let Some(saved) = preferred_config_values.get(TRAE_MAX_MODE_OPTION_ID) {
            let window = if saved == TRAE_MAX_MODE_ON {
                TRAE_MAX_VARIANT
            } else {
                TRAE_STANDARD_CONTEXT_WINDOW
            };
            standard_prefs.insert(TRAE_CONTEXT_WINDOW_OPTION_ID.to_string(), window.to_string());
        }
    }
    let updated = host
        .replay_preferences(SelectorSource {
            preferred_config_values: &standard_prefs,
            ..source
        })
        .await;
    let want_max = preferred_config_values
        .get(TRAE_MAX_MODE_OPTION_ID)
        .map_or(started_max, |value| value == TRAE_MAX_MODE_ON);
    let selection = TraeModelSelection::from_options(&map_session_config_options(&updated));
    let moved = selection != initial_selection;
    let mut moved_effort = None;
    let on = match selection.filter(|_| trae_max_mode_support(&updated).is_some()) {
        Some(selection) if want_max != started_max || (want_max && moved) => {
            match set_trae_variant(host, source.session_id, &selection, want_max).await {
                Ok(effort) => {
                    moved_effort = effort;
                    want_max
                }
                Err(e) => {
                    tracing::error!(target: "codeg_lib::acp::connection",
                        "[ACP][{}] failed to apply max mode {} for '{}' on connect: {e}",
                        AgentType::Trae,
                        if want_max { "on" } else { "off" },
                        selection.model
                    );
                    started_max && !moved
                }
            }
        }
        Some(_) => want_max,
        None => false,
    };
    host.state().write().await.trae_max_mode = on;
    host.emit_options(updated).await;
    if let Some(effort) = moved_effort {
        show_trae_effort(host, &effort).await;
    }
}
