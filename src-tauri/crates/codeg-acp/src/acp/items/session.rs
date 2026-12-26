//! Session state: what the connection says about the session, as patches.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentEvent, ConfigChoice, ConfigOption, ContextUsage, OptionApply, OptionCategory, OptionKind,
    RemoteControl, RetryStatus, SessionPatch, SlashCommand, ValueSource,
};

use crate::acp::session_state::mode_option_value;
use crate::acp::types::{
    AcpEvent, ConnectionStatus, SessionConfigKindInfo, SessionConfigOptionInfo,
    SessionConfigSelectInfo, SessionConfigSelectOptionInfo, SessionModeStateInfo,
};

use super::{patch, some_text, ItemMapper};

/// The option the mapper makes of an agent's session modes when it has no
/// config options. Setting it is `session/set_mode`, not
/// `session/set_config_option`.
pub const MODE_OPTION_ID: &str = "mode";

/// What the patches so far say, where a later event depends on it.
#[derive(Default)]
pub(super) struct SessionFacts {
    modes: Option<SessionModeStateInfo>,
    options: Vec<SessionConfigOptionInfo>,
    /// The options as last sent.
    shown: Vec<ConfigOption>,
    retrying: bool,
    suggesting: bool,
    remote: bool,
}

impl ItemMapper {
    pub(super) fn session_event(&mut self, event: &AcpEvent, out: &mut Vec<AgentEvent>) {
        match event {
            AcpEvent::SessionModes { modes } => {
                self.facts.modes = Some(modes.clone());
                self.show_options(out);
            }
            AcpEvent::ModeChanged { mode_id } => {
                if let Some(modes) = self.facts.modes.as_mut() {
                    modes.current_mode_id.clone_from(mode_id);
                }
                // An agent can answer `session/set_mode` without a new list.
                point_mode_options_at(&mut self.facts.options, mode_id);
                self.show_options(out);
            }
            AcpEvent::SessionConfigOptions { config_options } => {
                if let Some(modes) = self.facts.modes.as_mut() {
                    if let Some(mode_id) = mode_option_value(config_options, modes) {
                        modes.current_mode_id = mode_id;
                    }
                }
                self.facts.options.clone_from(config_options);
                self.show_options(out);
            }
            AcpEvent::NativeSessionTitle { title } => patch(
                SessionPatch {
                    title: Some(title.clone()),
                    ..Default::default()
                },
                out,
            ),
            AcpEvent::AvailableCommands { commands } => {
                let commands = commands
                    .iter()
                    .map(|command| SlashCommand {
                        name: command.name.clone(),
                        description: some_text(&command.description),
                        input_hint: command.input_hint.as_deref().and_then(some_text),
                    })
                    .collect();
                patch(
                    SessionPatch {
                        commands: Some(commands),
                        ..Default::default()
                    },
                    out,
                );
            }
            AcpEvent::UsageUpdate { used, size } => patch(
                SessionPatch {
                    context_usage: Some(ContextUsage {
                        used: *used,
                        size: *size,
                    }),
                    ..Default::default()
                },
                out,
            ),
            AcpEvent::PromptSuggestion { text } => {
                let text = text.as_deref().and_then(some_text);
                self.facts.suggesting = text.is_some();
                patch(
                    SessionPatch {
                        prompt_suggestion: Some(text),
                        ..Default::default()
                    },
                    out,
                );
            }
            AcpEvent::RemoteControl { remote_control } => {
                self.facts.remote = remote_control.is_some();
                let remote_control = remote_control.as_ref().map(|remote| RemoteControl {
                    session_url: remote.session_url.clone(),
                    at_startup: remote.at_startup,
                });
                patch(
                    SessionPatch {
                        remote_control: Some(remote_control),
                        ..Default::default()
                    },
                    out,
                );
            }
            AcpEvent::SessionConfigStale { stale, .. } => patch(
                SessionPatch {
                    config_stale: Some(*stale),
                    ..Default::default()
                },
                out,
            ),
            _ => {}
        }
    }

    /// The connection is on another session (`first`: its first one). What
    /// belonged to the one before goes with it.
    pub(super) fn session_changed(&mut self, first: bool, out: &mut Vec<AgentEvent>) {
        let suggesting = std::mem::take(&mut self.facts.suggesting);
        let remote = std::mem::take(&mut self.facts.remote);
        patch(
            SessionPatch {
                session_id: Some(self.session.clone()),
                prompt_suggestion: (!first && suggesting).then_some(None),
                remote_control: (!first && remote).then_some(None),
                ..Default::default()
            },
            out,
        );
    }

    /// The process that said all this is gone.
    pub(super) fn leave_facts(&mut self, out: &mut Vec<AgentEvent>) {
        let suggesting = std::mem::take(&mut self.facts.suggesting);
        let remote = std::mem::take(&mut self.facts.remote);
        // The options stay on screen until the next process says its own.
        self.facts.modes = None;
        self.facts.options.clear();
        if suggesting || remote {
            patch(
                SessionPatch {
                    prompt_suggestion: suggesting.then_some(None),
                    remote_control: remote.then_some(None),
                    ..Default::default()
                },
                out,
            );
        }
    }

    pub(super) fn status_changed(&mut self, status: &ConnectionStatus, out: &mut Vec<AgentEvent>) {
        match status {
            // The next prompt is written; the prediction of it is done.
            ConnectionStatus::Prompting if std::mem::take(&mut self.facts.suggesting) => patch(
                SessionPatch {
                    prompt_suggestion: Some(None),
                    ..Default::default()
                },
                out,
            ),
            ConnectionStatus::Disconnected | ConnectionStatus::Error
                if std::mem::take(&mut self.facts.remote) =>
            {
                patch(
                    SessionPatch {
                        remote_control: Some(None),
                        ..Default::default()
                    },
                    out,
                );
            }
            _ => {}
        }
    }

