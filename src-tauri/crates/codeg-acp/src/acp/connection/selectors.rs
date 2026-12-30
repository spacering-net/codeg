//! Selectors: modes, models and config options, `SetterOutcome`, preference replay.

use super::*;
use crate::acp::dialect::selectors::{
    model_selector, session_model_ids, update_option, MODEL_OPTION_ID,
};
use crate::acp::dialect::{dialect_for, SelectorFlag, SelectorSource};

/// What a `SetMode` / `SetConfigOption` sent with a reply learned from the
/// agent.
///
/// The composer needs none of this: its selectors follow the broadcasts. A
/// caller that must not go on unless ITS request landed — a headless run that
/// refuses to prompt on the wrong model — cannot read that off the broadcasts
/// either: agents re-send their option list unprompted (codex flips
/// `collaboration_mode` mid-turn, pi answers every set twice), so a list that
/// happens to show the target value may have nothing to do with the request.
/// This is the agent's answer to the one request, sorted by what that answer
/// can prove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetterOutcome {
    /// The answer names the value now in effect: the option list a standard
    /// `session/set_config_option` returns (select or boolean, encoded as the
    /// selector transport does), or a mode the agent acknowledged.
    Confirmed { current: String },
    /// The agent took the request, but its answer does not say what took
    /// effect: Grok's and Hermes' `session/set_model`, Kiro's model / effort /
    /// thinking channels, or a standard answer that leaves the option out.
    Accepted,
    /// Nothing was sent: Grok's effort with no model known yet, an option the
    /// agent's channel routes nowhere, or Kiro's `default` thinking value.
    NotExecuted,
    /// Nothing was sent: the agent takes this option between turns only, and
    /// one runs. Asked again after it, it is set.
    TurnRuns,
    /// The agent refused, and the connection has already surfaced that as a
    /// recoverable error (Grok's model switch across agent types).
    Refused { message: String },
}

/// Where a waiting caller receives a setter's outcome; `Err` carries the
/// agent's error text.
pub type SetterReply = oneshot::Sender<Result<SetterOutcome, String>>;

/// Hand a setter's outcome to the caller waiting for it, if one is. A caller
/// that has stopped waiting (dropped receiver) is not an error.
pub(super) fn send_setter_reply(reply: Option<SetterReply>, outcome: Result<SetterOutcome, String>) {
    if let Some(reply) = reply {
        let _ = reply.send(outcome);
    }
}

/// The outcome a standard `session/set_config_option` answer reports for
/// `config_id`.
pub(super) fn config_option_outcome(updated: &[SessionConfigOptionInfo], config_id: &str) -> SetterOutcome {
    match updated.iter().find(|o| o.id == config_id).map(|o| &o.kind) {
        Some(SessionConfigKindInfo::Select(select)) => SetterOutcome::Confirmed {
            current: select.current_value.clone(),
        },
        Some(SessionConfigKindInfo::Boolean(toggle)) => SetterOutcome::Confirmed {
            current: toggle.current_value.to_string(),
        },
        // Left out of the answer, or a kind this build cannot read: the agent
        // took the request without saying where it landed.
        _ => SetterOutcome::Accepted,
    }
}

/// The model id a session's selectors currently report. Agent-agnostic: the
/// ACP `category: "model"` selector is the one channel every agent that has a
/// model at all publishes it on. `None` when the agent exposes no model
/// selector — most custom agents don't, and a fabricated label would be worse
/// than an empty field.
/// The value every advertised config option currently holds, keyed by option
/// id, in exactly the shape [`apply_preferred_session_options`] consumes for
/// `preferred_config_values` (a select's value id; `"true"`/`"false"` for a
/// boolean — see `config_option_already_holds`).
///
/// Used to carry a session's selectors across a fork, and as the
/// conversation's stored selection (`acp::selection`).
pub fn current_config_option_values(
    opts: &[SessionConfigOptionInfo],
) -> BTreeMap<String, String> {
    opts.iter()
        .map(|opt| {
            let value = match &opt.kind {
                SessionConfigKindInfo::Select(sel) => sel.current_value.clone(),
                SessionConfigKindInfo::Boolean(b) => b.current_value.to_string(),
            };
            (opt.id.clone(), value)
        })
        .collect()
}

pub(super) fn current_model_id_from_opts(opts: &[SessionConfigOptionInfo]) -> Option<String> {
    current_select_value(opts, "model")
}

/// The value the first option of `category` currently holds.
pub(super) fn current_select_value(
    opts: &[SessionConfigOptionInfo],
    category: &str,
) -> Option<String> {
    opts.iter()
        .find(|o| o.category.as_deref() == Some(category))
        .and_then(|o| {
            // These selectors are always a `select`; any other kind carries no
            // id to report.
            let SessionConfigKindInfo::Select(sel) = &o.kind else {
                return None;
            };
            Some(sel.current_value.clone())
        })
        .filter(|m| !m.is_empty())
}

/// [`current_model_id_from_opts`] against the authoritative `SessionState`
/// snapshot.
pub(super) async fn current_session_model_id(state: &Arc<RwLock<SessionState>>) -> Option<String> {
    let opts = state.read().await.config_options.clone()?;
    current_model_id_from_opts(&opts)
}

pub(super) fn map_session_modes(mode_state: &SessionModeState) -> SessionModeStateInfo {
    SessionModeStateInfo {
        current_mode_id: mode_state.current_mode_id.to_string(),
        available_modes: mode_state
            .available_modes
            .iter()
            .map(|mode| SessionModeInfo {
                id: mode.id.to_string(),
                name: mode.name.clone(),
                description: mode.description.clone(),
            })
            .collect(),
    }
}

pub(super) async fn emit_session_modes(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    modes: &Option<SessionModeState>,
) {
    if let Some(mode_state) = modes {
        emit_with_state(
            state,
            emitter,
            AcpEvent::SessionModes {
                modes: map_session_modes(mode_state),
            },
        )
        .await;
    }
}

pub(super) fn map_session_config_category(category: &SessionConfigOptionCategory) -> String {
    match category {
        SessionConfigOptionCategory::Mode => "mode".to_string(),
        SessionConfigOptionCategory::Model => "model".to_string(),
        SessionConfigOptionCategory::ThoughtLevel => "thought_level".to_string(),
        SessionConfigOptionCategory::Other(value) => value.clone(),
        _ => "unknown".to_string(),
    }
}

/// One entry of a select option. `of_model` says the select is the agent's
/// model selector, the only option whose entries name a model — and so the
/// only one whose entries' AIR `reasoningEfforts` is read.
pub(super) fn map_session_config_select_option(
    option: &SessionConfigSelectOption,
    of_model: bool,
) -> SessionConfigSelectOptionInfo {
    SessionConfigSelectOptionInfo {
        value: option.value.to_string(),
        name: option.name.clone(),
        description: option.description.clone(),
        reasoning_efforts: of_model
            .then(|| air_model_reasoning_efforts(option.meta.as_ref()))
            .flatten(),
    }
}

