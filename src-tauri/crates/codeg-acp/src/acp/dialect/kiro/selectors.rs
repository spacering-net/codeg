//! Kiro's selectors, all built by codeg: its agent configs (the ACP modes),
//! its models (the session answer's legacy `models`), and the thinking and
//! effort settings its `_kiro.dev/metadata` reports for the model in use. Each
//! is moved on the channel Kiro takes it on; none is a config option of its.

use std::collections::BTreeMap;

use agent_client_protocol::schema::v1::SessionModeState;
use serde_json::Value;

use super::KIRO_MODE_OPTION_ID;
use crate::acp::connection::{
    current_config_option_values, map_session_config_options, visible_config_options, SetterOutcome,
};
use crate::acp::dialect::selectors::{
    edit_options, mode_state_option, select_offers_other, session_model_state_option,
    set_select_current, set_session_mode, set_session_model, update_option, EFFORT_OPTION_ID,
    MODEL_OPTION_ID,
};
use crate::acp::dialect::{AgentRequests, DialectHost, SelectorSource, SessionEvents};
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    AcpEvent, KiroReasoning, SessionConfigKindInfo, SessionConfigOptionInfo,
    SessionConfigSelectInfo, SessionConfigSelectOptionInfo,
};

/// Kiro's model selector id — the shared `model` id, so the composer's saved
/// per-agent preference and `order_preferred_config_values` treat it like every
/// other agent's model selector.
pub(crate) const KIRO_MODEL_OPTION_ID: &str = MODEL_OPTION_ID;

/// Kiro CLI publishes its models only in the session reply's top-level
/// `models` — the pre-config-options ACP session-model API:
/// `{"currentModelId": "auto", "availableModels": [{"modelId", "name",
/// "description"}, …]}` (verified against 2.24.1 on `session/new` and
/// `session/load`; it sends no `configOptions` at all). That field is behind the
/// `unstable_session_model` feature codeg keeps off, so the typed response drops
/// it and the composer showed no model picker. Fold it into the same
/// `SessionConfigOptionInfo` every other agent's model selector flows through.
///
/// `None` when the reply names no usable model; an unknown `currentModelId`
/// falls back to the first model rather than naming one the list lacks.
pub(crate) fn synthesize_kiro_model_option(
    models: Option<&Value>,
) -> Option<SessionConfigOptionInfo> {
    session_model_state_option(models)
}

/// Kiro's reasoning-effort selector id — Grok's id for the same control.
pub(crate) const KIRO_EFFORT_OPTION_ID: &str = EFFORT_OPTION_ID;

/// Kiro's thinking on/off selector id.
pub(crate) const KIRO_THINKING_OPTION_ID: &str = "thinking";

/// What a Kiro reasoning selector shows before anything was set in the
/// session: the model runs at its own default, which Kiro does not name —
/// its own `/model` panel says `default` in the same spot.
pub(crate) const KIRO_DEFAULT_VALUE: &str = "default";

/// The selectors codeg builds for Kiro itself; none is a Kiro config option.
pub(crate) const KIRO_SYNTHESIZED_OPTION_IDS: &[&str] = &[
    KIRO_MODEL_OPTION_ID,
    KIRO_MODE_OPTION_ID,
    KIRO_THINKING_OPTION_ID,
    KIRO_EFFORT_OPTION_ID,
];

/// Kiro's ACP modes (its agent configs: `kiro_default`, `kiro_planner`,
/// `kiro_guide`, plus the user's own under `~/.kiro/agents`) as a selector.
pub(crate) fn kiro_mode_option(modes: &SessionModeState) -> Option<SessionConfigOptionInfo> {
    mode_state_option(modes, KIRO_MODE_OPTION_ID, "Agent")
}

