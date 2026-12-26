//! ACP dialect for hermes (`hermes acp`).
//!
//! Hermes reads its MCP servers from its own config, keeps an `.env` beside it
//! that codeg aligns before each launch, and lists its models only in the
//! session reply's legacy `models` — so codeg builds the model and mode
//! selectors itself ([`selectors`]), and folds the options Hermes sends later
//! ([`fold_hermes_config_options`]) into them.

use super::{
    AcpDialect, BoxFuture, DialectHost, HandshakeFlag, InitInfo, SelectorFlag, SelectorSource,
    SetterOutcome, Spawn,
};
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectGroupInfo,
    SessionConfigSelectInfo, SessionConfigSelectOptionInfo,
};
use crate::models::agent::AgentType;
use agent_client_protocol::schema::v1::SessionConfigOption;

pub(crate) mod selectors;

/// Hermes' model selector id — the shared `model` id, like Kiro's.
pub(crate) const HERMES_MODEL_OPTION_ID: &str = "model";

/// Hermes' mode selector id: the id the composer already treats as the
/// session mode.
pub(crate) const HERMES_MODE_OPTION_ID: &str = "mode";

/// Hermes' own edit-mode option (0.22.6 on): the edit-approval policy its
/// legacy modes set, as `ask` / `workspace_session` / `session`.
pub(crate) const HERMES_EDIT_POLICY_OPTION_ID: &str = "edit_approval_policy";

/// Each Hermes edit-approval policy with the legacy mode that sets it (its
/// `acp_adapter/modes.py`): the same three settings under two sets of ids.
const HERMES_EDIT_POLICY_MODES: [(&str, &str); 3] = [
    ("ask", "default"),
    ("workspace_session", "accept_edits"),
    ("session", "dont_ask"),
];

pub struct Hermes;

impl AcpDialect for Hermes {
    /// Align `~/.hermes/.env`'s base-URL var with `config.yaml`'s
    /// `model.base_url` so Hermes' auxiliary tasks (title generation,
    /// compression, …) resolve the same endpoint as the main conversation.
    /// Best-effort; never blocks launch. Only for the built-in Hermes: the file
    /// is the built-in's own, which a custom agent's launch does not get to
    /// rewrite.
    fn before_spawn<'a>(&'a self, spawn: &'a Spawn<'a>) -> Option<BoxFuture<'a, ()>> {
        if spawn.agent.is_custom() {
            return None;
        }
        Some(Box::pin(async move {
            crate::commands::acp::reconcile_hermes_runtime_env(spawn.runtime_env);
        }))
    }

    /// Hermes reads its MCP servers from `~/.hermes/config.yaml`
    /// (`mcp_servers`, registered as `mcp-<name>` toolsets), which codeg's MCP
    /// page manages.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    /// Hermes' model list rides `session/load`'s top-level `models`, which the
    /// typed response drops, so its loads go out untyped.
    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        flag == SelectorFlag::CapturesLoadModels
    }

    /// The model and mode selectors codeg builds, once the answer lists its
    /// models. With none listed the standard path, legacy mode selector
    /// included.
    fn establish_selectors<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        source: SelectorSource<'a>,
    ) -> Option<BoxFuture<'a, ()>> {
        let model = selectors::synthesize_hermes_model_option(source.models)?;
        Some(Box::pin(selectors::establish_hermes_selectors(
            host, source, model,
        )))
    }

    /// The model and mode on the channels every Hermes takes them on; any other
    /// option the standard way.
    fn set_config_option<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(selectors::set_hermes_config_option(
            host, session_id, config_id, value_id,
        )))
    }

    /// The options Hermes sends once the session is set up are folded against
    /// the selectors on screen, under the lock that replaces them, so a pick
    /// landing in between is not undone ([`fold_hermes_config_options`]).
    fn shape_config_options(
        &self,
        state: &mut SessionState,
        _visible: &[SessionConfigOption],
        options: Vec<SessionConfigOptionInfo>,
        update: bool,
    ) -> Option<Vec<SessionConfigOptionInfo>> {
        if !update {
            return None;
        }
        let shown = state.config_options.as_deref()?;
        Some(fold_hermes_config_options(shown, options))
    }

    /// The mode selector codeg builds from Hermes' legacy modes.
    fn mode_option_id(&self) -> Option<&'static str> {
        Some(HERMES_MODE_OPTION_ID)
    }
}

/// The provider part of a Hermes model id (`provider:model`): `custom:<name>`
/// for a named endpoint, else the first segment. `None` when there is none.
pub(crate) fn hermes_choice_provider(id: &str) -> Option<&str> {
    let (first, rest) = id.split_once(':')?;
    if first.is_empty() || rest.is_empty() {
        return None;
    }
    if first == "custom" {
        // `custom:<name>:<model>`; a bare `custom:<model>` is the unnamed one.
        if let Some((name, model)) = rest.split_once(':') {
            if !name.is_empty() && !model.is_empty() {
                return Some(&id[..first.len() + 1 + name.len()]);
            }
        }
    }
    Some(first)
}