pub(super) fn map_session_config_select_group(
    group: &SessionConfigSelectGroup,
    of_model: bool,
) -> SessionConfigSelectGroupInfo {
    SessionConfigSelectGroupInfo {
        group: group.group.to_string(),
        name: group.name.clone(),
        options: group
            .options
            .iter()
            .map(|option| map_session_config_select_option(option, of_model))
            .collect(),
    }
}

/// The reasoning efforts an agent names for ONE model, out of that model's
/// entry of the `model` option: JetBrains AIR's `reasoningEfforts =
/// {values, recommended?}` (claude-agent-acp 0.110.0, #1692; codex-acp
/// 2.10.0, #789; sent to every AIR client, with no capability).
///
/// The envelope is validated as [`air_recommended_value`] validates its own
/// (integer `version >= 1`), and so is the payload, whole: `values` must be a
/// non-empty list of non-blank strings, or the record is dropped rather than
/// half-read. Both adapters write the model's effort ids there in the order
/// its effort option will list them once it is current, so a repeat can only
/// be noise and is dropped. `recommended` is kept only when it names one of
/// `values`: codex-acp leaves it out when the model's default effort is not in
/// its list, and anything else could mark no level.
pub(super) fn air_model_reasoning_efforts(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<ModelReasoningEffortsInfo> {
    let air = meta?.get("jetbrains")?.get("air")?;
    let version = air.get("version").and_then(serde_json::Value::as_i64)?;
    if version < 1 {
        return None;
    }
    let efforts = air.get("reasoningEfforts")?;
    let mut values: Vec<String> = Vec::new();
    for value in efforts.get("values")?.as_array()? {
        let level = value.as_str()?.trim();
        if level.is_empty() {
            return None;
        }
        if !values.iter().any(|known| known == level) {
            values.push(level.to_string());
        }
    }
    if values.is_empty() {
        return None;
    }
    let recommended = efforts
        .get("recommended")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|level| values.iter().any(|known| known == level))
        .map(str::to_string);
    Some(ModelReasoningEffortsInfo {
        values,
        recommended,
    })
}

/// The `recommendedValue` an agent attached to ONE config option, out of its
/// `_meta.jetbrains.air` envelope.
///
/// Envelope validation mirrors [`air_session_failure`] (integer `version >= 1`,
/// the same check the adapters run on codeg's own advertisement), so a
/// future-incompatible envelope yields `None` rather than a half-understood
/// hint. The payload must be a non-blank string: codex-acp only ever writes a
/// model id or a reasoning-effort id there, and anything else is not something
/// a select's values could match.
///
/// Deliberately NOT validated against the option's own value list. The frontend
/// marks the recommendation by equality, so a stale or unknown value marks
/// nothing — re-deriving the membership rule here would only duplicate the
/// adapter's own filter and could reject a shape (e.g. a grouped select) it
/// grows later.
pub(super) fn air_recommended_value(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    let air = meta?.get("jetbrains")?.get("air")?;
    let version = air.get("version").and_then(serde_json::Value::as_i64)?;
    if version < 1 {
        return None;
    }
    let value = air
        .get("recommendedValue")
        .and_then(serde_json::Value::as_str)?
        .trim();
    (!value.is_empty()).then(|| value.to_string())
}

pub(super) fn map_session_config_option(option: &SessionConfigOption) -> Option<SessionConfigOptionInfo> {
    let recommended_value = air_recommended_value(option.meta.as_ref());
    let of_model = is_model_config_option(option);
    match &option.kind {
        SessionConfigKind::Select(select) => {
            let (flat_options, groups) = match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => (
                    options
                        .iter()
                        .map(|entry| map_session_config_select_option(entry, of_model))
                        .collect::<Vec<_>>(),
                    Vec::new(),
                ),
                SessionConfigSelectOptions::Grouped(grouped) => (
                    grouped
                        .iter()
                        .flat_map(|group| {
                            group
                                .options
                                .iter()
                                .map(|entry| map_session_config_select_option(entry, of_model))
                        })
                        .collect::<Vec<_>>(),
                    grouped
                        .iter()
                        .map(|group| map_session_config_select_group(group, of_model))
                        .collect::<Vec<_>>(),
                ),
                _ => (Vec::new(), Vec::new()),
            };

            Some(SessionConfigOptionInfo {
                id: option.id.to_string(),
                name: option.name.clone(),
                description: option.description.clone(),
                category: option.category.as_ref().map(map_session_config_category),
                kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                    current_value: select.current_value.to_string(),
                    options: flat_options,
                    groups,
                }),
                recommended_value,
            })
        }
        // A toggle has no value list to recommend INTO — its two states are
        // already spelled out by `current_value` — so the hint is dropped here
        // rather than carried to a frontend with nowhere to put it.
        SessionConfigKind::Boolean(toggle) => Some(SessionConfigOptionInfo {
            id: option.id.to_string(),
            name: option.name.clone(),
            description: option.description.clone(),
            category: option.category.as_ref().map(map_session_config_category),
            kind: SessionConfigKindInfo::Boolean(SessionConfigBooleanInfo {
                current_value: toggle.current_value,
            }),
            recommended_value: None,
        }),
        _ => None,
    }
}

pub(crate) fn map_session_config_options(
    config_options: &[SessionConfigOption],
) -> Vec<SessionConfigOptionInfo> {
    config_options
        .iter()
        .filter_map(map_session_config_option)
        .collect()
}

/// Config-option ids a launch carrying `runtime_env` has pinned, so the agent
/// will reject any attempt to change them (see
/// [`SessionState::env_pinned_config_option_ids`]).
///
/// Only cline has one today (its `provider` selector, frozen by
/// `CLINE_PROVIDER`; see [`crate::acp::dialect::cline`]), so this is the
/// dialect's answer, nothing for an agent whose dialect has none.
pub(super) fn env_pinned_config_option_ids(
    agent_type: AgentType,
    runtime_env: &BTreeMap<String, String>,
) -> Vec<String> {
    crate::acp::dialect::dialect_for(agent_type)
        .env_pinned_options(runtime_env)
        .unwrap_or_default()
}