/// Read `_kiro.dev/metadata.reasoning`.
///
/// `effortLevels` alone decides whether the model takes an effort. `support`
/// is about the model's THINKING, not its effort: Kiro 2.24.1 reports the GPT
/// models as `support: "unavailable"` while listing six levels
/// (`none` … `max`) that `/effort` accepts and then reports back as `effort`.
/// A model with no effort at all (`auto`) sends an empty list.
pub(crate) fn parse_kiro_reasoning(reasoning: &Value) -> KiroReasoning {
    let levels: Vec<String> = reasoning
        .get("effortLevels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|level| !level.is_empty())
        .map(str::to_string)
        .collect();
    let current = reasoning
        .get("effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        .map(str::to_string);
    KiroReasoning {
        levels,
        current,
        thinking_toggleable: reasoning.get("support").and_then(Value::as_str)
            == Some("toggleable"),
        thinking: reasoning
            .get("thinkingEnabled")
            .and_then(Value::as_bool),
    }
}

/// The thinking on/off selector, for a model whose thinking can be toggled.
/// Until the session (or the model's saved default) sets it, Kiro reports no
/// state, and the selector says `default` rather than guessing.
pub(crate) fn kiro_thinking_option(reasoning: &KiroReasoning) -> Option<SessionConfigOptionInfo> {
    if !reasoning.thinking_toggleable {
        return None;
    }
    let current_value = match reasoning.thinking {
        Some(true) => "on",
        Some(false) => "off",
        None => KIRO_DEFAULT_VALUE,
    };
    let choice = |value: &str| SessionConfigSelectOptionInfo {
        value: value.to_string(),
        name: value.to_string(),
        description: None,
        reasoning_efforts: None,
    };
    Some(SessionConfigOptionInfo {
        id: KIRO_THINKING_OPTION_ID.to_string(),
        name: "Thinking".to_string(),
        description: Some("Shows reasoning before answering".to_string()),
        category: Some("thought_level".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: current_value.to_string(),
            options: vec![choice("on"), choice("off")],
            groups: Vec::new(),
        }),
        recommended_value: None,
    })
}

/// The effort selector for the current model, or `None` when it takes none.
///
/// Kiro names the running level only once one has been set — in the session,
/// or as the model's saved default; until then the selector says `default`,
/// as Kiro's own `/model` panel does, rather than naming a level the model may
/// not be running at.
pub(crate) fn kiro_effort_option(reasoning: &KiroReasoning) -> Option<SessionConfigOptionInfo> {
    if reasoning.levels.is_empty() {
        return None;
    }
    let current_value = reasoning
        .current
        .clone()
        .filter(|c| reasoning.levels.contains(c))
        .unwrap_or_else(|| KIRO_DEFAULT_VALUE.to_string());
    Some(SessionConfigOptionInfo {
        id: KIRO_EFFORT_OPTION_ID.to_string(),
        name: "Reasoning effort".to_string(),
        description: None,
        category: Some("thought_level".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value,
            options: reasoning
                .levels
                .iter()
                .map(|level| SessionConfigSelectOptionInfo {
                    value: level.clone(),
                    name: level.clone(),
                    description: None,
                    reasoning_efforts: None,
                })
                .collect(),
            groups: Vec::new(),
        }),
        recommended_value: None,
    })
}

/// The selector value for a thinking state, back to the state.
pub(crate) fn kiro_thinking_value(value: &str) -> Option<bool> {
    match value {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Switch thinking on or off for the session — Kiro's `/reasoning` command,
/// whose args take `thinkingEnabled` (verified against 2.24.1: the next
/// `_kiro.dev/metadata` reports the new `thinkingEnabled`).
async fn set_kiro_thinking<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    enabled: bool,
) -> Result<(), agent_client_protocol::Error> {
    execute_kiro_command(
        agent,
        session_id,
        "reasoning",
        serde_json::json!({ "thinkingEnabled": enabled }),
    )
    .await
}

/// Run one of Kiro's commands through `_kiro.dev/commands/execute`, whose
/// `command` is an adjacently tagged `{command, args}`. A reply with
/// `success: false` is an error.
async fn execute_kiro_command<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    command: &str,
    args: Value,
) -> Result<(), agent_client_protocol::Error> {
    let params = serde_json::json!({
        "sessionId": session_id,
        "command": {"command": command, "args": args},
    });
    let reply = agent.request("_kiro.dev/commands/execute", params).await?;
    if reply.get("success").and_then(Value::as_bool) == Some(false) {
        let message = reply
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Kiro rejected the command");
        return Err(agent_client_protocol::util::internal_error(message.to_string()));
    }
    Ok(())
}