fn hermes_mode_for_edit_policy(policy: &str) -> Option<&'static str> {
    HERMES_EDIT_POLICY_MODES
        .iter()
        .find(|(known, _)| *known == policy)
        .map(|(_, mode)| *mode)
}

/// Fold the options Hermes sends after the session is set up into the
/// selectors codeg shows for it.
///
/// From 0.22.6 Hermes sends `configOptions` of its own — `edit_approval_policy`
/// (its legacy modes under other ids), `model` (its legacy model list without
/// the provider notes) and `reasoning_effort` — and sends the whole list again
/// after every model or mode switch, in a `config_option_update` and in its
/// answer to `session/set_config_option`. Taken as they come, they would
/// replace codeg's grouped model selector with a flat list and its mode
/// selector with a second control for the same policy. So Hermes' `model`
/// keeps the groups and names `shown` has for it
/// ([`regroup_hermes_model_option`]), its edit policy moves codeg's `mode`
/// selector when `shown` has one, and every other option is Hermes' own. A
/// list without a `model` (0.22.2's empty answer) leaves the one `shown` has.
pub(crate) fn fold_hermes_config_options(
    shown: &[SessionConfigOptionInfo],
    native: Vec<SessionConfigOptionInfo>,
) -> Vec<SessionConfigOptionInfo> {
    let shown_model = shown.iter().find(|o| o.id == HERMES_MODEL_OPTION_ID);
    let mut mode = shown
        .iter()
        .find(|o| o.id == HERMES_MODE_OPTION_ID)
        .cloned();
    let mut model = None;
    let mut rest = Vec::with_capacity(native.len());
    for option in native {
        if option.id == HERMES_MODEL_OPTION_ID {
            model = Some(match shown_model {
                Some(shown) => regroup_hermes_model_option(shown, option),
                None => option,
            });
        } else if option.id == HERMES_EDIT_POLICY_OPTION_ID && mode.is_some() {
            let (SessionConfigKindInfo::Select(policy), Some(SessionConfigKindInfo::Select(sel))) =
                (&option.kind, mode.as_mut().map(|m| &mut m.kind))
            else {
                continue;
            };
            if let Some(mode_id) = hermes_mode_for_edit_policy(&policy.current_value)
                .filter(|id| sel.options.iter().any(|o| o.value == *id))
            {
                sel.current_value = mode_id.to_string();
            }
        } else {
            rest.push(option);
        }
    }
    model
        .or_else(|| shown_model.cloned())
        .into_iter()
        .chain(mode)
        .chain(rest)
        .collect()
}