    pub(super) fn set_retry(
        &mut self,
        message: &str,
        attempt: Option<u32>,
        max_attempts: Option<u32>,
        next_at: Option<DateTime<Utc>>,
        out: &mut Vec<AgentEvent>,
    ) {
        self.facts.retrying = true;
        patch(
            SessionPatch {
                retry: Some(Some(RetryStatus {
                    attempt,
                    max_attempts,
                    next_at,
                    message: some_text(message),
                    limit: None,
                })),
                ..Default::default()
            },
            out,
        );
    }

    /// The agent goes on, or the turn is over: nothing is being retried.
    pub(super) fn clear_retry(&mut self, out: &mut Vec<AgentEvent>) {
        if std::mem::take(&mut self.facts.retrying) {
            patch(
                SessionPatch {
                    retry: Some(None),
                    ..Default::default()
                },
                out,
            );
        }
    }

    pub(super) fn show_options(&mut self, out: &mut Vec<AgentEvent>) {
        let options = if self.facts.options.is_empty() {
            self.facts
                .modes
                .as_ref()
                .and_then(mode_option)
                .into_iter()
                .collect()
        } else {
            config_options(&self.facts.options)
        };
        if options != self.facts.shown {
            self.facts.shown.clone_from(&options);
            patch(
                SessionPatch {
                    options: Some(options),
                    ..Default::default()
                },
                out,
            );
        }
    }
}

/// The session modes as an option, for an agent without config options.
fn mode_option(modes: &SessionModeStateInfo) -> Option<ConfigOption> {
    if modes.available_modes.is_empty() {
        return None;
    }
    let choices = modes
        .available_modes
        .iter()
        .map(|mode| ConfigChoice {
            value: mode.id.clone(),
            name: mode.name.clone(),
            description: mode.description.clone(),
            model_id: None,
            context_window: None,
        })
        .collect();
    Some(ConfigOption {
        id: MODE_OPTION_ID.to_owned(),
        name: "Mode".to_owned(),
        description: None,
        category: OptionCategory::Mode,
        kind: OptionKind::Select {
            value: some_text(&modes.current_mode_id),
            choices,
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Reported,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    })
}

/// An agent's options as the contract has them.
pub(crate) fn config_options(options: &[SessionConfigOptionInfo]) -> Vec<ConfigOption> {
    // The model choices say which effort levels they take.
    let model_levels: BTreeMap<String, Vec<String>> = options
        .iter()
        .filter(|option| option_category(option) == OptionCategory::Model)
        .filter_map(|option| match &option.kind {
            SessionConfigKindInfo::Select(select) => Some(select),
            SessionConfigKindInfo::Boolean(_) => None,
        })
        .flat_map(rows)
        .filter_map(|row| {
            let efforts = row.reasoning_efforts.as_ref()?;
            Some((row.value.clone(), efforts.values.clone()))
        })
        .collect();
    options
        .iter()
        .map(|option| {
            let category = option_category(option);
            ConfigOption {
                id: option.id.clone(),
                name: option.name.clone(),
                description: option.description.clone(),
                category,
                kind: match &option.kind {
                    SessionConfigKindInfo::Select(select) => OptionKind::Select {
                        value: some_text(&select.current_value),
                        choices: rows(select)
                            .map(|row| ConfigChoice {
                                value: row.value.clone(),
                                name: row.name.clone(),
                                description: row.description.clone(),
                                model_id: None,
                                context_window: None,
                            })
                            .collect(),
                    },
                    SessionConfigKindInfo::Boolean(toggle) => OptionKind::Boolean {
                        value: toggle.current_value,
                    },
                },
                apply: OptionApply::Live,
                recommended: option.recommended_value.clone(),
                pending: None,
                value_source: ValueSource::Reported,
                disabled_reason: None,
                model_levels: if category == OptionCategory::ThoughtLevel {
                    model_levels.clone()
                } else {
                    BTreeMap::new()
                },
            }
        })
        .collect()
}

/// A select's choices: its flat ones, then each group's (the contract has no
/// groups).
fn rows(select: &SessionConfigSelectInfo) -> impl Iterator<Item = &SessionConfigSelectOptionInfo> {
    select
        .options
        .iter()
        .chain(select.groups.iter().flat_map(|group| group.options.iter()))
}

fn option_category(option: &SessionConfigOptionInfo) -> OptionCategory {
    match option.category.as_deref() {
        Some("mode") => OptionCategory::Mode,
        Some("model") => OptionCategory::Model,
        Some("thought_level") => OptionCategory::ThoughtLevel,
        Some("model_config") => OptionCategory::ModelConfig,
        Some("speed") => OptionCategory::Speed,
        _ if option.id == MODE_OPTION_ID => OptionCategory::Mode,
        _ => OptionCategory::Other,
    }
}

/// Every mode selector that lists `mode_id` shows it (the rule of
/// `SessionState`). One that doesn't list it is something else under the same
/// category, Grok's effort levels for one.
fn point_mode_options_at(options: &mut [SessionConfigOptionInfo], mode_id: &str) {
    for option in options {
        let is_mode = option.category.as_deref() == Some("mode") || option.id == MODE_OPTION_ID;
        let SessionConfigKindInfo::Select(select) = &mut option.kind else {
            continue;
        };
        if is_mode && rows(select).any(|row| row.value == mode_id) {
            select.current_value = mode_id.to_owned();
        }
    }
}