/// Set Kiro's reasoning effort. There is no ACP method for it: Kiro takes it
/// as its `/effort` command through `_kiro.dev/commands/execute`, whose
/// `command` is an adjacently tagged `{command, args}` — `args.level` for this
/// one (verified against 2.24.1: `{"success":true,"message":"Effort set to
/// high"}`, followed by a `_kiro.dev/metadata` carrying the new `effort`).
/// An unknown level still answers `success`, with the list of valid ones — the
/// following metadata, not the reply, is what says which level is in force.
async fn set_kiro_effort<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    level: &str,
) -> Result<(), agent_client_protocol::Error> {
    execute_kiro_command(agent, session_id, "effort", serde_json::json!({ "level": level })).await
}

/// On connect, re-apply the agent, model, thinking and effort the user last
/// picked for Kiro (saved per agent by the composer), each only when it
/// differs from what the session already runs and is still offered. Model
/// before the reasoning settings: which of those exist depends on it.
async fn apply_kiro_preferred_options<H: DialectHost + ?Sized>(
    host: &H,
    session_id: &str,
    opts: &mut [SessionConfigOptionInfo],
    preferred_config_values: &BTreeMap<String, String>,
    preferred_mode: Option<&str>,
) {
    // Whether the saved model replaced the one the session started on. The
    // reasoning state known after that still describes the OLD model — Kiro
    // reports the new one's in a later `_kiro.dev/metadata`, and nothing in
    // that notification says which model it is about — so it cannot rule a
    // saved value out: checked against it, an effort the old model lacks (the
    // default `auto` takes none) would be skipped for good, since no later
    // metadata re-applies a saved value.
    let mut model_switched = false;
    if let Some(pref) = preferred_config_values.get(KIRO_MODEL_OPTION_ID) {
        if select_offers_other(opts, KIRO_MODEL_OPTION_ID, pref) {
            match set_session_model(host, session_id, pref).await {
                Ok(()) => {
                    set_select_current(opts, KIRO_MODEL_OPTION_ID, pref);
                    model_switched = true;
                }
                Err(e) => tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to apply preferred kiro model '{pref}': {e}"),
            }
        }
    }
    if let Some(pref) = preferred_mode {
        if select_offers_other(opts, KIRO_MODE_OPTION_ID, pref) {
            match set_session_mode(host, session_id, pref).await {
                Ok(()) => {
                    set_select_current(opts, KIRO_MODE_OPTION_ID, pref);
                    host.emit(AcpEvent::ModeChanged {
                        mode_id: pref.to_string(),
                    })
                    .await;
                }
                Err(e) => tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to apply preferred kiro agent '{pref}': {e}"),
            }
        }
    }
    // The reasoning state arrives in a notification that may not have landed
    // yet, so a saved value is sent whenever the known state does not already
    // rule it out; Kiro's next metadata is the authority either way. After a
    // model switch nothing known rules anything out (see `model_switched`).
    if let Some(enabled) = preferred_config_values
        .get(KIRO_THINKING_OPTION_ID)
        .and_then(|pref| kiro_thinking_value(pref))
    {
        let known = if model_switched {
            None
        } else {
            host.state().read().await.kiro_reasoning.clone()
        };
        let applicable = known
            .as_ref()
            .is_none_or(|r| r.thinking_toggleable && r.thinking != Some(enabled));
        if applicable {
            match set_kiro_thinking(host, session_id, enabled).await {
                Ok(()) => {
                    if let Some(r) = host.state().write().await.kiro_reasoning.as_mut() {
                        r.thinking = Some(enabled);
                    }
                }
                Err(e) => tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to apply preferred kiro thinking: {e}"),
            }
        }
    }
    if let Some(pref) = preferred_config_values.get(KIRO_EFFORT_OPTION_ID) {
        let known = if model_switched {
            None
        } else {
            host.state().read().await.kiro_reasoning.clone()
        };
        let applicable = known.as_ref().is_none_or(|r| {
            r.levels.contains(pref) && r.current.as_deref() != Some(pref.as_str())
        });
        if applicable {
            match set_kiro_effort(host, session_id, pref).await {
                Ok(()) => {
                    if let Some(r) = host.state().write().await.kiro_reasoning.as_mut() {
                        r.current = Some(pref.clone());
                    }
                }
                Err(e) => tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to apply preferred kiro effort '{pref}': {e}"),
            }
        }
    }
}