/// Hermes' own `model` option in the shape of `shown`, the model selector
/// codeg shows: Hermes' rows and current value, each row with the name and
/// notes `shown` gives it, under the provider group it sits in there. A row
/// `shown` lacks (the model a `/model <name>` switched to, say) joins the group
/// of its provider, or a group of its own named after it; the list stays flat
/// when `shown` is, or when a row names no provider.
fn regroup_hermes_model_option(
    shown: &SessionConfigOptionInfo,
    native: SessionConfigOptionInfo,
) -> SessionConfigOptionInfo {
    let (SessionConfigKindInfo::Select(shown_sel), SessionConfigKindInfo::Select(native_sel)) =
        (&shown.kind, &native.kind)
    else {
        return native;
    };
    let mut flat = shown_sel.groups.is_empty();
    let mut options = Vec::with_capacity(native_sel.options.len());
    let mut groups: Vec<SessionConfigSelectGroupInfo> = Vec::new();
    for row in &native_sel.options {
        let in_group = |pick: &dyn Fn(&SessionConfigSelectOptionInfo) -> bool| {
            shown_sel.groups.iter().find(|g| g.options.iter().any(pick))
        };
        let (row, group) = match shown_sel.options.iter().find(|o| o.value == row.value) {
            Some(known) => (
                known.clone(),
                in_group(&|o| o.value == row.value).map(|g| (g.group.clone(), g.name.clone())),
            ),
            None => {
                let provider = hermes_choice_provider(&row.value);
                let mut row = row.clone();
                // Hermes names a row off the session's provider `<label> ·
                // <model>`, and one it does not list `<provider> · <model>`.
                let group = match provider.and_then(|provider| {
                    in_group(&|o| hermes_choice_provider(&o.value) == Some(provider))
                }) {
                    Some(group) => {
                        for prefix in [group.name.as_str()].into_iter().chain(provider) {
                            if let Some(model) = row.name.strip_prefix(&format!("{prefix} · ")) {
                                row.name = model.to_string();
                                break;
                            }
                        }
                        Some((group.group.clone(), group.name.clone()))
                    }
                    None => provider.map(|provider| match row.name.split_once(" · ") {
                        Some((label, model)) if !label.is_empty() && !model.is_empty() => {
                            let label = label.to_string();
                            row.name = model.to_string();
                            (label.clone(), label)
                        }
                        _ => (provider.to_string(), provider.to_string()),
                    }),
                };
                (row, group)
            }
        };
        match group {
            Some((key, name)) => match groups.iter_mut().find(|g| g.group == key) {
                Some(group) => group.options.push(row.clone()),
                None => groups.push(SessionConfigSelectGroupInfo {
                    group: key,
                    name,
                    options: vec![row.clone()],
                }),
            },
            None => flat = true,
        }
        options.push(row);
    }
    if flat {
        groups.clear();
    }
    SessionConfigOptionInfo {
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: native_sel.current_value.clone(),
            options,
            groups,
        }),
        ..shown.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;
    use crate::acp::dialect::dialect_for;

    fn select(id: &str, current: &str, values: &[&str]) -> SessionConfigOptionInfo {
        SessionConfigOptionInfo {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            category: None,
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: current.to_string(),
                options: values
                    .iter()
                    .map(|v| SessionConfigSelectOptionInfo {
                        value: v.to_string(),
                        name: v.to_string(),
                        description: None,
                        reasoning_efforts: None,
                    })
                    .collect(),
                groups: Vec::new(),
            }),
            recommended_value: None,
        }
    }

    #[test]
    fn hermes_is_the_dialect_of_the_built_in() {
        assert_eq!(
            dialect_for(AgentType::Hermes).name(),
            std::any::type_name::<Hermes>()
        );
    }

    #[test]
    fn hermes_reads_its_own_mcp_config_and_nothing_else() {
        let flag = |f| Hermes.handshake_flag(f, AgentType::Hermes, None);
        assert!(flag(HandshakeFlag::ReadsOwnMcpConfig));
        assert!(!flag(HandshakeFlag::NoWireMcp));
        assert!(!flag(HandshakeFlag::EagerCodegMcp));
        assert!(crate::acp::connection::agent_reads_own_mcp_config(
            AgentType::Hermes
        ));
    }

    #[test]
    fn hermes_captures_its_load_models_only() {
        assert!(Hermes.selector_flag(SelectorFlag::CapturesLoadModels));
        assert!(!Hermes.selector_flag(SelectorFlag::ReadsSessionMeta));
        assert!(!Hermes.selector_flag(SelectorFlag::ModeAlsoViaSetMode));
    }

    #[test]
    fn hermes_mode_switch_moves_the_synthesized_mode_selector() {
        assert_eq!(Hermes.mode_option_id(), Some(HERMES_MODE_OPTION_ID));
    }

    /// Only the built-in aligns the `.env`; the future is built, never awaited
    /// here (it would touch the real `~/.hermes`).
    #[test]
    fn hermes_before_spawn_runs_for_the_built_in_only() {
        let env = BTreeMap::new();
        let spawn = |agent| Spawn {
            agent,
            family: AgentType::Hermes,
            knob_env: &env,
            runtime_env: &env,
            cwd: Path::new("/nonexistent"),
            session_id: None,
        };
        let built_in = spawn(AgentType::Hermes);
        assert!(Hermes.before_spawn(&built_in).is_some());
        let custom = spawn(AgentType::Custom("my-hermes"));
        assert!(Hermes.before_spawn(&custom).is_none());
    }

    #[test]
    fn hermes_shapes_only_an_update_against_selectors_on_screen() {
        let mut state = SessionState::new(
            "conn-hermes".to_string(),
            AgentType::Hermes,
            None,
            "win".to_string(),
            None,
        );
        let native = vec![
            select(HERMES_EDIT_POLICY_OPTION_ID, "session", &["ask", "session"]),
            select("reasoning_effort", "high", &["low", "high"]),
        ];
        // Nothing on screen yet: nothing to fold against.
        assert!(Hermes
            .shape_config_options(&mut state, &[], native.clone(), true)
            .is_none());
        state.config_options = Some(vec![
            select(HERMES_MODEL_OPTION_ID, "a:m1", &["a:m1", "a:m2"]),
            select(HERMES_MODE_OPTION_ID, "default", &["default", "dont_ask"]),
        ]);
        // An establishment's list is the agent's own.
        assert!(Hermes
            .shape_config_options(&mut state, &[], native.clone(), false)
            .is_none());
        // An update keeps codeg's model selector, moves its mode selector to
        // the edit policy, and keeps Hermes' other options.
        let shaped = Hermes
            .shape_config_options(&mut state, &[], native, true)
            .expect("an update is folded");
        let ids: Vec<&str> = shaped.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            [HERMES_MODEL_OPTION_ID, HERMES_MODE_OPTION_ID, "reasoning_effort"]
        );
        let SessionConfigKindInfo::Select(mode) = &shaped[1].kind else {
            panic!("mode is a select");
        };
        assert_eq!(mode.current_value, "dont_ask");
    }
}