/// Whether a launch replays a saved preference for `config_id` — the one rule
/// behind both [`apply_preferred_session_options`]'s skip and the option probe
/// leaving such options out of what an editor offers (an option codeg never
/// replays is one a saved selection cannot affect). Two cases:
///
///   * what this launch's environment froze (`env_pinned`) — a set can only
///     fail, and it is reachable, because the composer saves the pick BEFORE
///     the set is awaited, so anyone who clicked cline's provider dropdown
///     while it was still offered has one stored;
///   * cline's `provider` unconditionally, because the settings panel owns it
///     (it writes providers.json and decides the launch env). Pinning alone is
///     not enough: the preference saved during a BYO launch is merely SKIPPED
///     there, and would then be replayed on the next sign-in launch — which is
///     not pinned — switching the user's billing account away from the one the
///     panel shows. Switching accounts mid-session is still allowed; it just
///     does not outlive the session.
pub fn config_option_never_replayed(
    agent_type: AgentType,
    env_pinned: &[String],
    config_id: &str,
) -> bool {
    // The unconditional half is the BUILT-IN Cline's only: it exists because
    // that agent's settings panel owns the provider. A custom agent running
    // cline has no such panel, so its saved pick is replayed unless its own
    // launch env pinned the provider (the first half). The dialect keeps that
    // apart by the identity it is handed.
    env_pinned.iter().any(|id| id == config_id)
        || crate::acp::dialect::dialect_for(agent_type).never_replays_option(agent_type, config_id)
}

/// The advertised options minus the ones this launch pinned through the
/// environment. Applied on the way out so all three producers of a
/// `SessionConfigOptions` event share one rule.
pub(crate) fn visible_config_options(
    pinned: &[String],
    config_options: Vec<SessionConfigOption>,
) -> Vec<SessionConfigOption> {
    if pinned.is_empty() {
        return config_options;
    }
    config_options
        .into_iter()
        .filter(|option| !pinned.iter().any(|id| *id == option.id.to_string()))
        .collect()
}

/// Emit the option list an establishment settled on.
pub(super) async fn emit_session_config_options_values(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    config_options: Vec<SessionConfigOption>,
) {
    emit_config_options(state, emitter, config_options, false).await;
}

/// Emit the option list an agent sent once the session was set up: its answer
/// to a `session/set_config_option`, or its own `config_option_update`. Unlike
/// an establishment's, such a list updates the selectors on screen, which for
/// Hermes are partly codeg's own (its dialect's `shape_config_options`).
pub(super) async fn emit_session_config_options_update(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    config_options: Vec<SessionConfigOption>,
) {
    emit_config_options(state, emitter, config_options, true).await;
}

pub(super) async fn emit_config_options(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    config_options: Vec<SessionConfigOption>,
    update: bool,
) {
    // Drop what this launch froze BEFORE mapping, so every producer of this
    // event — establishment, the answer to a set, and the agent's own
    // `config_option_update` push — is filtered by one rule.
    let (pinned, agent_type, fresh_values) = {
        let guard = state.read().await;
        (
            guard.env_pinned_config_option_ids.clone(),
            guard.agent_type,
            guard.standard.fresh_values.clone(),
        )
    };
    let visible = visible_config_options(&pinned, config_options);
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    let mut config_options = map_session_config_options(&visible);
    mark_recommended(&mut config_options, &fresh_values);
    // One critical section, the same one that records the list: the
    // dialect's shaping (Hermes' fold against the selectors on screen, so a
    // pick landing in between is not undone) or the list as mapped.
    emit_with_state_built(state, emitter, |s| {
        if let Some(config_options) =
            dialect.shape_config_options(s, &visible, config_options.clone(), update)
        {
            return Some(AcpEvent::SessionConfigOptions { config_options });
        }
        Some(AcpEvent::SessionConfigOptions { config_options })
    })
    .await;
}

pub(super) async fn emit_selectors_ready(state: &Arc<RwLock<SessionState>>, emitter: &EventEmitter) {
    emit_with_state(state, emitter, AcpEvent::SelectorsReady).await;
}

/// The conventional id of a model selector (see
/// [`crate::acp::dialect::selectors::MODEL_OPTION_ID`]).
pub(super) const MODEL_CONFIG_OPTION_ID: &str = MODEL_OPTION_ID;

/// Apply a composer selector change, on whichever channel this agent really
/// takes it. The ONE dispatcher both the in-turn and the idle loop call —
/// they used to carry a copy each, and an agent routed in one and not the
/// other silently ignored every pick made between turns.
pub(super) async fn set_config_option_for_agent(
    agent_type: AgentType,
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    config_id: String,
    value_id: String,
) -> Result<SetterOutcome, agent_client_protocol::Error> {
    let host = ConnectionHost {
        cx,
        state,
        emitter,
    };
    if let Some(set) =
        dialect_for(agent_type).set_config_option(&host, &session_id.0, &config_id, &value_id)
    {
        return set.await;
    }
    set_session_config_option(cx, session_id, state, emitter, config_id, value_id).await
}

