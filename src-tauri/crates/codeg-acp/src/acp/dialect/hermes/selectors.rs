//! The selectors codeg builds for Hermes itself, from the session answer's
//! legacy `models` and `modes`: the model and the edit-approval mode, each
//! moved on the channel every Hermes takes it on.

use std::collections::BTreeMap;

use agent_client_protocol::schema::v1::SessionModeState;
use serde_json::Value;

use super::{
    hermes_choice_provider, HERMES_EDIT_POLICY_OPTION_ID, HERMES_MODEL_OPTION_ID,
    HERMES_MODE_OPTION_ID,
};
use crate::acp::connection::{
    current_config_option_values, map_session_config_options, visible_config_options, SetterOutcome,
};
use crate::acp::dialect::selectors::{
    mode_state_option, select_offers_other, session_model_state_option, set_select_current,
    set_session_mode, set_session_model, update_option,
};
use crate::acp::dialect::{DialectHost, SelectorSource};
use crate::acp::types::{
    AcpEvent, SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectGroupInfo,
};

/// The selectors codeg builds for Hermes itself, from the session reply's
/// legacy `models` and `modes`.
pub(crate) const HERMES_SYNTHESIZED_OPTION_IDS: &[&str] =
    &[HERMES_MODEL_OPTION_ID, HERMES_MODE_OPTION_ID];

/// Hermes lists its models in the session reply's legacy `models` (verified
/// against 0.21.6, 0.22.2, 0.22.6, 0.22.7, 0.23.0, 0.23.1, 0.23.3 to 0.23.6,
/// 1.0.3, 1.0.4, 1.0.8, 1.1.0, 1.1.2 and 1.1.3): every signed-in provider's
/// models and every named endpoint's (`providers:` in config.yaml, codeg's own
/// `custom:codeg` among them), with `provider:model` ids — `openrouter:anthropic/claude-opus-5.5`,
/// `custom:codeg:glm-5.2`. Through
/// 0.22.2 that is the only place: it sends no `configOptions`, and takes a
/// switch only as `session/set_model`, its `session/set_config_option` storing
/// whatever it is sent and answering an empty list. From 0.22.6 (0.23.1 is the
/// pin) Hermes also sends the same rows, without the provider notes, as a
/// `model` config option and takes a switch either way; codeg keeps building
/// its selector from the legacy list and folds Hermes' own option into it
/// ([`super::fold_hermes_config_options`]).
///
/// The rows are grouped by provider under the label Hermes gives it, as in
/// its own `/model` picker. The label comes off each row's name (`OpenRouter ·
/// anthropic/…`) and out of its description (`Provider: OpenRouter`), and so
/// does the `current` mark there: it names the model the session started on,
/// and goes stale at the first switch.
pub(crate) fn synthesize_hermes_model_option(
    models: Option<&Value>,
) -> Option<SessionConfigOptionInfo> {
    let mut option = session_model_state_option(models)?;
    let SessionConfigKindInfo::Select(select) = &mut option.kind else {
        return Some(option);
    };
    let mut keys = Vec::with_capacity(select.options.len());
    for row in &mut select.options {
        let (label, notes) = row
            .description
            .as_deref()
            .map(split_hermes_model_description)
            .unwrap_or_default();
        row.description = notes;
        if let Some(model) = label
            .as_deref()
            .and_then(|label| row.name.strip_prefix(&format!("{label} · ")))
        {
            row.name = model.to_string();
        }
        // By label where Hermes gives one: a model id may hold colons of its
        // own (`custom:ollama:llama3:8b`), a label is the provider's name.
        let key = label
            .clone()
            .or_else(|| hermes_choice_provider(&row.value).map(str::to_string));
        keys.push(key.map(|key| (key.clone(), label.unwrap_or(key))));
    }
    // A row without a provider would need a group without a name: such a
    // list stays flat.
    let mut groups: Vec<SessionConfigSelectGroupInfo> = Vec::new();
    for (row, key) in select.options.iter().zip(keys) {
        let Some((key, name)) = key else {
            groups.clear();
            break;
        };
        match groups.iter_mut().find(|g| g.group == key) {
            Some(group) => group.options.push(row.clone()),
            None => groups.push(SessionConfigSelectGroupInfo {
                group: key,
                name,
                options: vec![row.clone()],
            }),
        }
    }
    select.groups = groups;
    Some(option)
}

/// Split a Hermes model description — `Provider: <label>`, then ` • `-joined
/// notes, `current` among them on the model the session started on — into
/// the label and the other notes.
pub(crate) fn split_hermes_model_description(description: &str) -> (Option<String>, Option<String>) {
    let mut label = None;
    let mut notes = Vec::new();
    for (index, part) in description.split(" • ").map(str::trim).enumerate() {
        match part.strip_prefix("Provider:") {
            Some(name) if index == 0 => {
                label = Some(name.trim().to_string()).filter(|name| !name.is_empty());
            }
            _ if part.is_empty() || part == "current" => {}
            _ => notes.push(part),
        }
    }
    (label, (!notes.is_empty()).then(|| notes.join(" • ")))
}

/// Hermes' ACP modes — its edit-approval policies (`default`, `accept_edits`,
/// `dont_ask`) — as a selector.
pub(crate) fn hermes_mode_option(modes: &SessionModeState) -> Option<SessionConfigOptionInfo> {
    mode_state_option(modes, HERMES_MODE_OPTION_ID, "Mode")
}