/// Fold a `_kiro.dev/metadata` into the session: remember the reasoning state,
/// and — once the selectors exist — rebuild the effort selector for it (a
/// model switch changes which levels exist, or whether any do).
pub(crate) async fn apply_kiro_metadata<E: SessionEvents + ?Sized>(
    events: &E,
    reasoning: KiroReasoning,
) {
    let fold = move |state: &mut SessionState| {
        if state.kiro_reasoning.as_ref() == Some(&reasoning) {
            return None;
        }
        state.kiro_reasoning = Some(reasoning);
        let mut options = state.config_options.clone()?;
        rebuild_kiro_reasoning_selectors(&mut options, state).then_some(
            AcpEvent::SessionConfigOptions {
                config_options: options,
            },
        )
    };
    events.emit_built(Box::new(fold)).await;
}

/// Put the reasoning selectors in their slot — right after the model
/// selector, thinking then effort (the order of Kiro's own `/model` panel) —
/// replacing any already there. The ones `reasoning` does not offer are
/// removed: which exist depends on the model.
pub(crate) fn place_kiro_reasoning_selectors(
    opts: &mut Vec<SessionConfigOptionInfo>,
    reasoning: &KiroReasoning,
) {
    opts.retain(|o| o.id != KIRO_THINKING_OPTION_ID && o.id != KIRO_EFFORT_OPTION_ID);
    let at = opts
        .iter()
        .position(|o| o.id == KIRO_MODEL_OPTION_ID)
        .map_or(opts.len(), |pos| pos + 1);
    opts.splice(
        at..at,
        [kiro_thinking_option(reasoning), kiro_effort_option(reasoning)]
            .into_iter()
            .flatten(),
    );
}

/// Rebuild the reasoning selectors in the emitted `options` from the session's
/// latest reasoning state: an edit for [`edit_options`]. `false` until codeg
/// has emitted Kiro's own selectors, and while Kiro has reported no reasoning
/// state.
fn rebuild_kiro_reasoning_selectors(
    options: &mut Vec<SessionConfigOptionInfo>,
    state: &SessionState,
) -> bool {
    let Some(reasoning) = state.kiro_reasoning.as_ref() else {
        return false;
    };
    // Only a session whose selectors codeg built itself has an effort slot.
    if !options.iter().any(|o| o.id == KIRO_MODEL_OPTION_ID) {
        return false;
    }
    place_kiro_reasoning_selectors(options, reasoning);
    true
}

/// Kiro switched its agent config (its ACP mode) on its own: move the mode
/// selector and the session's mode along.
pub(crate) async fn follow_kiro_agent_switch<E: SessionEvents + ?Sized>(
    events: &E,
    mode_id: String,
) {
    update_option(events, KIRO_MODE_OPTION_ID, &mode_id).await;
    events.emit(AcpEvent::ModeChanged { mode_id }).await;
}