/// Emit the composer's session config-option selectors: the dialect's own
/// establishment for an agent whose selectors codeg builds (some or all of
/// them), the standard preference-application + schema-mapping pipeline for
/// every other one.
///
/// `session_meta` is the establishing answer's `_meta`, for a dialect that
/// reads it. `session_models` is its raw top-level `models`, `None` where none
/// was captured; the standard pipeline reads it for
/// [`session_model_list_offers`].
///
/// `Err`: the session doesn't run on the source it was started for
/// ([`source_not_in_effect`]) or has no model to run on ([`no_model_listed`]),
/// and nothing may be sent on it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_and_emit_session_config_options(
    cx: &ConnectionTo<Agent>,
    session: &AgentSession,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    session_meta: Option<&serde_json::Map<String, serde_json::Value>>,
    session_models: Option<&serde_json::Value>,
    preferred_mode_id: Option<&str>,
    preferred_config_values: &BTreeMap<String, String>,
    initial_config_options: Vec<SessionConfigOption>,
) -> Result<(), agent_client_protocol::Error> {
    // Every establishment starts from an empty ledger. `SessionState` outlives a
    // fork transition, so without this the child would inherit — and defend —
    // whatever the parent asserted, on paths that never write it back: Grok's
    // establishment, and the empty-preferences early return inside
    // `apply_preferred_session_options`. See `SessionState::asserted_config_values`.
    state.write().await.asserted_config_values.clear();
    let dialect = dialect_for(agent_type);
    let host = ConnectionHost {
        cx,
        state,
        emitter,
    };
    let source = SelectorSource {
        session_id: &session.session_id().0,
        meta: session_meta,
        models: session_models,
        modes: session.modes().as_ref(),
        preferred_mode_id,
        preferred_config_values,
        initial_config_options: &initial_config_options,
    };
    if let Some(establish) = dialect.establish_selectors(&host, source) {
        establish.await;
        let refusal = {
            let s = state.read().await;
            dialect.source_refusal(&s, Ok(s.config_options.as_deref().unwrap_or_default()))
        };
        return match refusal {
            Some(message) => Err(source_not_in_effect(agent_type, &message)),
            None => Ok(()),
        };
    }
    let mut initial_config_options = initial_config_options;
    let mut opened = map_session_config_options(&initial_config_options);
    let missing =
        dialect.models_to_ask_for(&*state.read().await, preferred_config_values, &opened);
    if let Some(options) = ask_for_models(cx, session.session_id(), agent_type, &missing).await {
        // Asking set the session to one of them: which it goes on with is
        // still to be judged by the one it opened on.
        let mut offered = map_session_config_options(&options);
        keep_model(&mut offered, &opened);
        opened = offered;
        initial_config_options = options;
    }
    let preferences = dialect.preferences(&*state.read().await, preferred_config_values, &opened);
    let preferred_config_values = preferences.as_ref().unwrap_or(preferred_config_values);
    // What the agent picked on its own, read before the replay below rewrites
    // any of it (see `SessionState::agent_chosen_config_values`). An option the
    // session was opened with holds the user's value already; the agent's own
    // is what a new session starts with.
    {
        let mut chosen = current_config_option_values(&opened);
        let mut s = state.write().await;
        for id in &s.standard.sent_options {
            if let (Some(chosen), Some(fresh)) =
                (chosen.get_mut(id), s.standard.fresh_values.get(id))
            {
                chosen.clone_from(fresh);
            }
        }
        s.agent_chosen_config_values = chosen;
    }
    let updated = apply_preferred_session_options(
        cx,
        session.session_id(),
        session.modes().as_ref(),
        state,
        emitter,
        preferred_mode_id,
        preferred_config_values,
        session_models,
        initial_config_options,
    )
    .await;
    let settled = map_session_config_options(&updated);
    let refusal = dialect.source_refusal(&*state.read().await, Ok(&settled));
    if let Some(message) = refusal {
        // What the message can't say: whether the agent had no such model yet,
        // or answered with another one than it was asked for.
        tracing::warn!(target: "codeg_lib::acp::connection",
            "[ACP][{agent_type}] asked for {:?}; opened with {:?}, settled on {:?}",
            preferred_config_values.get(MODEL_OPTION_ID),
            model_and_offers(&opened),
            model_and_offers(&settled),
        );
        return Err(source_not_in_effect(agent_type, &message));
    }
    if dialect.needs_a_model(agent_type) && model_selector(&settled).is_none() {
        return Err(no_model_listed(agent_type));
    }
    emit_session_config_options_values(state, emitter, updated).await;
    Ok(())
}

/// The pauses between the rounds of [`ask_for_models`].
const ASK_AGAIN_AFTER: [std::time::Duration; 4] = if cfg!(test) {
    [std::time::Duration::from_millis(5); 4]
} else {
    [
        std::time::Duration::from_millis(500),
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(4),
    ]
};

/// Set the session to the first of `models` it takes, asking again for a
/// while: an agent that is still starting may not have found them. The
/// options it then has; `None` when it took none.
async fn ask_for_models(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    agent_type: AgentType,
    models: &[String],
) -> Option<Vec<SessionConfigOption>> {
    if models.is_empty() {
        return None;
    }
    let mut pauses = ASK_AGAIN_AFTER.into_iter();
    loop {
        for model in models {
            let value = SessionConfigOptionValue::value_id(model.clone());
            let id = MODEL_OPTION_ID.to_string();
            let set = set_session_config_option_inner(cx, session_id, id, value).await;
            match set {
                Ok(options) if offers_model(&map_session_config_options(&options), model) => {
                    return Some(options);
                }
                Ok(_) => {}
                Err(error) => tracing::info!(target: "codeg_lib::acp::connection",
                    "[ACP][{agent_type}] {model} isn't there yet: {error}"
                ),
            }
        }
        tokio::time::sleep(pauses.next()?).await;
    }
}

/// Have the model selector of `options` report the model `of` does.
fn keep_model(options: &mut [SessionConfigOptionInfo], of: &[SessionConfigOptionInfo]) {
    let Some((model, ..)) = model_and_offers(of) else {
        return;
    };
    for option in options {
        match &mut option.kind {
            SessionConfigKindInfo::Select(select) if option.id == MODEL_OPTION_ID => {
                select.current_value = model.to_owned();
            }
            _ => {}
        }
    }
}

fn offers_model(options: &[SessionConfigOptionInfo], model: &str) -> bool {
    options.iter().any(|option| match &option.kind {
        SessionConfigKindInfo::Select(select) if option.id == MODEL_OPTION_ID => {
            select.options.iter().any(|offered| offered.value == model)
        }
        _ => false,
    })
}

/// The model a session reports, how many it offers and the first of them, for
/// the log.
fn model_and_offers(options: &[SessionConfigOptionInfo]) -> Option<(&str, usize, Vec<&str>)> {
    options.iter().find_map(|option| match &option.kind {
        SessionConfigKindInfo::Select(select) if option.id == MODEL_OPTION_ID => {
            let first = select.options.iter().take(5).map(|o| o.value.as_str());
            Some((select.current_value.as_str(), select.options.len(), first.collect()))
        }
        _ => None,
    })
}

pub(super) async fn set_session_mode(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    mode_id: String,
) -> Result<(), agent_client_protocol::Error> {
    let req = SetSessionModeRequest::new(session_id.clone(), mode_id.clone());
    cx.send_request_to(Agent, req).block_task().await?;

    sync_synthesized_mode_option(state, emitter, &mode_id).await;
    emit_with_state(state, emitter, AcpEvent::ModeChanged { mode_id }).await;

    Ok(())
}