/// On connect, re-apply the model and mode the user last picked for Hermes
/// (saved per agent by the composer), each only when it differs from what the
/// session already runs and is still offered, on the channel every Hermes
/// takes it on — the shared pipeline would send a `session/set_config_option`,
/// which Hermes through 0.22.2 stores and ignores. A failure leaves the session
/// on what it started on.
async fn apply_hermes_preferred_options<H: DialectHost + ?Sized>(
    host: &H,
    session_id: &str,
    opts: &mut [SessionConfigOptionInfo],
    preferred_model: Option<&str>,
    preferred_mode: Option<&str>,
) {
    if let Some(pref) =
        preferred_model.filter(|pref| select_offers_other(opts, HERMES_MODEL_OPTION_ID, pref))
    {
        match set_session_model(host, session_id, pref).await {
            Ok(()) => set_select_current(opts, HERMES_MODEL_OPTION_ID, pref),
            Err(e) => tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to apply preferred hermes model '{pref}': {e}"),
        }
    }
    if let Some(pref) =
        preferred_mode.filter(|pref| select_offers_other(opts, HERMES_MODE_OPTION_ID, pref))
    {
        match set_session_mode(host, session_id, pref).await {
            Ok(()) => {
                set_select_current(opts, HERMES_MODE_OPTION_ID, pref);
                host.emit(AcpEvent::ModeChanged {
                    mode_id: pref.to_string(),
                })
                .await;
            }
            Err(e) => tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to apply preferred hermes mode '{pref}': {e}"),
        }
    }
}

/// Establish Hermes' selectors around `model`, the one built from the answer's
/// `models`.
pub(crate) async fn establish_hermes_selectors(
    host: &dyn DialectHost,
    source: SelectorSource<'_>,
    model: SessionConfigOptionInfo,
) {
    // As for Kiro: once Hermes has a model selector its modes have to be a
    // config option too, or the composer drops them. Hermes through 0.22.2
    // takes neither as a config option, so their saved values go out on their
    // own channels, which 0.22.6 through 0.23.0 take as well, and only the rest
    // through the shared pipeline.
    let standard_prefs: BTreeMap<String, String> = source
        .preferred_config_values
        .iter()
        .filter(|(id, _)| !HERMES_SYNTHESIZED_OPTION_IDS.contains(&id.as_str()))
        .map(|(id, value)| (id.clone(), value.clone()))
        .collect();
    // What the agent picked on its own, read before either replay below
    // rewrites it (see `SessionState::agent_chosen_config_values`).
    let mut agent_chosen =
        current_config_option_values(&map_session_config_options(source.initial_config_options));
    let updated = host
        .replay_preferences(SelectorSource {
            preferred_mode_id: None,
            preferred_config_values: &standard_prefs,
            ..source
        })
        .await;
    let mut synthesized = vec![model];
    if let Some(mode) = source.modes.and_then(hermes_mode_option) {
        synthesized.push(mode);
    }
    agent_chosen.extend(current_config_option_values(&synthesized));
    host.state().write().await.agent_chosen_config_values = agent_chosen;
    // A mode saved before Hermes had a mode selector was saved as the legacy
    // mode.
    let preferred_mode = source
        .preferred_config_values
        .get(HERMES_MODE_OPTION_ID)
        .map(String::as_str)
        .or(source.preferred_mode_id);
    apply_hermes_preferred_options(
        host,
        source.session_id,
        &mut synthesized,
        source
            .preferred_config_values
            .get(HERMES_MODEL_OPTION_ID)
            .map(String::as_str),
        preferred_mode,
    )
    .await;
    let pinned = host.state().read().await.env_pinned_config_option_ids.clone();
    let mut infos = map_session_config_options(&visible_config_options(&pinned, updated));
    // From 0.22.6 Hermes lists options of its own as well: its `model` is the
    // selector above, and its `edit_approval_policy` is the mode selector's
    // setting under other ids. Their values here predate the replay above, so
    // they are dropped, not folded.
    let shows_mode = synthesized.iter().any(|o| o.id == HERMES_MODE_OPTION_ID);
    infos.retain(|o| {
        !HERMES_SYNTHESIZED_OPTION_IDS.contains(&o.id.as_str())
            && !(shows_mode && o.id == HERMES_EDIT_POLICY_OPTION_ID)
    });
    synthesized.extend(infos);
    host.emit(AcpEvent::SessionConfigOptions {
        config_options: synthesized,
    })
    .await;
}

/// Apply a composer selector change for Hermes: the model and mode on the
/// channels every Hermes takes them on, anything else (0.22.6's
/// `reasoning_effort`) on the shared path.
pub(crate) async fn set_hermes_config_option<H: DialectHost + ?Sized>(
    host: &H,
    session_id: &str,
    config_id: &str,
    value_id: &str,
) -> Result<SetterOutcome, agent_client_protocol::Error> {
    let outcome = match config_id {
        // Hermes answers `{}` once the session runs on the new model, without
        // naming it; a model no provider serves is an error instead. So is a
        // turn in progress through 0.22.2. From 0.22.6 a pick made during a
        // turn is answered `{}` instead: Hermes says in the conversation that
        // the model "applies from your next message" and runs the next turn on
        // it (measured on 0.22.7 and 0.23.0); by its source it can also refuse
        // the pick or ask about it when the turn ends.
        HERMES_MODEL_OPTION_ID => {
            set_session_model(host, session_id, value_id).await?;
            SetterOutcome::Accepted
        }
        HERMES_MODE_OPTION_ID => {
            set_session_mode(host, session_id, value_id).await?;
            host.emit(AcpEvent::ModeChanged {
                mode_id: value_id.to_string(),
            })
            .await;
            SetterOutcome::Confirmed {
                current: value_id.to_string(),
            }
        }
        _ => return host.set_standard_option(session_id, config_id, value_id).await,
    };
    update_option(host, config_id, value_id).await;
    Ok(outcome)
}