/// Establish Kiro's selectors around `model`, the one built from the answer's
/// `models`.
pub(crate) async fn establish_kiro_selectors(
    host: &dyn DialectHost,
    source: SelectorSource<'_>,
    model: SessionConfigOptionInfo,
) {
    // The composer shows the legacy mode selector only when an agent has NO
    // config options, so once Kiro has a model selector its modes (agent
    // configs) and reasoning effort have to be config options too, or they
    // vanish. None of the three is a Kiro config option on the wire, so their
    // saved values are restored here on their own channels rather than by the
    // shared pipeline — which would send each as a `session/set_config_option`
    // Kiro rejects.
    let standard_prefs: BTreeMap<String, String> = source
        .preferred_config_values
        .iter()
        .filter(|(id, _)| !KIRO_SYNTHESIZED_OPTION_IDS.contains(&id.as_str()))
        .map(|(id, value)| (id.clone(), value.clone()))
        .collect();
    // What the agent picked on its own, read before either replay below
    // rewrites it (see `SessionState::agent_chosen_config_values`): the config
    // options it advertised, and the agent and model selectors built from its
    // handshake.
    let mut agent_chosen =
        current_config_option_values(&map_session_config_options(source.initial_config_options));
    let updated = host
        .replay_preferences(SelectorSource {
            preferred_mode_id: None,
            preferred_config_values: &standard_prefs,
            ..source
        })
        .await;
    // Composer order is this list's order: agent, model, then the reasoning
    // selectors — which of those exist depends on the model.
    let mut synthesized = Vec::with_capacity(3);
    if let Some(mode) = source.modes.and_then(kiro_mode_option) {
        synthesized.push(mode);
    }
    synthesized.push(model);
    agent_chosen.extend(current_config_option_values(&synthesized));
    host.state().write().await.agent_chosen_config_values = agent_chosen;
    let preferred_mode = source
        .preferred_config_values
        .get(KIRO_MODE_OPTION_ID)
        .map(String::as_str)
        .or(source.preferred_mode_id);
    apply_kiro_preferred_options(
        host,
        source.session_id,
        &mut synthesized,
        source.preferred_config_values,
        preferred_mode,
    )
    .await;
    let reasoning = host.state().read().await.kiro_reasoning.clone();
    if let Some(reasoning) = reasoning.as_ref() {
        place_kiro_reasoning_selectors(&mut synthesized, reasoning);
    }
    let pinned = host.state().read().await.env_pinned_config_option_ids.clone();
    let mut infos = map_session_config_options(&visible_config_options(&pinned, updated));
    infos.retain(|o| !KIRO_SYNTHESIZED_OPTION_IDS.contains(&o.id.as_str()));
    synthesized.extend(infos);
    host.emit(AcpEvent::SessionConfigOptions {
        config_options: synthesized,
    })
    .await;
    // A metadata that landed between the read above and this emit found no
    // selectors to update and was only stored; apply it now.
    let latest = host.state().read().await.kiro_reasoning.clone();
    if latest != reasoning {
        edit_options(host, rebuild_kiro_reasoning_selectors).await;
    }
}