/// Keep the mode selector codeg builds from an agent's legacy modes
/// (`AcpDialect::mode_option_id`: Kiro's, Hermes') on the mode a plain
/// `session/set_mode` (`codeg-cli run --mode`, say) or the agent itself just
/// switched to. Every other agent's mode selectors are its own and report
/// themselves.
pub(super) async fn sync_synthesized_mode_option(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    mode_id: &str,
) {
    let agent_type = state.read().await.agent_type;
    let Some(id) = dialect_for(agent_type).mode_option_id() else {
        return;
    };
    update_option(&SessionEmitter { state, emitter }, id, mode_id).await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn set_session_config_option(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    config_id: String,
    value_id: String,
) -> Result<SetterOutcome, agent_client_protocol::Error> {
    // An explicit set means someone has taken ownership of this option — the
    // user in the composer, or the post-establishment re-assert (already
    // drained). Either way the establishment-time value stops being the one to
    // defend, or the user's own pick would be reverted by the next push.
    // Establishment itself goes through `..._inner` and is unaffected.
    state
        .write()
        .await
        .asserted_config_values
        .remove(&config_id);
    // The whole selector transport carries values as opaque strings; only here,
    // at the wire, does the option's advertised kind decide how to encode it.
    let is_boolean = state
        .read()
        .await
        .config_options
        .as_ref()
        .and_then(|opts| opts.iter().find(|o| o.id == config_id))
        .is_some_and(|o| matches!(o.kind, SessionConfigKindInfo::Boolean(_)));
    let value = encode_config_option_value(is_boolean, &value_id);
    let updated = set_session_config_option_inner(cx, session_id, config_id.clone(), value).await?;
    // Compare BEFORE emitting: the agent's answer is the only place a request and
    // its outcome are correlated. Once the option list is broadcast it is
    // indistinguishable from an unsolicited update.
    let mapped = map_session_config_options(&updated);
    if let Some(rejection) = config_option_rejection(&mapped, &config_id, &value_id) {
        emit_with_state(state, emitter, rejection).await;
    }
    let outcome = config_option_outcome(&mapped, &config_id);
    emit_session_config_options_update(state, emitter, updated).await;
    Ok(outcome)
}

/// Build a [`AcpEvent::ConfigOptionRejected`] when the agent's answer settled the
/// option somewhere other than where the request asked.
///
/// Takes the mapped form so grouped and ungrouped selects are already flattened
/// into one value list. Returns `None` when the pick was honoured, when the agent
/// didn't advertise the option at all (nothing to compare against), or for a
/// non-select kind — silence is the right default, since a spurious "your pick was
/// changed" notice is worse than none.
pub(super) fn config_option_rejection(
    updated: &[SessionConfigOptionInfo],
    config_id: &str,
    requested: &str,
) -> Option<AcpEvent> {
    let option = updated.iter().find(|o| o.id == config_id)?;
    let SessionConfigKindInfo::Select(select) = &option.kind else {
        return None;
    };
    if select.current_value == requested {
        return None;
    }
    // Labels, not ids: the composer's dropdown shows names, so the notice has to
    // name the same things the user was looking at.
    let label = |value: &str| {
        select
            .options
            .iter()
            .find(|item| item.value == value)
            .map(|item| item.name.clone())
            .unwrap_or_else(|| value.to_string())
    };
    Some(AcpEvent::ConfigOptionRejected {
        config_id: config_id.to_string(),
        option_name: option.name.clone(),
        requested: label(requested),
        actual: label(&select.current_value),
        requested_value: requested.to_string(),
        actual_value: select.current_value.clone(),
    })
}

/// What an on/off option's opaque value says: `"true"`/`"false"` for a boolean,
/// the agent's own `"on"`/`"Off"` for a select.
fn switch_state(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" => Some(true),
        "false" | "off" => Some(false),
        _ => None,
    }
}

/// A saved on/off `value` written as `option` offers it. An agent offers the
/// same option as a boolean or as a select, depending on whether it was told
/// that codeg takes booleans (`ClientCapability::BooleanOptions`), and a saved
/// choice outlives a change of that. A value the select lists, one that is no
/// switch's, and one of an option the agent doesn't list are left as they are.
pub(super) fn respell_switch_value(option: Option<&SessionConfigOption>, value: &str) -> String {
    let respelled = option.zip(switch_state(value)).and_then(|(option, on)| {
        match &option.kind {
            SessionConfigKind::Boolean(_) => Some(on.to_string()),
            SessionConfigKind::Select(_) if !select_offers_value(option, value) => {
                select_value_ids(option)
                    .into_iter()
                    .find(|offered| switch_state(offered) == Some(on))
            }
            _ => None,
        }
    });
    respelled.unwrap_or_else(|| value.to_string())
}

/// Encode a selector value for `session/set_config_option`.
///
/// codeg keeps config values as opaque `String`s end to end (Tauri command, web
/// handler, and the per-agent preference store all use `Record<string, string>`
/// semantics), so the boolean round-trip is `"true"` ⇄ `true` and happens only
/// here. A `select` value stays a bare `{"value": "…"}`, byte-for-byte what
/// codeg sent before boolean options existed — every non-cline agent's wire
/// traffic is unchanged.
pub(super) fn encode_config_option_value(is_boolean: bool, value: &str) -> SessionConfigOptionValue {
    if is_boolean {
        SessionConfigOptionValue::boolean(switch_state(value) == Some(true))
    } else {
        SessionConfigOptionValue::value_id(value.to_string())
    }
}

/// Whether an advertised option already holds `value`, so applying a saved
/// preference at connect can skip the round-trip. Reads the same `"true"` ⇄
/// `true` encoding [`encode_config_option_value`] writes; an option kind this
/// build cannot interpret is treated as "does not match" so the agent, not
/// codeg, decides.
pub(super) fn config_option_already_holds(option: &SessionConfigOption, value: &str) -> bool {
    match &option.kind {
        SessionConfigKind::Select(s) => s.current_value.to_string() == value,
        SessionConfigKind::Boolean(b) => b.current_value == (switch_state(value) == Some(true)),
        _ => false,
    }
}

/// Whether the option's OWN advertisement proves `value` is not selectable, so
/// replaying a saved preference for it at connect is a guaranteed error.
///
/// This exists because a saved preference outlives the value it names.
/// claude-agent-acp 0.76.0 is the case that forced it: once codeg advertises
/// the AIR `recommendedValue` capability, the adapter REMOVES the `default` row
/// from the model and effort selectors, and a user who had picked it keeps
/// re-sending `"default"` on every connect forever — the option they would have
/// to re-pick to overwrite it no longer exists. Nothing tells the user, so the
/// preference cannot heal itself.
///
/// Decided from the agent's own answer, never from an agent id or a pinned
/// version. That distinction is load-bearing: the registry pin only governs
/// what codeg INSTALLS, while `resolve_npx_command` launches whatever
/// `claude-agent-acp` is on PATH — so "this is the built-in Claude Code agent"
/// says nothing about which release is actually running, and pruning on that
/// assumption would silently discard a still-valid pick on an older adapter.
///
/// One selector no longer makes the error certain: since claude-agent-acp
/// 0.107.3 (#1630), Claude Code's model selector passes an id it does not list
/// to the CLI, which checks it with a one-token API request and runs it if the
/// account or gateway serves it. The screen still applies there. A saved pick
/// that the selector stopped listing is skipped, since replaying a stale pick
/// would cost that request on every connect.
///
/// Deliberately narrow, in three ways:
///
/// * Only a `select`. A boolean takes both values by construction.
/// * Only a NON-EMPTY value list. Some agents announce an empty
///   `SessionConfigOptions` first and push the real one later (see
///   `AcpManager::probe_agent_options`), and an option kind this build cannot
///   decode also flattens to nothing — neither proves anything.
/// * Only an option the agent ADVERTISED. An id that never appeared is left to
///   the agent, exactly as before: codex answers `set_config_option` for ids it
///   does not advertise (see the call site in
///   [`apply_preferred_session_options`]).
pub(super) fn config_option_rejects_value(option: &SessionConfigOption, value: &str) -> bool {
    let advertised = select_value_ids(option);
    !advertised.is_empty() && !advertised.iter().any(|offered| offered == value)
}

/// Every value a `select` option lists; none for another kind. Grouped and
/// ungrouped are one flat namespace here, the same way
/// `config_option_rejection` reads them.
fn select_value_ids(option: &SessionConfigOption) -> Vec<String> {
    let SessionConfigKind::Select(select) = &option.kind else {
        return Vec::new();
    };
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => {
            options.iter().map(|o| o.value.to_string()).collect()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter().map(|o| o.value.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether a saved model pick the model selector no longer lists is one the
/// agent still takes: Google Antigravity's, when the same answer's flat model
/// list ([`session_model_ids`]) names it.
///
/// Antigravity 1.4.0 is what makes this reachable. Its `model` selector lists
/// each model family once (`gemini-3.1-pro`) and offers the thinking-level
/// variants in a separate `thinking_level` select, where 1.3.0 listed every
/// variant as a model of its own (`gemini-3.1-pro-high`). Picking a model in
/// codeg saved its value, so a user who chose one before has a variant id
/// stored, and [`config_option_rejects_value`] rightly finds it missing from
/// the selector: every connect would silently land on the default model. The
/// server still takes the variant. Its `set_config_option` passes a concrete
/// model id through ("so values a client persisted before grouping still
/// apply", upstream's `resolve_model_id`) and checks it against the flat
/// `models` list it keeps for older clients; measured live, 1.4.0 answers
/// `gemini-3.1-pro-high` with the family `gemini-3.1-pro` at level `high`.
///
/// Replayed as saved rather than split into family and level here, because an
/// id does not always spell its level: 1.4.0's own table maps the sign-in id
/// `gemini-3.5-flash-low` to the `medium` level. Only the server knows the
/// mapping.
///
/// Deliberately narrow:
///
/// * Only Antigravity, the one agent observed keeping a flat list it still
///   accepts next to a selector that stopped listing those values.
/// * Only the model selector, and only a value the flat list names exactly. An
///   answer without that list (`session/load` is a typed send and captures
///   none) leaves the value screened out as before.
pub(super) fn session_model_list_offers(
    agent_type: AgentType,
    option: &SessionConfigOption,
    value: &str,
    session_models: Option<&serde_json::Value>,
) -> bool {
    crate::acp::dialect::dialect_for(agent_type)
        .selector_flag(crate::acp::dialect::SelectorFlag::ModelListOffersValues)
        && is_model_config_option(option)
        && session_model_ids(session_models).contains(&value)
}

/// [`config_option_rejects_value`] for the mode channel: whether the session's
/// OWN mode list proves a saved `preferred_mode_id` cannot be selected, so
/// `session/set_mode` for it at connect is a guaranteed error.
///
/// claude-agent-acp 0.81.1 (#1165) is what makes this reachable: it withdraws
/// `bypassPermissions` from `availableModes` whenever any settings tier sets
/// `permissions.disableBypassPermissionsMode: "disable"` (the CLI refuses the
/// mode then too), and answers a `set_mode` for it with `Mode bypassPermissions
/// is not available in this session` — measured live, with the control run
/// (setting absent) listing and accepting the mode. The same happens to a root
/// user outside a sandbox and to any other mode an agent retires. A preference
/// saved before would otherwise fail on every connect, for good.
///
/// Same judgment as for config options, and the same reasons: decided off the
/// agent's answer rather than an agent id or the registry pin (an older adapter
/// on PATH may still list the mode), and an EMPTY list proves nothing.
pub(super) fn session_modes_reject_id(modes: &SessionModeState, mode_id: &str) -> bool {
    !modes.available_modes.is_empty()
        && !modes
            .available_modes
            .iter()
            .any(|mode| mode.id.to_string() == mode_id)
}

/// Whether an advertised option IS the agent's model selector. ACP reserves no
/// id for it, so match either signal — the `category` every agent that has a
/// model publishes it under (see [`current_model_id_from_opts`]) or the
/// conventional `model` id, the same pair the frontend's `isModelConfigOption`
/// checks.
pub(super) fn is_model_config_option(option: &SessionConfigOption) -> bool {
    matches!(option.category, Some(SessionConfigOptionCategory::Model))
        || option.id.to_string() == MODEL_CONFIG_OPTION_ID
}

/// Whether an advertised option is the agent's session-mode selector: the
/// `mode` category or the conventional `mode` id, the pair `SessionState`
/// follows the session's mode from. Grok's effort list carries the category
/// too, which is why callers also check the value is one of the session's
/// modes.
pub(super) fn is_mode_config_option(option: &SessionConfigOption) -> bool {
    matches!(option.category, Some(SessionConfigOptionCategory::Mode))
        || option.id.to_string() == "mode"
}

/// Whether a `select` option lists `value` as one of its rows. Unlike
/// [`config_option_rejects_value`], an empty or undecodable list says no.
pub(super) fn select_offers_value(option: &SessionConfigOption, value: &str) -> bool {
    select_value_ids(option).iter().any(|offered| offered == value)
}

/// Point every mode selector in `options` that lists `mode_id` at it.
pub(super) fn point_mode_options_at(options: &mut [SessionConfigOption], mode_id: &str) {
    for option in options.iter_mut() {
        if !is_mode_config_option(option) || !select_offers_value(option, mode_id) {
            continue;
        }
        if let SessionConfigKind::Select(select) = &mut option.kind {
            select.current_value = mode_id.to_string().into();
        }
    }
}

/// Saved preferences in application order: the options the model list hangs
/// off ([`option_scopes_model_list`]), then the model selector, then every
/// other id in its natural (sorted) order.
///
/// Order is load-bearing because a model switch RE-SCOPES the options hanging
/// off it. Cursor's parameterized picker is the case that forced this: it
/// answers `set_config_option("model", …)` by reloading THAT model's own saved
/// (or default) parameter values, and rejects a parameter id the model in
/// effect does not define. Replaying by raw key order would put `fast` before
/// `model` and lose it to the switch — or hard-fail it against the outgoing
/// model. Grok's dedicated path (`apply_grok_preferred_options`) already
/// hard-codes the same order for the same reason; this is the generic half.
///
/// The same holds one level up: goose lists `provider` ahead of `model` and
/// re-lists `model` for the provider picked (#1504). Replaying the model first
/// would send it against the outgoing provider's list — skipped as not offered
/// — and the provider switch after it would leave goose on that provider's
/// default model.
///
/// A preferred id the agent never advertised is ordered as a non-model option
/// unless it is literally `model` — the fallback stays deliberately narrow
/// because an unadvertised id is still sent (see `apply_preferred_session_options`).
pub(super) fn order_preferred_config_values<'a>(
    options: &[SessionConfigOption],
    preferred: &'a BTreeMap<String, String>,
) -> Vec<(&'a String, &'a String)> {
    let advertised = |config_id: &str| options.iter().find(|o| o.id.to_string() == config_id);
    let model_at = options.iter().position(is_model_config_option);
    let scopes_model = |config_id: &str| {
        model_at.is_some_and(|at| {
            options[..at]
                .iter()
                .any(|o| o.id.to_string() == config_id && option_scopes_model_list(o))
        })
    };
    let (scope, rest): (Vec<_>, Vec<_>) =
        preferred.iter().partition(|(config_id, _)| scopes_model(config_id));
    let (model, rest): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(config_id, _)| {
        advertised(config_id).map_or(config_id.as_str() == MODEL_CONFIG_OPTION_ID, |o| {
            is_model_config_option(o)
        })
    });
    scope.into_iter().chain(model).chain(rest).collect()
}

/// Whether an option the agent lists AHEAD of its model selector is one the
/// model list can hang off — goose's `provider` (#1504): anything but the mode
/// and thought-level selectors, which never decide which models are offered.
/// The frontend's `buildOptionRows` puts the same rows ahead of the model.
pub(super) fn option_scopes_model_list(option: &SessionConfigOption) -> bool {
    !is_model_config_option(option)
        && !is_mode_config_option(option)
        && !matches!(
            option.category,
            Some(SessionConfigOptionCategory::ThoughtLevel)
        )
}

/// Wire-level half of `set_session_config_option`: send the JSON-RPC request and
/// return the agent's new config-options list, without touching SessionState or
/// emitting events. Used at session-init to apply saved preferences before the
/// single emit_session_config_options call so the frontend never sees an
/// "agent default → user preference" flicker.
pub(super) async fn set_session_config_option_inner(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    config_id: String,
    value: SessionConfigOptionValue,
) -> Result<Vec<SessionConfigOption>, agent_client_protocol::Error> {
    let req = SetSessionConfigOptionRequest::new(session_id.clone(), config_id, value);
    let response = cx.send_request_to(Agent, req).block_task().await?;
    Ok(response.config_options)
}

/// Apply user-saved mode and config-option preferences to a freshly-attached
/// session BEFORE the initial `session_modes` / `session_config_options`
/// events are emitted to the frontend.
///
/// This is the single ownership point for "preference → agent state" — the
/// frontend stores the user's last selections per agent_type and ships them
/// to the backend on connect; we then call `session/set_mode` and
/// `session/set_config_option` to align the agent process so the snapshot
/// the frontend will see (whether via WS `snapshot` frame or fetched HTTP
/// snapshot) already reflects the user's choices. No client-side
/// "intercept event and rewrite then sync back" hack — single source of truth.
///
/// Returns the (possibly updated) list of config options that the caller
/// should emit. Mode preferences trigger a `ModeChanged` event from
/// `set_session_mode`, which the caller's `emit_session_modes` immediately
/// precedes — so the frontend sees `SessionModes{default}` then
/// `ModeChanged{preferred}` and converges to the preferred value before
/// `SelectorsReady` fires. Failures on individual preferences are logged
/// and skipped so a stale/invalid preference can't block session startup.
///
/// `session_models` is the establishing answer's raw top-level `models`, when
/// one was captured (see [`session_model_list_offers`]).
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_preferred_session_options(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    session_modes: Option<&SessionModeState>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    preferred_mode_id: Option<&str>,
    preferred_config_values: &BTreeMap<String, String>,
    session_models: Option<&serde_json::Value>,
    initial_config_options: Vec<SessionConfigOption>,
) -> Vec<SessionConfigOption> {
    let mut options = initial_config_options;
    // Ids this launch must not replay a saved preference for — see
    // `config_option_never_replayed`, which the option probe shares.
    let (pinned, agent_type) = {
        let guard = state.read().await;
        (guard.env_pinned_config_option_ids.clone(), guard.agent_type)
    };
    let never_replayed =
        |config_id: &str| config_option_never_replayed(agent_type, &pinned, config_id);
    let always_sets_model = dialect_for(agent_type).selector_flag(SelectorFlag::AlwaysSetsModel);
    // When the agent's own mode selector is among the saved options, the replay
    // below restores the mode through it, and the saved legacy mode is not sent
    // as well: a row saved before the session followed that selector can hold
    // a stale one next to it (#1309 — `modeId: default` beside `mode: yolo`),
    // and `session/set_mode` for it would switch the agent back while the
    // selector, read before the switch, still showed the saved value.
    let mode_restored_by_option = session_modes.is_some_and(|modes| {
        options.iter().any(|option| {
            let config_id = option.id.to_string();
            is_mode_config_option(option)
                && !never_replayed(&config_id)
                && preferred_config_values
                    .get(&config_id)
                    .is_some_and(|value| {
                        select_offers_value(option, value)
                            && modes
                                .available_modes
                                .iter()
                                .any(|mode| mode.id.to_string() == *value)
                    })
        })
    });
    if let Some(pref_mode) = preferred_mode_id.filter(|_| !mode_restored_by_option) {
        let needs_apply = session_modes
            .map(|m| m.current_mode_id.to_string() != pref_mode)
            .unwrap_or(false);
        // Same rule as `config_option_rejects_value` below, for the mode
        // channel: a saved mode the session no longer lists can only fail.
        let withdrawn = session_modes.is_some_and(|m| session_modes_reject_id(m, pref_mode));
        if needs_apply && withdrawn {
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] skipping preferred mode '{pref_mode}' on connect: \
                 the agent no longer offers that mode"
            );
        } else if needs_apply {
            match set_session_mode(cx, session_id, state, emitter, pref_mode.to_string()).await {
                // The list emitted below was read before the switch, and an
                // agent need not push a fresh one for it (Antigravity 1.5.2
                // answers `set_mode` with `{}`): point its mode selector at the
                // mode, or the screen shows the old one and the session's mode
                // follows that selector back (`SessionState`).
                Ok(()) => point_mode_options_at(&mut options, pref_mode),
                Err(e) => tracing::error!(target: "codeg_lib::acp::connection", 
                    "[ACP] failed to apply preferred mode '{pref_mode}' on connect: {e}"
                ),
            }
        }
    }

    if preferred_config_values.is_empty() {
        return options;
    }

    // Model first — see `order_preferred_config_values`. Ordered once against
    // the INITIAL list: every later list is the same agent's answer to a set,
    // so the model selector cannot move between ids mid-replay.
    let ordered = order_preferred_config_values(&options, preferred_config_values);
    // What went out as `configOptions` with the request that opened this
    // session, and is not set a second time (see `prepare_initial_options`).
    let sent = std::mem::take(&mut state.write().await.standard.sent_options);
    let mut model_not_set: Option<&String> = None;
    for (config_id, value_id) in ordered {
        if never_replayed(config_id) {
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] skipping preferred config '{config_id}'='{value_id}' on connect: \
                 codeg owns this option rather than the composer"
            );
            continue;
        }
        // Skip the round-trip when the agent's current value already matches,
        // unless its report can't be relied on (`SelectorFlag::AlwaysSetsModel`).
        // Note: codex-acp advertises "mode" as a config option (so the match
        // check below normally fires), but we still do NOT skip when a
        // requested config_id is absent from the advertised options — an agent
        // may accept `set_config_option` for an id it never advertised. codex
        // does: its `applySessionConfigOption` switches on `configId` alone,
        // with no advertised-list check (verified in the 1.7.0 bundle). So let
        // the agent decide.
        let advertised = options.iter().find(|o| o.id.to_string() == *config_id);
        // Against the list as it is now: a model set before this one can
        // change how the option is offered.
        let value_id = &respell_switch_value(advertised, value_id);
        let already_matches =
            advertised.is_some_and(|o| config_option_already_holds(o, value_id.as_str()));
        let set_anyway = always_sets_model
            && !sent.contains(config_id)
            && advertised.is_some_and(is_model_config_option);
        if already_matches && !set_anyway {
            continue;
        }
        // The agent had this one when it opened the session and left it out:
        // an unknown or no longer valid value, by the protocol.
        if sent.contains(config_id) {
            tracing::info!(target: "codeg_lib::acp::connection",
                "[ACP] preferred config '{config_id}'='{value_id}' was not taken: \
                 the agent opened the session without it"
            );
            continue;
        }
        // …and skip a value the option's own advertisement rules out. Sending
        // it can only fail, and a saved preference for a value an agent
        // retired would otherwise fail on EVERY connect for good — see
        // `config_option_rejects_value` for why this is decided here, off the
        // agent's answer, rather than from the agent id or the registry pin.
        // The one exception is a model the same answer still offers in its
        // flat list (see `session_model_list_offers`).
        if let Some(option) =
            advertised.filter(|o| config_option_rejects_value(o, value_id.as_str()))
        {
            if !session_model_list_offers(agent_type, option, value_id, session_models) {
                tracing::info!(target: "codeg_lib::acp::connection", 
                    "[ACP] skipping preferred config '{config_id}'='{value_id}' on connect: \
                     the agent no longer offers that value"
                );
                continue;
            }
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] preferred config '{config_id}'='{value_id}' is no longer a row of \
                 its selector; replaying it as saved, since the agent's session model \
                 list still offers it"
            );
        }
        // Encode against what the agent advertised for this id. An id the agent
        // never advertised falls back to the select form — the same value shape
        // codeg has always sent (see the note above on unadvertised "mode").
        let is_boolean =
            advertised.is_some_and(|o| matches!(o.kind, SessionConfigKind::Boolean(_)));
        let value = encode_config_option_value(is_boolean, value_id);
        match set_session_config_option_inner(cx, session_id, config_id.clone(), value).await {
            Ok(updated) => options = updated,
            Err(e) => {
                tracing::error!(target: "codeg_lib::acp::connection", 
                    "[ACP] failed to apply preferred config '{config_id}'='{value_id}' \
                     on connect: {e}"
                );
                // The options may name this model all the same, but such an
                // agent's report confirms nothing.
                if set_anyway {
                    model_not_set = Some(config_id);
                }
            }
        }
    }

    // Record what the agent CONFIRMED, not what we asked for, so a rejected or
    // rewritten pick is never re-asserted against the agent's own verdict
    // (`config_option_rejection` already tells the user about those). See
    // `SessionState::asserted_config_values` for why this is retained at all.
    let settled = current_config_option_values(&map_session_config_options(&options));
    //
    // Assigned unconditionally, empty result included: establishment OWNS the
    // ledger. `SessionState` spans fork transitions, so merging into whatever
    // the previous session left behind would defend values this session never
    // asserted — and, when the agent rejected them here, values it has already
    // refused once.
    state.write().await.asserted_config_values = preferred_config_values
        .iter()
        .filter_map(|(config_id, value_id)| {
            let option = options.iter().find(|o| o.id.to_string() == *config_id);
            let value_id = respell_switch_value(option, value_id);
            (settled.get(config_id) == Some(&value_id) && model_not_set != Some(config_id))
                .then(|| (config_id.clone(), value_id))
        })
        .collect();

    options
}