/// Apply a composer selector change for one of the selectors codeg builds for
/// Kiro ([`KIRO_SYNTHESIZED_OPTION_IDS`]), on the channel Kiro really takes it
/// on.
pub(crate) async fn set_kiro_config_option<H: DialectHost + ?Sized>(
    host: &H,
    session_id: &str,
    config_id: &str,
    value_id: &str,
) -> Result<SetterOutcome, agent_client_protocol::Error> {
    let outcome = match config_id {
        // Kiro answers a model switch with an empty object.
        KIRO_MODEL_OPTION_ID => {
            set_session_model(host, session_id, value_id).await?;
            SetterOutcome::Accepted
        }
        // A standard `session/set_mode`: the acknowledgement is the
        // confirmation, as for every other agent's mode.
        KIRO_MODE_OPTION_ID => {
            set_session_mode(host, session_id, value_id).await?;
            host.emit(AcpEvent::ModeChanged {
                mode_id: value_id.to_string(),
            })
            .await;
            SetterOutcome::Confirmed {
                current: value_id.to_string(),
            }
        }
        // Kiro answers an effort it does not know with success too; what took
        // effect shows only on a later `_kiro.dev/metadata`, which names no
        // request. The local state below is codeg's optimism, not an answer.
        KIRO_EFFORT_OPTION_ID => {
            set_kiro_effort(host, session_id, value_id).await?;
            if let Some(r) = host.state().write().await.kiro_reasoning.as_mut() {
                r.current = Some(value_id.to_string());
            }
            SetterOutcome::Accepted
        }
        KIRO_THINKING_OPTION_ID => {
            // `default` is what an unset toggle shows; it is not a setting.
            let Some(enabled) = kiro_thinking_value(value_id) else {
                return Ok(SetterOutcome::NotExecuted);
            };
            set_kiro_thinking(host, session_id, enabled).await?;
            if let Some(r) = host.state().write().await.kiro_reasoning.as_mut() {
                r.thinking = Some(enabled);
            }
            SetterOutcome::Accepted
        }
        _ => return host.set_standard_option(session_id, config_id, value_id).await,
    };
    update_option(host, config_id, value_id).await;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::selectors::testing::FakeHost;
    use crate::models::agent::AgentType;

    // Shape of `session/new`'s `models` from kiro-cli 2.24.1 (trimmed).
    fn kiro_models() -> serde_json::Value {
        serde_json::json!({
            "currentModelId": "claude-opus-5.5",
            "availableModels": [
                {"modelId": "auto", "name": "auto", "description": "Models chosen by task"},
                {"modelId": "claude-opus-5.5", "name": "claude-opus-5.5", "description": "1M context"},
                {"modelId": "claude-sonnet-5", "name": "claude-sonnet-5"},
                {"modelId": "claude-sonnet-5", "name": "duplicate"},
                {"modelId": "", "name": "blank"}
            ]
        })
    }

    #[test]
    fn kiro_models_become_the_model_selector() {
        let option = synthesize_kiro_model_option(Some(&kiro_models())).expect("selector");
        assert_eq!(option.id, "model");
        assert_eq!(option.category.as_deref(), Some("model"));
        let SessionConfigKindInfo::Select(sel) = option.kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "claude-opus-5.5");
        let values: Vec<_> = sel.options.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(values, ["auto", "claude-opus-5.5", "claude-sonnet-5"]);
        assert_eq!(
            sel.options[0].description.as_deref(),
            Some("Models chosen by task")
        );
    }

    #[test]
    fn an_unknown_current_model_falls_back_to_the_first() {
        let mut models = kiro_models();
        models["currentModelId"] = serde_json::json!("retired-model");
        let option = synthesize_kiro_model_option(Some(&models)).unwrap();
        let SessionConfigKindInfo::Select(sel) = option.kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "auto");
    }

    #[test]
    fn no_usable_models_means_no_selector() {
        assert!(synthesize_kiro_model_option(None).is_none());
        assert!(synthesize_kiro_model_option(Some(&serde_json::json!({}))).is_none());
        assert!(
            synthesize_kiro_model_option(Some(&serde_json::json!({"availableModels": []})))
                .is_none()
        );
    }

    #[test]
    fn kiro_modes_become_the_agent_selector() {
        let modes: SessionModeState = serde_json::from_value(serde_json::json!({
            "currentModeId": "kiro_default",
            "availableModes": [
                {"id": "kiro_default", "name": "kiro_default", "description": "The default agent"},
                {"id": "kiro_planner", "name": "kiro_planner"}
            ]
        }))
        .unwrap();
        let option = kiro_mode_option(&modes).expect("selector");
        assert_eq!(option.id, "mode");
        assert_eq!(option.category.as_deref(), Some("mode"));
        let SessionConfigKindInfo::Select(sel) = option.kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "kiro_default");
        assert_eq!(sel.options.len(), 2);
        assert_eq!(sel.options[0].description.as_deref(), Some("The default agent"));
    }

    // The three shapes kiro-cli 2.24.1 sends: a model without effort, one with
    // levels but none set yet, and one after `/effort` set a level.
    #[test]
    fn kiro_reasoning_reads_every_support_state() {
        let unavailable = parse_kiro_reasoning(&serde_json::json!({
            "support": "unavailable", "effortLevels": []
        }));
        assert_eq!(unavailable, KiroReasoning::default());
        assert!(kiro_effort_option(&unavailable).is_none());

        let unset = parse_kiro_reasoning(&serde_json::json!({
            "support": "alwaysOn", "effortLevels": ["low", "medium", "high", "xhigh", "max"]
        }));
        assert_eq!(unset.current, None);
        let option = kiro_effort_option(&unset).expect("selector");
        assert_eq!(option.id, "reasoning_effort");
        assert_eq!(option.category.as_deref(), Some("thought_level"));
        let SessionConfigKindInfo::Select(sel) = option.kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "default", "nothing set yet: Kiro's own label");
        assert_eq!(sel.options.len(), 5);

        let set = parse_kiro_reasoning(&serde_json::json!({
            "support": "toggleable", "effort": "xhigh",
            "effortLevels": ["low", "medium", "high", "xhigh", "max"]
        }));
        let SessionConfigKindInfo::Select(sel) = kiro_effort_option(&set).unwrap().kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "xhigh");

        // GPT models: no thinking support, but a real effort control.
        let gpt = parse_kiro_reasoning(&serde_json::json!({
            "support": "unavailable", "effort": "high",
            "effortLevels": ["none", "low", "medium", "high", "xhigh", "max"]
        }));
        let SessionConfigKindInfo::Select(sel) = kiro_effort_option(&gpt).unwrap().kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "high");
        assert_eq!(sel.options.len(), 6);
    }

    // The composer renders selectors in list order, which for Kiro is agent,
    // model, effort — also after a model switch rebuilds the effort selector.
    #[test]
    fn kiro_effort_goes_right_after_the_model() {
        let levels = KiroReasoning {
            levels: vec!["low".into(), "high".into()],
            current: Some("high".into()),
            ..KiroReasoning::default()
        };
        let modes: SessionModeState = serde_json::from_value(serde_json::json!({
            "currentModeId": "kiro_default",
            "availableModes": [{"id": "kiro_default", "name": "kiro_default"}]
        }))
        .unwrap();
        let mut opts = vec![
            kiro_mode_option(&modes).unwrap(),
            synthesize_kiro_model_option(Some(&kiro_models())).unwrap(),
        ];
        let ids =
            |o: &[SessionConfigOptionInfo]| o.iter().map(|x| x.id.clone()).collect::<Vec<_>>();

        place_kiro_reasoning_selectors(&mut opts, &levels);
        assert_eq!(ids(&opts), ["mode", "model", "reasoning_effort"]);
        // A toggleable model adds thinking ahead of effort — rebuilt, not
        // duplicated.
        let toggleable = KiroReasoning {
            thinking_toggleable: true,
            ..levels.clone()
        };
        place_kiro_reasoning_selectors(&mut opts, &toggleable);
        assert_eq!(ids(&opts), ["mode", "model", "thinking", "reasoning_effort"]);
        place_kiro_reasoning_selectors(&mut opts, &toggleable);
        assert_eq!(ids(&opts), ["mode", "model", "thinking", "reasoning_effort"]);
        // A model with neither drops both; a later one puts them back in place.
        place_kiro_reasoning_selectors(&mut opts, &KiroReasoning::default());
        assert_eq!(ids(&opts), ["mode", "model"]);
        place_kiro_reasoning_selectors(&mut opts, &toggleable);
        assert_eq!(ids(&opts), ["mode", "model", "thinking", "reasoning_effort"]);
    }

    // `toggleable` (claude-opus-5 / sonnet-5 on 2.24.1) is the only support
    // level with a switch; `thinkingEnabled` appears once it has been set.
    #[test]
    fn kiro_thinking_is_a_switch_only_where_kiro_allows_one() {
        let unset = parse_kiro_reasoning(&serde_json::json!({
            "support": "toggleable", "effortLevels": ["low", "high"]
        }));
        let SessionConfigKindInfo::Select(sel) = kiro_thinking_option(&unset).unwrap().kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "default");
        assert_eq!(
            sel.options.iter().map(|o| o.value.as_str()).collect::<Vec<_>>(),
            ["on", "off"]
        );

        let off = parse_kiro_reasoning(&serde_json::json!({
            "support": "toggleable", "thinkingEnabled": false, "effortLevels": []
        }));
        let SessionConfigKindInfo::Select(sel) = kiro_thinking_option(&off).unwrap().kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "off");

        for support in ["alwaysOn", "unavailable"] {
            let fixed = parse_kiro_reasoning(&serde_json::json!({
                "support": support, "effortLevels": ["low"]
            }));
            assert!(kiro_thinking_option(&fixed).is_none(), "{support} has no switch");
        }
        assert_eq!(kiro_thinking_value("on"), Some(true));
        assert_eq!(kiro_thinking_value("off"), Some(false));
        assert_eq!(kiro_thinking_value("default"), None);
    }

    /// Replay `prefs` onto a session showing `opts` against a Kiro that accepts
    /// everything, and return the params it was sent (in order) together with the
    /// selectors afterwards.
    async fn replay(
        host: &FakeHost,
        mut opts: Vec<SessionConfigOptionInfo>,
        prefs: BTreeMap<String, String>,
    ) -> (Vec<Value>, Vec<SessionConfigOptionInfo>) {
        apply_kiro_preferred_options(host, "s1", &mut opts, &prefs, None).await;
        let sent = host
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|(_, params)| params.clone())
            .collect();
        (sent, opts)
    }

    // The session opens on Kiro's default `auto`, whose metadata (no effort,
    // no thinking switch) lands before the saved model is restored. That state
    // describes `auto`, not the restored model, so it must not veto the saved
    // thinking and effort — no later metadata would ever re-apply them.
    #[tokio::test]
    async fn a_restored_model_gets_its_saved_reasoning_despite_the_old_models_state() {
        let host = FakeHost::new(AgentType::Kiro);
        host.state().write().await.kiro_reasoning = Some(KiroReasoning::default());
        let mut models = kiro_models();
        models["currentModelId"] = serde_json::json!("auto");
        let opts = vec![synthesize_kiro_model_option(Some(&models)).unwrap()];
        let prefs = BTreeMap::from([
            ("model".to_string(), "claude-opus-5.5".to_string()),
            ("thinking".to_string(), "on".to_string()),
            ("reasoning_effort".to_string(), "high".to_string()),
        ]);

        let (sent, opts) = replay(&host, opts, prefs).await;

        assert_eq!(
            sent,
            [
                serde_json::json!({"sessionId": "s1", "modelId": "claude-opus-5.5"}),
                serde_json::json!({"sessionId": "s1", "command": {
                    "command": "reasoning", "args": {"thinkingEnabled": true}
                }}),
                serde_json::json!({"sessionId": "s1", "command": {
                    "command": "effort", "args": {"level": "high"}
                }}),
            ]
        );
        let SessionConfigKindInfo::Select(sel) = &opts[0].kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "claude-opus-5.5");
    }

    // Without a model switch the known state still rules out what the model
    // cannot take, or already runs at.
    #[tokio::test]
    async fn without_a_model_switch_the_known_reasoning_still_rules_values_out() {
        let host = FakeHost::new(AgentType::Kiro);
        host.state().write().await.kiro_reasoning = Some(KiroReasoning {
            levels: vec!["low".into(), "high".into()],
            current: Some("high".into()),
            thinking_toggleable: false,
            thinking: None,
        });
        let opts = vec![synthesize_kiro_model_option(Some(&kiro_models())).unwrap()];
        let prefs = BTreeMap::from([
            ("model".to_string(), "claude-opus-5.5".to_string()),
            ("thinking".to_string(), "on".to_string()),
            ("reasoning_effort".to_string(), "high".to_string()),
        ]);

        let (sent, _) = replay(&host, opts, prefs).await;

        assert!(sent.is_empty(), "{sent:?}");
    }

    // A pick and a `_kiro.dev/metadata` both rewrite the emitted selectors. The
    // list each edits is the one on screen when it lands, never a copy taken
    // earlier: here the metadata of the picked model withdraws the effort selector
    // before the pick's own edit, and the pick has to land on the list without it.
    #[tokio::test]
    async fn a_pick_lands_on_the_list_the_metadata_left() {
        let host = FakeHost::new(AgentType::Kiro);
        let reasoning = KiroReasoning {
            levels: vec!["low".into(), "high".into()],
            current: Some("high".into()),
            ..KiroReasoning::default()
        };
        let mut opts = vec![synthesize_kiro_model_option(Some(&kiro_models())).unwrap()];
        place_kiro_reasoning_selectors(&mut opts, &reasoning);
        {
            let mut state = host.state().write().await;
            state.kiro_reasoning = Some(reasoning);
            state.config_options = Some(opts);
        }

        apply_kiro_metadata(&host, KiroReasoning::default()).await;
        let set = set_kiro_config_option(&host, "s1", KIRO_MODEL_OPTION_ID, "auto").await;

        assert!(matches!(set, Ok(SetterOutcome::Accepted)));
        let opts = host.state().read().await.config_options.clone().unwrap();
        let ids: Vec<_> = opts.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, ["model"]);
        let SessionConfigKindInfo::Select(sel) = &opts[0].kind else {
            panic!("select expected");
        };
        assert_eq!(sel.current_value, "auto");
        // The effort it withdrew is gone from the screen, so a pick of it that was
        // still on its way changes nothing there.
        host.take_events();
        assert!(!update_option(&host, KIRO_EFFORT_OPTION_ID, "low").await);
        assert!(host.take_events().is_empty());
    }

    // Any option codeg did not build is Kiro's own: the standard setter's.
    #[tokio::test]
    async fn an_option_kiro_lists_itself_goes_the_standard_way() {
        let host = FakeHost::new(AgentType::Kiro);
        let set = set_kiro_config_option(&host, "s1", "theme", "dark").await;
        assert!(matches!(set, Ok(SetterOutcome::Confirmed { current }) if current == "dark"));
        assert_eq!(*host.standard_sets.lock().unwrap(), ["theme=dark"]);
        assert!(host.requests.lock().unwrap().is_empty());
    }
}