/// Compare an agent-pushed config-option list against the values codeg asserted
/// at session establishment and return the ones the push contradicts, removing
/// each from the ledger as it is returned, **in application order**.
///
/// Removing on read is what bounds this: an option can be re-asserted at most
/// once per session, so an agent that re-pins unconditionally costs one extra
/// round-trip instead of an endless ping-pong. An empty ledger (the state after
/// the first prompt, and for every agent that doesn't push) makes this a cheap
/// read of a `BTreeMap` that is almost always empty.
///
/// The order is not cosmetic, and a `BTreeMap`'s alphabetical one is wrong.
/// Reverting a model re-pin is precisely the case where a single push drifts
/// BOTH the model and the effort hanging off it, and replaying `effort` before
/// `model` lets the model switch re-scope effort right back — with both ledger
/// entries already spent. `order_preferred_config_values` is the same
/// model-first rule the establishment replay uses, for the same reason.
pub(super) async fn take_asserted_config_drift(
    state: &Arc<RwLock<SessionState>>,
    pushed: &[SessionConfigOption],
) -> Vec<(String, String)> {
    if state.read().await.asserted_config_values.is_empty() {
        return Vec::new();
    }
    let pushed_values = current_config_option_values(&map_session_config_options(pushed));
    let drifted: BTreeMap<String, String> = {
        let mut snapshot = state.write().await;
        let drifted: BTreeMap<String, String> = snapshot
            .asserted_config_values
            .iter()
            .filter(|(config_id, asserted)| {
                pushed_values
                    .get(*config_id)
                    .is_some_and(|pushed| pushed != *asserted)
            })
            .map(|(config_id, asserted)| (config_id.clone(), asserted.clone()))
            .collect();
        for config_id in drifted.keys() {
            snapshot.asserted_config_values.remove(config_id);
        }
        drifted
    };
    order_preferred_config_values(pushed, &drifted)
        .into_iter()
        .map(|(config_id, value_id)| (config_id.clone(), value_id.clone()))
        .collect()
}
