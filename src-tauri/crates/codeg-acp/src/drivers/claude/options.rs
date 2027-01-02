//! claude driver: `options` (task D8).
//!
//! The session's option catalog (DESIGN §2.5, §3.3, §7, §16.2) and its
//! setters:
//!
//! - **mode**: the CLI's own permission modes by their native names
//!   (`default`, `acceptEdits`, `plan`, `auto` where the model has it,
//!   `bypassPermissions` where the launch allows it, `dontAsk` only while it
//!   is the mode). Set with `set_permission_mode`; followed from
//!   `system/init`, `system/status` and plan approvals.
//! - **model**: the `initialize` model list (aliases, each with its
//!   resolved model). Set with `set_model`; followed from `system/init`,
//!   `model_refusal_fallback` (session scope) and `model_restriction`. A
//!   choice's context window is what a `result` said of its resolved model
//!   (`modelUsage`), else [`model_capacity`]'s.
//! - **effort**: the current model's effort levels (`model_levels` has every
//!   model's). Set with `apply_flag_settings{effortLevel}`.
//! - **fast**, **ultracode**, **agent**: as claude-agent-acp offered them,
//!   ids and values included (saved picks have them). Fast mode while the
//!   model has it, followed from `initialize`, `system/init` and `result`;
//!   ultracode while the model has the `xhigh` level and workflows can run
//!   (`get_settings`); the main-thread agent while the user has one of their
//!   own. All three are set with `apply_flag_settings`.
//!
//! What a session is opened with is set in-band right after `initialize`
//! ([`Options::apply_initial`]): only its model list tells what a saved pick
//! is called now.
//!
//! Slash commands are not an option: they go out as the `session.patch`
//! command list, without the ones that do nothing here (`HIDDEN_COMMANDS`).
//! The predicted next prompt ([`super::suggestions`]) and the Remote Control
//! state ([`super::remote_control`]) go out through here too, as every
//! message passes [`Options::observe`].
//!
//! Output styles are left out: the CLI lists them, but no control request
//! to switch one is known.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_protocol::agent::{
    AgentEvent, ConfigChoice, ConfigOption, Failure, FailureClass, InitialOption,
    InitialOptionOutcome, InitialOptionResult, OptionApply, OptionCategory, OptionKind,
    OptionValue, RemoteControl, ResolvedLaunch, SessionPatch, SetterOutcome, SlashCommand,
    ValueSource,
};
use serde_json::{json, Map, Value};

use super::control::{
    check_version, ControlChannel, ControlError, InitializeRequest, InitializeResponse, NoHandler,
};
use super::launch::{ClaudeLaunch, LaunchFiles};
use super::lock;
use super::mcp_command::{MCP_COMMAND, MCP_DESCRIPTION, MCP_HINT};
use super::plugin_command::{PLUGIN_COMMAND, PLUGIN_DESCRIPTION, PLUGIN_HINT};
use super::status_command::{STATUS_COMMAND, STATUS_DESCRIPTION};
use super::notices::{fast_mode_turned_off, fast_mode_unavailable, Announcement};
use super::requests::PlanModes;
use super::suggestions::Suggestions;
use super::transport::{
    ClaudeSpawner, FrameRouter, MessageKind, Outbox, ProcessExit, StdoutFrame, StreamMessage,
    SystemMessage, Transport,
};
use super::{ClaudeSession, MODE_OPTION_ID};
use crate::acp::model_capacity;
use crate::driver::{DriverContext, DriverError, Fence};

pub const MODEL_OPTION_ID: &str = "model";
pub const EFFORT_OPTION_ID: &str = "effort";
pub const FAST_OPTION_ID: &str = "fast";
pub const ULTRACODE_OPTION_ID: &str = "ultracode";
pub const AGENT_OPTION_ID: &str = "agent";

/// The choices of the options that are on or off.
const ON: &str = "on";
const OFF: &str = "off";

/// The effort level only the models that can run ultracode have.
const ULTRACODE_LEVEL: &str = "xhigh";

/// How the CLI names an MCP server's prompt (`db:query (MCP)`), and how it is
/// listed and typed here (`/mcp:db:query`).
pub const MCP_PROMPT_SUFFIX: &str = " (MCP)";
pub const MCP_PROMPT_PREFIX: &str = "mcp:";

/// How long the CLI may take to say what its settings are.
pub(super) const SETTINGS_TIMEOUT: Duration = Duration::from_secs(5);

/// Claude Code's own subagents, which are no persona for a session.
const BUILT_IN_AGENTS: &[&str] = &[
    DEFAULT_CHOICE,
    "claude",
    "claude-code-guide",
    "Explore",
    "general-purpose",
    "Plan",
    "statusline-setup",
    "web-fetch",
];

/// Commands of the CLI (`builtin` rows) that are not listed: `clear`, which
/// would start another session ([`super::turn::prompt`] refuses it), `mcp`,
/// which Codeg runs itself ([`super::mcp_command`]), and those that only
/// work in a terminal or for a host Codeg is not. The user's own command of
/// such a name is listed.
const HIDDEN_COMMANDS: &[&str] = &[
    "clear",
    MCP_COMMAND,
    "agents",
    "workflow-launch-exec",
    "heapdump",
    "extra-usage",
    "design-consent",
    "design-revoke",
    "auto-mode-setup",
    "fast",
    "color",
    "doctor",
    "focus",
    "reload-plugins",
];

/// The commands Codeg runs itself unless the CLI offers one of the name: what
/// the list says of each, and what may follow it.
const OWN_COMMANDS: &[(&str, &str, Option<&str>)] = &[
    (MCP_COMMAND, MCP_DESCRIPTION, Some(MCP_HINT)),
    (PLUGIN_COMMAND, PLUGIN_DESCRIPTION, Some(PLUGIN_HINT)),
    (STATUS_COMMAND, STATUS_DESCRIPTION, None),
];

/// The model, effort and agent choice that leaves it to the CLI.
pub const DEFAULT_CHOICE: &str = "default";

/// The command Codeg runs itself ([`super::remote_control`]) unless the
/// CLI offers one of that name.
pub const REMOTE_CONTROL_COMMAND: &str = "remote-control";

/// The launch flags that let a session switch to `bypassPermissions`.
const BYPASS_FLAGS: &[&str] = &[
    "--allow-dangerously-skip-permissions",
    "--dangerously-skip-permissions",
];

/// The suffix of a model id asking for the 1M-token context window.
const LONG_CONTEXT_SUFFIX: &str = "[1m]";

/// The CLI's permission modes, in the order the picker lists them: every one
/// `--permission-mode` takes (the Agent SDK's `PermissionMode`).
pub(super) const MODES: &[(&str, &str, &str)] = &[
    (
        "default",
        "Default",
        "Ask before editing files or running commands",
    ),
    ("acceptEdits", "Accept edits", "Edit files without asking"),
    ("plan", "Plan", "Plan first; change nothing"),
    ("auto", "Auto", "Claude decides what needs asking"),
    (
        "dontAsk",
        "Don't ask",
        "Deny anything not already allowed",
    ),
    (
        "bypassPermissions",
        "Bypass permissions",
        "Run everything without asking",
    ),
];

/// The mode the CLI calls `mode`, by its name in [`MODES`]: `manual` is what
/// newer versions call `default`, and they may report either. The Agent SDK
/// reads it so too.
pub(super) fn mode_name(mode: &str) -> &str {
    match mode {
        "manual" => "default",
        mode => mode,
    }
}

/// One model of the `initialize` list.
#[derive(Debug, Clone, PartialEq)]
struct Model {
    value: String,
    resolved: Option<String>,
    name: String,
    description: Option<String>,
    efforts: Vec<String>,
    auto_mode: bool,
    fast_mode: bool,
}

impl Model {
    fn read(entry: &Value) -> Option<Self> {
        let text = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        let value = text("value")?;
        let efforts = if entry.get("supportsEffort").and_then(Value::as_bool) == Some(false) {
            Vec::new()
        } else {
            entry
                .get("supportedEffortLevels")
                .and_then(Value::as_array)
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            name: text("displayName").unwrap_or_else(|| value.clone()),
            resolved: text("resolvedModel"),
            description: text("description"),
            efforts,
            auto_mode: entry.get("supportsAutoMode").and_then(Value::as_bool) == Some(true),
            fast_mode: entry.get("supportsFastMode").and_then(Value::as_bool) == Some(true),
            value,
        })
    }

    /// A model the list doesn't have, as the CLI named it.
    fn unlisted(id: &str) -> Self {
        Self {
            value: id.to_string(),
            resolved: Some(id.to_string()),
            name: id.to_string(),
            description: None,
            efforts: Vec::new(),
            auto_mode: false,
            fast_mode: false,
        }
    }
}

/// One option's current value and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Current {
    value: Option<String>,
    source: ValueSource,
}

impl Current {
    fn new(value: Option<String>, source: ValueSource) -> Self {
        Self { value, source }
    }

    fn is(&self, value: &str) -> bool {
        self.value.as_deref() == Some(value)
    }

    /// The CLI says the value is `value`: confirmed when it is the one
    /// Codeg sent.
    fn reported(&mut self, value: String) {
        self.source = if self.source == ValueSource::Dispatched
            && self.value.as_deref() == Some(value.as_str())
        {
            ValueSource::Applied
        } else {
            ValueSource::Reported
        };
        self.value = Some(value);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Command {
    name: String,
    description: Option<String>,
    input_hint: Option<String>,
    /// One of the CLI's own, not the user's or a plugin's.
    builtin: bool,
}

impl Command {
    fn read(entry: &Value) -> Option<Self> {
        if let Some(name) = entry.as_str() {
            return Some(Self {
                name: name.trim_start_matches('/').to_string(),
                ..Self::default()
            });
        }
        let text = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            name: text("name")?.trim_start_matches('/').to_string(),
            description: text("description"),
            input_hint: text("argumentHint"),
            builtin: entry.get("builtin").and_then(Value::as_bool) == Some(true),
        })
    }
}

/// One subagent of the `initialize` list.
#[derive(Debug, Clone, PartialEq)]
struct Persona {
    name: String,
    description: Option<String>,
}

impl Persona {
    fn read(entry: &Value) -> Option<Self> {
        let text = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        let name = text("name").filter(|name| !BUILT_IN_AGENTS.contains(name))?;
        Some(Self {
            name: name.to_string(),
            description: text("description").map(str::to_string),
        })
    }
}

#[derive(Debug, Default)]
struct OptionState {
    models: Vec<Model>,
    /// The model the CLI runs that its list doesn't have.
    unlisted: Option<Model>,
    /// The context windows the CLI reported, by model id.
    windows: BTreeMap<String, u64>,
    model: Current,
    mode: Current,
    effort: Current,
    fast: Current,
    /// Why Fast mode is off, when the CLI says so.
    fast_unavailable: Option<String>,
    /// What the turn's `system/init` said of Fast mode.
    turn_fast: Option<String>,
    ultracode: Current,
    /// Workflows, which ultracode runs on, are turned off here.
    workflows_off: bool,
    agents: Vec<Persona>,
    agent: Current,
    /// The mode the session was in when it entered `plan`.
    plan_entered_from: Option<String>,
    bypass_allowed: bool,
    /// The CLI's commands (`initialize`, `commands_changed`).
    commands: Vec<Command>,
    /// The commands the current turn reports (`system/init`), by name.
    turn_commands: Option<Vec<String>>,
    /// What only a terminal runs (`system/init` `terminal_slash_commands`).
    hidden_commands: Vec<String>,
    remote_control_available: bool,
    remote_control: Option<RemoteControl>,
    published_options: Option<Vec<ConfigOption>>,
    published_commands: Option<Vec<SlashCommand>>,
}

impl Default for Current {
    fn default() -> Self {
        Self::new(None, ValueSource::Unknown)
    }
}

/// The session's options, as the CLI reports them.
pub struct Options {
    fence: Fence,
    ctx: DriverContext,
    state: Mutex<OptionState>,
    suggestions: Suggestions,
}

/// The value of `flag` in `args` (`--flag value` or `--flag=value`).
fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    args.iter().enumerate().find_map(|(index, arg)| {
        if arg == flag {
            args.get(index + 1).cloned()
        } else {
            arg.strip_prefix(&prefix).map(str::to_string)
        }
    })
}

impl Options {
    pub fn new(fence: Fence, ctx: DriverContext, launch: &ClaudeLaunch) -> Self {
        let args = &launch.spec.args;
        let mode = flag_value(args, "--permission-mode").map(|mode| mode_name(&mode).to_string());
        let state = OptionState {
            bypass_allowed: args.iter().any(|arg| BYPASS_FLAGS.contains(&arg.as_str()))
                || mode.as_deref() == Some("bypassPermissions"),
            model: match flag_value(args, "--model") {
                Some(model) => Current::new(Some(model), ValueSource::Applied),
                None => Current::new(Some(DEFAULT_CHOICE.to_string()), ValueSource::Default),
            },
            mode: match mode {
                Some(mode) => Current::new(Some(mode), ValueSource::Dispatched),
                None => Current::new(Some("default".to_string()), ValueSource::Default),
            },
            effort: Current::new(Some(DEFAULT_CHOICE.to_string()), ValueSource::Default),
            ..OptionState::default()
        };
        Self {
            fence,
            ctx,
            state: Mutex::new(state),
            suggestions: Suggestions::new(),
        }
    }

    /// Read the `initialize` answer: models, commands, the mode.
    pub fn on_initialize(&self, response: &InitializeResponse) {
        let patch = {
            let mut state = lock(&self.state);
            state.read_initialize(response);
            state.changes()
        };
        self.publish(patch);
    }

    /// Follow one stream message (every message, in stdout order). What the
    /// user has to be told of it comes back.
    pub fn observe(&self, message: &StreamMessage) -> Option<Announcement> {
        let suggestion = self.suggestions.observe(message);
        let (mut patch, announcement) = {
            let mut state = lock(&self.state);
            let remote_control = state.remote_control.clone();
            let announcement = state.observe(message);
            let mut patch = state.changes();
            if state.remote_control != remote_control {
                patch.get_or_insert_with(SessionPatch::default).remote_control =
                    Some(state.remote_control.clone());
            }
            (patch, announcement)
        };
        if let Some(suggestion) = suggestion {
            patch
                .get_or_insert_with(SessionPatch::default)
                .prompt_suggestion = Some(suggestion);
        }
        self.publish(patch);
        announcement
    }

    /// The CLI loaded its plugins again: `answer` lists the commands and the
    /// agents there are now.
    pub(super) fn plugins_reloaded(&self, answer: &Value) {
        let patch = {
            let mut state = lock(&self.state);
            state.commands_changed(answer);
            if let Some(agents) = answer.get("agents").and_then(Value::as_array) {
                state.agents = agents.iter().filter_map(Persona::read).collect();
            }
            state.changes()
        };
        self.publish(patch);
    }

    /// A prompt was sent: the predicted one is gone.
    pub fn prompt_started(&self) {
        if let Some(cleared) = self.suggestions.clear() {
            self.publish(Some(SessionPatch {
                prompt_suggestion: Some(cleared),
                ..SessionPatch::default()
            }));
        }
    }

    /// The options as they are now.
    pub fn catalog(&self) -> Vec<ConfigOption> {
        lock(&self.state).catalog()
    }

    /// The slash commands as they are now.
    pub fn commands(&self) -> Vec<SlashCommand> {
        lock(&self.state).slash_commands()
    }

    /// The model the session runs, by its id, and the name of its mode.
    pub(super) fn model_and_mode(&self) -> (Option<String>, Option<String>) {
        let state = lock(&self.state);
        let model = state
            .current_model()
            .map(|model| model.resolved.as_ref().unwrap_or(&model.value).clone());
        let mode = state.mode.value.as_deref().map(|mode| {
            let known = MODES.iter().find(|(id, _, _)| *id == mode);
            known.map_or(mode, |(_, name, _)| *name).to_string()
        });
        (model, mode)
    }

    /// Whether the session is in the mode that lets everything through.
    pub fn bypasses_permissions(&self) -> bool {
        lock(&self.state).mode.value.as_deref() == Some("bypassPermissions")
    }

    /// The modes a plan approval offers to continue in.
    pub fn plan_modes(&self) -> PlanModes {
        let state = lock(&self.state);
        let mut modes = Vec::new();
        let from = state.plan_entered_from.as_deref();
        if from == Some("bypassPermissions") && state.bypass_allowed {
            modes.push("bypassPermissions".to_string());
        }
        if state.auto_available() {
            modes.push("auto".to_string());
        }
        modes.extend(["acceptEdits".to_string(), "default".to_string()]);
        PlanModes { modes }
    }

    /// Whether the CLI offers a command named `name` that is listed; one of
    /// [`HIDDEN_COMMANDS`] only as the user's own.
    pub fn cli_offers_command(&self, name: &str) -> bool {
        let state = lock(&self.state);
        state
            .commands
            .iter()
            .any(|command| command.name == name && state.lists(&command.name, command.builtin))
    }

    /// Whether the CLI says Remote Control can run here.
    pub fn remote_control_available(&self) -> bool {
        lock(&self.state).remote_control_available
    }

    /// The Remote Control state is `remote_control` now.
    pub(super) fn set_remote_control(&self, remote_control: Option<RemoteControl>) {
        let changed = {
            let mut state = lock(&self.state);
            if state.remote_control == remote_control {
                false
            } else {
                state.remote_control = remote_control.clone();
                true
            }
        };
        if changed {
            self.publish(Some(SessionPatch {
                remote_control: Some(remote_control),
                ..SessionPatch::default()
            }));
        }
    }

    /// The Remote Control state as last published.
    pub fn remote_control(&self) -> Option<RemoteControl> {
        lock(&self.state).remote_control.clone()
    }

    pub(super) fn emit(&self, event: AgentEvent) {
        self.ctx.events.emit(self.fence, event);
    }

    fn publish(&self, patch: Option<SessionPatch>) {
        if let Some(patch) = patch {
            self.emit(AgentEvent::SessionPatch {
                patch: Box::new(patch),
            });
        }
    }

    /// Set the options a session is opened with, once `initialize` has
    /// answered. The mode went with the launch: it is confirmed when the
    /// answer reports it (`reported_mode`). The model goes before the rest:
    /// it decides which there are, and their choices. What the session
    /// already runs with is not sent again, and one the CLI doesn't take is
    /// not executed, rather than failing the open.
    pub(super) async fn apply_initial(
        &self,
        control: &ControlChannel,
        options: &[InitialOption],
        reported_mode: Option<&str>,
    ) -> Vec<InitialOptionResult> {
        let mut confirmed = vec![false; options.len()];
        for pass in [
            MODE_OPTION_ID,
            MODEL_OPTION_ID,
            ULTRACODE_OPTION_ID,
            EFFORT_OPTION_ID,
            FAST_OPTION_ID,
            AGENT_OPTION_ID,
        ] {
            if pass == ULTRACODE_OPTION_ID {
                self.read_settings(control).await;
            }
            for (index, option) in options.iter().enumerate() {
                let OptionValue::String(value) = &option.value else {
                    continue;
                };
                if option.id != pass {
                    continue;
                }
                confirmed[index] = if pass == MODE_OPTION_ID {
                    reported_mode.map(mode_name) == Some(mode_name(value))
                } else {
                    self.apply_one(control, pass, value).await
                };
            }
        }
        options
            .iter()
            .zip(confirmed)
            .map(|(option, confirmed)| InitialOptionResult {
                id: option.id.clone(),
                outcome: if confirmed {
                    InitialOptionOutcome::Confirmed
                } else {
                    InitialOptionOutcome::NotExecuted
                },
            })
            .collect()
    }

    /// Hear from the CLI whether ultracode can run and is on (`get_settings`
    /// answers for the model it runs, so once that is set).
    async fn read_settings(&self, control: &ControlChannel) {
        if !lock(&self.state).model_runs_ultracode() {
            return;
        }
        let answer = control
            .request("get_settings", Map::new(), SETTINGS_TIMEOUT)
            .await;
        let patch = match answer {
            Ok(reply) => {
                let mut state = lock(&self.state);
                state.read_settings(&reply.payload);
                state.changes()
            }
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::claude::options",
                    "[claude] whether ultracode can run is not known: {error}"
                );
                None
            }
        };
        self.publish(patch);
    }

    /// Whether the session runs with `value` for option `id` now.
    async fn apply_one(&self, control: &ControlChannel, id: &str, value: &str) -> bool {
        let current = {
            let state = lock(&self.state);
            match id {
                // Without a model list nothing says what a pick is called.
                MODEL_OPTION_ID if state.models.is_empty() => return false,
                MODEL_OPTION_ID => {
                    state.model.value.as_deref() == Some(state.healed_model(value).as_str())
                }
                _ => state.current(id).is_some_and(|current| current.is(value)),
            }
        };
        if current {
            return true;
        }
        match self
            .set(control, id, OptionValue::String(value.to_string()))
            .await
        {
            Ok(SetterOutcome::Confirmed { .. } | SetterOutcome::Accepted) => true,
            Ok(outcome) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::claude::options",
                    "[claude] the session starts without {id} {value}: {outcome:?}"
                );
                false
            }
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::claude::options",
                    "[claude] the session starts without {id} {value}: {error}"
                );
                false
            }
        }
    }

    /// The options as they are now, but the ones that stand where a new
    /// session starts, for a process that takes this session over (a fork, a
    /// rewind that starts Claude again).
    pub(super) fn current_choices(&self) -> Vec<InitialOption> {
        let state = lock(&self.state);
        state
            .catalog()
            .into_iter()
            .filter_map(|option| {
                let current = state.current(&option.id)?;
                let standing = match option.id.as_str() {
                    MODE_OPTION_ID => false,
                    FAST_OPTION_ID | ULTRACODE_OPTION_ID => current.is(OFF),
                    _ => current.is(DEFAULT_CHOICE),
                };
                let value = current.value.clone().filter(|_| !standing)?;
                Some(InitialOption {
                    id: option.id,
                    value: OptionValue::String(value),
                })
            })
            .collect()
    }

    /// Set option `id` to `value` on the CLI behind `control`.
    pub async fn set(
        &self,
        control: &ControlChannel,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        let OptionValue::String(mut value) = value else {
            return Err(invalid(format!("{id} takes a choice, not a toggle")));
        };
        if id == MODEL_OPTION_ID {
            value = lock(&self.state).healed_model(&value);
        }
        let offered = {
            let state = lock(&self.state);
            state
                .catalog()
                .into_iter()
                .find(|option| option.id == id)
                .map(|option| match option.kind {
                    OptionKind::Select { choices, .. } => {
                        choices.iter().any(|choice| choice.value == value)
                    }
                    OptionKind::Boolean { .. } => false,
                })
        };
        match offered {
            None => return Err(DriverError::Unsupported { op: "set_option" }),
            Some(false) => return Err(invalid(format!("{value} is not a choice of {id}"))),
            Some(true) => {}
        }
        let outcome = match id {
            MODE_OPTION_ID => {
                let reply = control.set_permission_mode(&value).await;
                match reply {
                    Ok(reply) => {
                        let confirmed = reply
                            .payload
                            .get("mode")
                            .and_then(Value::as_str)
                            .map(|mode| mode_name(mode).to_string());
                        let mut state = lock(&self.state);
                        match confirmed {
                            Some(mode) => {
                                state.set_mode(Current::new(
                                    Some(mode.clone()),
                                    ValueSource::Applied,
                                ));
                                SetterOutcome::Confirmed {
                                    current: OptionValue::String(mode),
                                }
                            }
                            None => {
                                state.set_mode(Current::new(
                                    Some(value),
                                    ValueSource::Dispatched,
                                ));
                                SetterOutcome::Accepted
                            }
                        }
                    }
                    Err(error) => return refusal(error),
                }
            }
            MODEL_OPTION_ID => {
                let model = (value != DEFAULT_CHOICE).then_some(value.as_str());
                if let Err(error) = control.set_model(model).await {
                    return refusal(error);
                }
                let effort_dropped = {
                    let mut state = lock(&self.state);
                    let dropped = state.set_model(value, ValueSource::Dispatched);
                    dropped.then(|| state.effort_settings(DEFAULT_CHOICE))
                };
                // The CLI would keep the level, and work with it again on the
                // next model that has it.
                if let Some(settings) = effort_dropped {
                    if let Err(error) = control.apply_flag_settings(settings).await {
                        tracing::warn!(
                            target: "codeg_lib::drivers::claude::options",
                            "[claude] the effort the new model doesn't have stays set: {error}"
                        );
                    }
                }
                SetterOutcome::Accepted
            }
            EFFORT_OPTION_ID => {
                let settings = lock(&self.state).effort_settings(&value);
                if let Err(error) = control.apply_flag_settings(settings).await {
                    return refusal(error);
                }
                lock(&self.state).effort = Current::new(Some(value), ValueSource::Dispatched);
                SetterOutcome::Accepted
            }
            FAST_OPTION_ID => {
                // Off first: that also ends a cooldown.
                let steps: &[bool] = if value == ON {
                    &[false, true]
                } else {
                    &[false]
                };
                for on in steps {
                    if let Err(error) = control
                        .apply_flag_settings(json!({ "fastMode": on }))
                        .await
                    {
                        return refusal(error);
                    }
                }
                let mut state = lock(&self.state);
                state.fast = Current::new(Some(value), ValueSource::Dispatched);
                state.fast_unavailable = None;
                SetterOutcome::Accepted
            }
            ULTRACODE_OPTION_ID => {
                let settings = json!({ "ultracode": value == ON });
                if let Err(error) = control.apply_flag_settings(settings).await {
                    return refusal(error);
                }
                lock(&self.state).ultracode = Current::new(Some(value), ValueSource::Dispatched);
                SetterOutcome::Accepted
            }
            AGENT_OPTION_ID => {
                let agent = (value != DEFAULT_CHOICE).then_some(value.as_str());
                let settings = json!({ "agent": agent });
                if let Err(error) = control.apply_flag_settings(settings).await {
                    return refusal(error);
                }
                lock(&self.state).agent = Current::new(Some(value), ValueSource::Dispatched);
                SetterOutcome::Accepted
            }
            _ => return Err(DriverError::Unsupported { op: "set_option" }),
        };
        let patch = lock(&self.state).changes();
        self.publish(patch);
        Ok(outcome)
    }
}

fn invalid(message: String) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

/// The CLI said no: the setter's outcome. Anything else is the connection's
/// failure.
fn refusal(error: ControlError) -> Result<SetterOutcome, DriverError> {
    match error {
        ControlError::Refused { message, .. } => Ok(SetterOutcome::Refused { message }),
        other => Err(DriverError::failed(other.into_failure())),
    }
}

/// The model id without its context-window suffix.
fn base_model(id: &str) -> &str {
    id.strip_suffix(LONG_CONTEXT_SUFFIX).unwrap_or(id)
}

/// `id` without a trailing `[1m]`, in any case; `None` when it has none.
fn without_long_context(id: &str) -> Option<&str> {
    let split = id.len().checked_sub(LONG_CONTEXT_SUFFIX.len())?;
    let (base, suffix) = (id.get(..split)?, id.get(split..)?);
    (!base.is_empty() && suffix.eq_ignore_ascii_case(LONG_CONTEXT_SUFFIX)).then_some(base)
}

/// One part of a model version: one or two digits.
fn version_part(part: &str) -> Option<u32> {
    let digits = (1..=2).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| part.parse().ok()).flatten()
}

/// The family and version of a concrete Claude model id:
/// `claude-opus-5-5` → (`opus`, 5.5), `claude-haiku-4-5-20251001` →
/// (`haiku`, 4.5). `None` for any other id.
fn family_and_version(id: &str) -> Option<(&str, Vec<u32>)> {
    let mut parts = id.strip_prefix("claude-")?.split('-');
    let family = parts.next().filter(|family| {
        !family.is_empty() && family.bytes().all(|byte| byte.is_ascii_lowercase())
    })?;
    let mut version: Vec<&str> = parts.collect();
    if version
        .last()
        .is_some_and(|part| part.len() == 8 && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        version.pop();
    }
    if version.is_empty() {
        return None;
    }
    let version = version.into_iter().map(version_part).collect::<Option<_>>()?;
    Some((family, version))
}

/// The version `label` names for `family`: `Opus 5.6` → 5.6 for `opus`.
fn named_version(label: &str, family: &str) -> Option<Vec<u32>> {
    let label = label.trim();
    let name = label.get(..family.len())?;
    if !name.eq_ignore_ascii_case(family) {
        return None;
    }
    label[family.len()..]
        .strip_prefix(' ')?
        .split('.')
        .map(version_part)
        .collect()
}

/// Whether version `a` is newer than `b`, a missing part counting as 0.
fn newer(a: &[u32], b: &[u32]) -> bool {
    let part = |version: &[u32], at: usize| version.get(at).copied().unwrap_or(0);
    (0..a.len().max(b.len()))
        .map(|at| (part(a, at), part(b, at)))
        .find(|(x, y)| x != y)
        .is_some_and(|(x, y)| x > y)
}

impl Model {
    /// What the row calls its model: its name, and the lead of its
    /// description (`Opus 5.5 · For complex work …`).
    fn labels(&self) -> impl Iterator<Item = &str> {
        let lead = self
            .description
            .as_deref()
            .and_then(|description| description.split_once(" \u{b7} "))
            .map(|(lead, _)| lead.trim());
        std::iter::once(self.name.as_str()).chain(lead)
    }
}

impl OptionState {
    /// The choice a saved model pick is now: itself while the list has it
    /// (or there is no list to tell by), else the row it was renamed to,
    /// else itself.
    ///
    /// The renames it follows: a `[1m]` spelling
    /// whose plain twin is listed; a concrete id whose one row names exactly
    /// that model (`claude-opus-5-5` → `opus`, "Opus 5.5 · …"); a concrete
    /// id whose family alias now runs a newer version (→ `opus`, "Opus 5.6 ·
    /// …"). Never another family, and never an older model.
    fn healed_model(&self, wanted: &str) -> String {
        if self.models.is_empty() || self.model_entry(wanted).is_some() {
            return wanted.to_string();
        }
        let plain = without_long_context(wanted);
        if let Some(twin) = plain.filter(|twin| self.model_entry(twin).is_some()) {
            return twin.to_string();
        }
        std::iter::once(wanted)
            .chain(plain)
            .find_map(|id| self.renamed(id))
            .unwrap_or_else(|| wanted.to_string())
    }

    /// The row the concrete id `id` is listed as now.
    fn renamed(&self, id: &str) -> Option<String> {
        let parts = family_and_version(id);
        let rows = || self.models.iter().filter(|model| model.value != DEFAULT_CHOICE);
        let mut same = rows().filter(|model| {
            model.name.eq_ignore_ascii_case(id)
                || parts.as_ref().is_some_and(|(family, version)| {
                    model
                        .labels()
                        .filter_map(|label| named_version(label, family))
                        .any(|named| named == *version)
                })
        });
        if let Some(row) = same.next() {
            // Two rows of the same model say nothing about which was meant.
            return same.next().is_none().then(|| row.value.clone());
        }
        let (family, version) = parts?;
        let mut aliases = rows().filter(|model| model.value.eq_ignore_ascii_case(family));
        let alias = aliases.next()?;
        let runs_newer = aliases.next().is_none()
            && alias
                .labels()
                .filter_map(|label| named_version(label, family))
                .any(|named| newer(&named, &version));
        runs_newer.then(|| alias.value.clone())
    }

    fn read_initialize(&mut self, response: &InitializeResponse) {
        let raw = &response.raw;
        self.models = raw
            .get("models")
            .and_then(Value::as_array)
            .map(|models| models.iter().filter_map(Model::read).collect())
            .unwrap_or_default();
        if let Some(commands) = raw.get("commands").and_then(Value::as_array) {
            self.commands = commands.iter().filter_map(Command::read).collect();
        }
        self.agents = raw
            .get("agents")
            .and_then(Value::as_array)
            .map(|agents| agents.iter().filter_map(Persona::read).collect())
            .unwrap_or_default();
        self.agent = Current::new(Some(DEFAULT_CHOICE.to_string()), ValueSource::Default);
        self.ultracode = Current::new(Some(OFF.to_string()), ValueSource::Default);
        let fast = match raw.get("fast_mode_state").and_then(Value::as_str) {
            None | Some(OFF) => OFF,
            Some(_) => ON,
        };
        self.fast = Current::new(Some(fast.to_string()), ValueSource::Default);
        self.fast_unavailable = fast_reason(raw).filter(|_| fast == OFF);
        self.remote_control_available =
            raw.get("remote_control_available").and_then(Value::as_bool) == Some(true);
        if let Some(mode) = &response.current_permission_mode {
            self.mode_reported(mode);
        }
        // The launch's `--model` as the list names it.
        if let Some(model) = self.model.value.clone() {
            let source = self.model.source;
            self.set_model(self.choice_for(&model), source);
        }
    }

    /// `get_settings`: whether ultracode can run and is on (`applied`).
    fn read_settings(&mut self, settings: &Value) {
        let applied = |key: &str| {
            settings
                .get("applied")
                .and_then(|applied| applied.get(key))
                .and_then(Value::as_bool)
        };
        self.workflows_off = applied("ultracodeAvailable") == Some(false);
        if applied("ultracodeRequested") == Some(true) {
            self.ultracode = Current::new(Some(ON.to_string()), ValueSource::Reported);
        }
    }

    fn observe(&mut self, message: &StreamMessage) -> Option<Announcement> {
        let raw = &message.raw;
        let system = match &message.kind {
            MessageKind::System(system) => system,
            MessageKind::Result(result) => {
                self.windows_reported(raw);
                let state = raw.get("fast_mode_state").and_then(Value::as_str)?;
                // The same as when the turn began is no news: the user may
                // have set it since.
                let known = self.turn_fast.as_deref() == Some(state);
                if known || result.parent_tool_use_id.is_some() {
                    return None;
                }
                return self.fast_reported(state, raw);
            }
            _ => return None,
        };
        match &**system {
            SystemMessage::Init(init) => {
                if let Some(model) = &init.model {
                    self.model_reported(model);
                }
                if let Some(mode) = &init.permission_mode {
                    self.mode_reported(mode);
                }
                self.turn_commands = Some(
                    init.slash_commands
                        .iter()
                        .map(|name| name.trim_start_matches('/').to_string())
                        .collect(),
                );
                if let Some(hidden) = raw.get("terminal_slash_commands").and_then(Value::as_array)
                {
                    self.hidden_commands = hidden
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|name| name.trim_start_matches('/').to_string())
                        .collect();
                }
                let state = raw.get("fast_mode_state").and_then(Value::as_str)?;
                self.turn_fast = Some(state.to_string());
                return self.fast_reported(state, raw);
            }
            SystemMessage::Status(_) => {
                if let Some(mode) = raw.get("permissionMode").and_then(Value::as_str) {
                    self.mode_reported(mode);
                }
            }
            SystemMessage::ModelRefusalFallback(_) => {
                // A local fallback is for one request; a session one sticks.
                let local = raw.get("scope").and_then(Value::as_str) == Some("local");
                let fallback = raw.get("fallback_model").and_then(Value::as_str);
                if let Some(model) = fallback.filter(|_| !local) {
                    self.model_reported(model);
                }
            }
            SystemMessage::Informational(_) => {
                if let Some(model) = raw
                    .pointer("/model_restriction/effective_model")
                    .and_then(Value::as_str)
                {
                    self.model_reported(model);
                }
            }
            SystemMessage::CommandsChanged(_) => self.commands_changed(raw),
            SystemMessage::BridgeState(_) => {
                // Remote Control dropped (unverified beyond `failed`).
                let state = raw.get("state").and_then(Value::as_str);
                if matches!(state, Some("failed" | "disconnected")) {
                    self.remote_control = None;
                }
            }
            _ => {}
        }
        None
    }

    /// The CLI's commands are the ones `raw` lists now.
    fn commands_changed(&mut self, raw: &Value) {
        if let Some(commands) = raw.get("commands").and_then(Value::as_array) {
            self.commands = commands.iter().filter_map(Command::read).collect();
            self.turn_commands = None;
        }
    }

    /// The CLI says Fast mode is in `state` (`raw` may have the reason). What
    /// to tell the user when it went off by itself.
    fn fast_reported(&mut self, state: &str, raw: &Value) -> Option<Announcement> {
        // A cooldown passes; and a model without it says nothing of the pick.
        if !matches!(state, ON | OFF) || !self.fast_available() {
            return None;
        }
        self.fast_unavailable = fast_reason(raw).filter(|_| state == OFF);
        let turned_off = state == OFF && self.fast.is(ON);
        if !self.fast.is(state) || self.fast.source == ValueSource::Dispatched {
            self.fast.reported(state.to_string());
        }
        let why = self.fast_unavailable.as_deref().filter(|_| turned_off)?;
        Some(fast_mode_turned_off(why))
    }

    /// A `result` says how large the context of each model it used is.
    fn windows_reported(&mut self, raw: &Value) {
        let used = raw.get("modelUsage").and_then(Value::as_object);
        for (model, usage) in used.into_iter().flatten() {
            let window = usage.get("contextWindow").and_then(Value::as_u64);
            if let Some(window) = window.filter(|window| *window > 0) {
                self.windows.insert(model.clone(), window);
            }
        }
    }

    /// The context window of the model id `id`. A `[1m]` variant is a model
    /// of its own.
    fn context_window(&self, id: &str) -> Option<u64> {
        let reported = self.windows.get(id).copied();
        reported.or_else(|| model_capacity::context_window(id))
    }

    fn mode_reported(&mut self, mode: &str) {
        let mut current = self.mode.clone();
        current.reported(mode_name(mode).to_string());
        self.set_mode(current);
    }

    fn set_mode(&mut self, mode: Current) {
        let previous = self.mode.value.clone();
        if mode.value.as_deref() == Some("plan") && previous.as_deref() != Some("plan") {
            self.plan_entered_from = previous;
        }
        if mode.value.as_deref() == Some("bypassPermissions") {
            self.bypass_allowed = true;
        }
        self.mode = mode;
    }

    fn model_reported(&mut self, id: &str) {
        let choice = self.choice_for(id);
        let mut current = self.model.clone();
        current.reported(choice.clone());
        let source = current.source;
        self.set_model(choice, source);
    }

    /// Whether the effort went with the model before.
    fn set_model(&mut self, choice: String, source: ValueSource) -> bool {
        if self.model_entry(&choice).is_none() {
            self.unlisted = Some(Model::unlisted(&choice));
        } else if self.unlisted.as_ref().is_some_and(|model| model.value != choice) {
            self.unlisted = None;
        }
        self.model = Current::new(Some(choice), source);
        // An effort the new model doesn't have is the CLI's default again.
        let keeps = match self.effort.value.as_deref() {
            None | Some(DEFAULT_CHOICE) => true,
            Some(effort) => self.current_efforts().iter().any(|level| level == effort),
        };
        if !keeps {
            self.effort = Current::new(Some(DEFAULT_CHOICE.to_string()), ValueSource::Default);
        }
        !keeps
    }

    /// What `apply_flag_settings` takes for the effort `choice`. An effort
    /// alone turns ultracode off.
    fn effort_settings(&self, choice: &str) -> Value {
        let level = (choice != DEFAULT_CHOICE).then_some(choice);
        let mut settings = json!({ "effortLevel": level });
        if self.ultracode.is(ON) {
            settings["ultracode"] = Value::Bool(true);
        }
        settings
    }

    /// The model choice the CLI's id `id` is: the current one when it runs
    /// that model, else the alias of that name, else the first that
    /// resolves to it (aliases before `default`), else `id` itself.
    fn choice_for(&self, id: &str) -> String {
        let base = base_model(id);
        let resolves = |model: &Model| {
            model.value == id
                || model
                    .resolved
                    .as_deref()
                    .is_some_and(|resolved| base_model(resolved) == base)
        };
        if let Some(current) = self.model.value.as_deref().and_then(|v| self.model_entry(v)) {
            if resolves(current) {
                return current.value.clone();
            }
        }
        if let Some(model) = self.models.iter().find(|model| model.value == id) {
            return model.value.clone();
        }
        self.models
            .iter()
            .filter(|model| model.value != DEFAULT_CHOICE)
            .chain(self.models.iter().filter(|model| model.value == DEFAULT_CHOICE))
            .find(|model| resolves(model))
            .map(|model| model.value.clone())
            .unwrap_or_else(|| id.to_string())
    }

    fn model_entry(&self, value: &str) -> Option<&Model> {
        self.models
            .iter()
            .chain(self.unlisted.iter())
            .find(|model| model.value == value)
    }

    fn current_model(&self) -> Option<&Model> {
        self.model.value.as_deref().and_then(|v| self.model_entry(v))
    }

    fn current_efforts(&self) -> Vec<String> {
        self.current_model()
            .map(|model| model.efforts.clone())
            .unwrap_or_default()
    }

    fn current(&self, id: &str) -> Option<&Current> {
        match id {
            MODE_OPTION_ID => Some(&self.mode),
            MODEL_OPTION_ID => Some(&self.model),
            EFFORT_OPTION_ID => Some(&self.effort),
            FAST_OPTION_ID => Some(&self.fast),
            ULTRACODE_OPTION_ID => Some(&self.ultracode),
            AGENT_OPTION_ID => Some(&self.agent),
            _ => None,
        }
    }

    fn fast_available(&self) -> bool {
        self.current_model().is_some_and(|model| model.fast_mode)
    }

    fn model_runs_ultracode(&self) -> bool {
        self.current_model()
            .is_some_and(|model| model.efforts.iter().any(|level| level == ULTRACODE_LEVEL))
    }

    fn auto_available(&self) -> bool {
        self.current_model().is_some_and(|model| model.auto_mode)
    }

    fn catalog(&self) -> Vec<ConfigOption> {
        let mut options = vec![self.mode_option()];
        if !self.models.is_empty() || self.unlisted.is_some() {
            options.push(self.model_option());
        }
        if self.models.iter().any(|model| !model.efforts.is_empty()) {
            options.push(self.effort_option());
        }
        if self.fast_available() {
            options.push(self.fast_option());
        }
        if self.model_runs_ultracode() && !self.workflows_off {
            options.push(self.ultracode_option());
        }
        if !self.agents.is_empty() {
            options.push(self.agent_option());
        }
        options
    }

    fn fast_option(&self) -> ConfigOption {
        let mut option = select(
            FAST_OPTION_ID,
            "Fast mode",
            OptionCategory::Speed,
            &self.fast,
            vec![choice(OFF, "Off", None), choice(ON, "On", None)],
        );
        let mut description = "Faster responses on supported models".to_string();
        if let Some(why) = &self.fast_unavailable {
            description.push_str(" \u{2014} ");
            description.push_str(why);
        }
        option.description = Some(description);
        option
    }

    fn ultracode_option(&self) -> ConfigOption {
        let mut option = select(
            ULTRACODE_OPTION_ID,
            "Ultracode",
            OptionCategory::ModelConfig,
            &self.ultracode,
            vec![choice(OFF, "Off", None), choice(ON, "On", None)],
        );
        option.description =
            Some("Dynamic workflows on every task, at any effort level".to_string());
        option
    }

    fn agent_option(&self) -> ConfigOption {
        let standard = choice(
            DEFAULT_CHOICE,
            "Default",
            Some("Standard Claude Code agent"),
        );
        let choices = std::iter::once(standard)
            .chain(
                self.agents
                    .iter()
                    .map(|agent| choice(&agent.name, &agent.name, agent.description.as_deref())),
            )
            .collect();
        let mut option = select(
            AGENT_OPTION_ID,
            "Agent",
            OptionCategory::Other,
            &self.agent,
            choices,
        );
        option.description = Some("Main-thread agent persona".to_string());
        option
    }

    fn mode_option(&self) -> ConfigOption {
        let current = self.mode.value.as_deref();
        let offered = |mode: &str| {
            let available = match mode {
                "auto" => self.auto_available(),
                "bypassPermissions" => self.bypass_allowed,
                "dontAsk" => false,
                _ => true,
            };
            available || current == Some(mode)
        };
        let choices = MODES
            .iter()
            .filter(|(mode, _, _)| offered(mode))
            .map(|(mode, name, description)| ConfigChoice {
                value: (*mode).to_string(),
                name: (*name).to_string(),
                description: Some((*description).to_string()),
                model_id: None,
                context_window: None,
            })
            .chain(
                current
                    .filter(|mode| !MODES.iter().any(|(known, _, _)| known == mode))
                    .map(|mode| ConfigChoice {
                        value: mode.to_string(),
                        name: mode.to_string(),
                        description: None,
                        model_id: None,
                        context_window: None,
                    }),
            )
            .collect();
        select(
            MODE_OPTION_ID,
            "Mode",
            OptionCategory::Mode,
            &self.mode,
            choices,
        )
    }

    fn model_option(&self) -> ConfigOption {
        let choices = self
            .models
            .iter()
            .chain(self.unlisted.iter())
            .map(|model| ConfigChoice {
                value: model.value.clone(),
                name: model.name.clone(),
                description: model.description.clone(),
                model_id: model.resolved.clone(),
                context_window: model
                    .resolved
                    .as_deref()
                    .and_then(|id| self.context_window(id)),
            })
            .collect();
        let mut option = select(
            MODEL_OPTION_ID,
            "Model",
            OptionCategory::Model,
            &self.model,
            choices,
        );
        if self.models.iter().any(|model| model.value == DEFAULT_CHOICE) {
            option.recommended = Some(DEFAULT_CHOICE.to_string());
        }
        option
    }

    fn effort_option(&self) -> ConfigOption {
        let choices = with_default(&self.current_efforts())
            .into_iter()
            .map(|level| ConfigChoice {
                name: effort_name(&level),
                value: level,
                description: None,
                model_id: None,
                context_window: None,
            })
            .collect();
        let mut option = select(
            EFFORT_OPTION_ID,
            "Effort",
            OptionCategory::ThoughtLevel,
            &self.effort,
            choices,
        );
        option.model_levels = self
            .models
            .iter()
            .chain(self.unlisted.iter())
            .map(|model| (model.value.clone(), with_default(&model.efforts)))
            .collect::<BTreeMap<_, _>>();
        option
    }

    /// Whether the CLI's command `name` is one to list.
    fn lists(&self, name: &str, builtin: bool) -> bool {
        !name.is_empty()
            && !name.starts_with("__")
            && !self.hidden_commands.iter().any(|hidden| hidden == name)
            && !(builtin && HIDDEN_COMMANDS.contains(&name))
    }

    fn slash_commands(&self) -> Vec<SlashCommand> {
        let offered: Vec<Command> = match &self.turn_commands {
            // What the turn reports, described from the CLI's list.
            Some(names) => names
                .iter()
                .map(|name| {
                    let known = self.commands.iter().find(|command| &command.name == name);
                    known.cloned().unwrap_or_else(|| Command {
                        name: name.clone(),
                        builtin: true,
                        ..Command::default()
                    })
                })
                .collect(),
            None => self.commands.clone(),
        };
        let mut commands: Vec<SlashCommand> = Vec::new();
        for command in offered {
            if !self.lists(&command.name, command.builtin) {
                continue;
            }
            // An MCP server's prompt; [`super::turn::prompt`] turns it back.
            let name = match command.name.strip_suffix(MCP_PROMPT_SUFFIX) {
                Some(prompt) => format!("{MCP_PROMPT_PREFIX}{prompt}"),
                None => command.name,
            };
            // A name with a space can't be typed as a command.
            if name.contains(char::is_whitespace) || commands.iter().any(|c| c.name == name) {
                continue;
            }
            commands.push(SlashCommand {
                name,
                description: command.description,
                input_hint: command.input_hint,
            });
        }
        for (name, description, hint) in OWN_COMMANDS {
            if !commands.iter().any(|command| command.name == *name) {
                commands.push(SlashCommand {
                    name: (*name).to_string(),
                    description: Some((*description).to_string()),
                    input_hint: hint.map(str::to_string),
                });
            }
        }
        if self.remote_control_available
            && !commands
                .iter()
                .any(|command| command.name == REMOTE_CONTROL_COMMAND)
        {
            commands.push(SlashCommand {
                name: REMOTE_CONTROL_COMMAND.to_string(),
                description: Some(
                    "Continue this session from claude.ai/code or the Claude app".to_string(),
                ),
                input_hint: Some("[name | off]".to_string()),
            });
        }
        commands
    }

    /// The patch for what changed since the last one.
    fn changes(&mut self) -> Option<SessionPatch> {
        let options = self.catalog();
        let commands = self.slash_commands();
        let mut patch = SessionPatch::default();
        if self.published_options.as_ref() != Some(&options) {
            self.published_options = Some(options.clone());
            patch.options = Some(options);
        }
        if self.published_commands.as_ref() != Some(&commands) {
            self.published_commands = Some(commands.clone());
            patch.commands = Some(commands);
        }
        (patch != SessionPatch::default()).then_some(patch)
    }
}

/// An effort option's choices: the CLI's default, then `levels`.
fn with_default(levels: &[String]) -> Vec<String> {
    std::iter::once(DEFAULT_CHOICE.to_string())
        .chain(levels.iter().cloned())
        .collect()
}

fn effort_name(level: &str) -> String {
    match level {
        DEFAULT_CHOICE => "Default".to_string(),
        "xhigh" => "Extra high".to_string(),
        "max" => "Max".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// Why Fast mode is off, as `raw` (`initialize`, `system/init`, `result`)
/// has it.
fn fast_reason(raw: &Value) -> Option<String> {
    raw.get("fast_mode_disabled_reason")
        .and_then(Value::as_str)
        .and_then(fast_mode_unavailable)
}

fn choice(value: &str, name: &str, description: Option<&str>) -> ConfigChoice {
    ConfigChoice {
        value: value.to_string(),
        name: name.to_string(),
        description: description.map(str::to_string),
        model_id: None,
        context_window: None,
    }
}

fn select(
    id: &str,
    name: &str,
    category: OptionCategory,
    current: &Current,
    choices: Vec<ConfigChoice>,
) -> ConfigOption {
    ConfigOption {
        id: id.to_string(),
        name: name.to_string(),
        description: None,
        category,
        kind: OptionKind::Select {
            value: current.value.clone(),
            choices,
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: current.source,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

/// `AgentDriver::set_option`.
pub async fn set_option(
    session: &ClaudeSession,
    id: &str,
    value: OptionValue,
) -> Result<SetterOutcome, DriverError> {
    let outcome = session.options().set(session.control(), id, value).await;
    if id == MODEL_OPTION_ID {
        session.turn().model_changed();
    }
    outcome
}

/// Where the frames of a process without a session go: only the control
/// protocol counts.
pub(super) struct ProbeRouter(pub(super) Arc<ControlChannel>);

impl FrameRouter for ProbeRouter {
    fn on_frame(&self, frame: StdoutFrame) {
        let _ = self.0.route(frame);
    }

    fn on_exit(&self, exit: &ProcessExit) {
        self.0.on_exit(exit);
    }
}

/// The option catalog before any session (§2.5, §3.3): start the CLI in
/// `neutral_dir` with the user's settings only (`ClaudeLaunch::probe`),
/// `initialize`, and stop it again. A settings file it needs is written in
/// `neutral_dir`, which goes with it.
pub async fn probe_options(
    spawner: &dyn ClaudeSpawner,
    launch: &ResolvedLaunch,
    neutral_dir: &Path,
    inherited_entrypoint: Option<&str>,
) -> Result<Vec<ConfigOption>, DriverError> {
    let probe = ClaudeLaunch::probe(launch, neutral_dir, inherited_entrypoint);
    let _files = LaunchFiles::write(&probe).map_err(|error| {
        DriverError::failed(Failure::new(
            FailureClass::Other,
            format!(
                "Could not write Claude Code's launch files in {}: {error}",
                neutral_dir.display()
            ),
        ))
    })?;
    let io = spawner.spawn(&probe).map_err(|error| {
        DriverError::failed(Failure::new(
            FailureClass::Transport,
            format!(
                "Could not start Claude Code ({}): {error}",
                probe.spec.program.display()
            ),
        ))
    })?;
    let (outbox, pipe) = Outbox::new();
    let control = Arc::new(ControlChannel::new(outbox, Arc::new(NoHandler)));
    let transport = Transport::start(io, pipe, Arc::new(ProbeRouter(Arc::clone(&control))));
    let answered = control.initialize(&InitializeRequest::default()).await;
    let response = match answered {
        Ok(response) => response,
        Err(error) => {
            transport.close().await;
            return Err(DriverError::failed(error.into_failure()));
        }
    };
    if let Some(failure) = check_version(response.claude_code_version.as_deref()) {
        transport.close().await;
        return Err(DriverError::failed(failure));
    }
    let mut state = OptionState {
        model: match flag_value(&probe.spec.args, "--model") {
            Some(model) => Current::new(Some(model), ValueSource::Default),
            None => Current::new(Some(DEFAULT_CHOICE.to_string()), ValueSource::Default),
        },
        mode: Current::new(Some("default".to_string()), ValueSource::Default),
        effort: Current::new(Some(DEFAULT_CHOICE.to_string()), ValueSource::Default),
        bypass_allowed: probe
            .spec
            .args
            .iter()
            .any(|arg| BYPASS_FLAGS.contains(&arg.as_str())),
        ..OptionState::default()
    };
    state.read_initialize(&response);
    if state.model_runs_ultracode() {
        let settings = control
            .request("get_settings", Map::new(), SETTINGS_TIMEOUT)
            .await;
        if let Ok(reply) = settings {
            state.read_settings(&reply.payload);
        }
    }
    transport.close().await;
    Ok(state.catalog())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;

    use super::super::control::ControlReply;
    use super::super::launch::CONFIG_DIR_VAR;
    use super::super::transport::memory::{
        answering_initialize, control_error, control_success, MemorySpawner, Responder,
    };
    use super::*;
    use crate::acp::claude_model_picker;
    use crate::driver::fake::FakeHost;
    use crate::driver::process::LaunchSpec;

    const FENCE: Fence = Fence(1);

    fn launch(args: &[&str]) -> ClaudeLaunch {
        ClaudeLaunch {
            spec: LaunchSpec {
                program: PathBuf::from("claude-fixture"),
                args: args.iter().map(|arg| (*arg).to_string()).collect(),
                env: Vec::new(),
                current_dir: None,
            },
            session_id: Some("sess".to_string()),
            files_dir: None,
            files: Vec::new(),
        }
    }

    /// The recorded `initialize` answer (2.1.352, `permission`).
    fn recorded_initialize() -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.352/permission/wire.ndjson");
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .map(|record| record["line"].clone())
            .find(|line| {
                line["type"] == "control_response"
                    && line["response"]["response"].get("models").is_some()
            })
            .map(|line| line["response"]["response"].clone())
            .unwrap()
    }

    fn initialize_response(payload: Value) -> InitializeResponse {
        InitializeResponse::from_reply(ControlReply {
            envelope: json!({ "subtype": "success", "response": payload.clone() }),
            payload,
        })
    }

    fn message(raw: Value) -> StreamMessage {
        StreamMessage::parse(raw)
    }

    fn option<'a>(catalog: &'a [ConfigOption], id: &str) -> &'a ConfigOption {
        catalog.iter().find(|option| option.id == id).unwrap()
    }

    fn value(option: &ConfigOption) -> Option<&str> {
        match &option.kind {
            OptionKind::Select { value, .. } => value.as_deref(),
            OptionKind::Boolean { .. } => None,
        }
    }

    fn choices(option: &ConfigOption) -> Vec<&str> {
        match &option.kind {
            OptionKind::Select { choices, .. } => {
                choices.iter().map(|choice| choice.value.as_str()).collect()
            }
            OptionKind::Boolean { .. } => Vec::new(),
        }
    }

    fn patches(host: &FakeHost) -> Vec<SessionPatch> {
        host.log()
            .events
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::SessionPatch { patch } => Some(*patch),
                _ => None,
            })
            .collect()
    }

    fn options_with(args: &[&str]) -> (Arc<FakeHost>, Options) {
        let host = FakeHost::new(FENCE);
        let options = Options::new(FENCE, host.context(), &launch(args));
        options.on_initialize(&initialize_response(recorded_initialize()));
        (host, options)
    }

    fn init(model: &str, mode: &str) -> StreamMessage {
        message(json!({
            "type": "system", "subtype": "init", "session_id": "sess",
            "model": model, "permissionMode": mode,
            "slash_commands": ["compact", "context", "heapdump", "__remote-workflow"],
            "terminal_slash_commands": ["heapdump"],
        }))
    }

    /// The model choices' context windows, by value.
    fn windows(options: &Options) -> BTreeMap<String, Option<u64>> {
        let catalog = options.catalog();
        let OptionKind::Select { choices, .. } = &option(&catalog, MODEL_OPTION_ID).kind else {
            panic!("not a select")
        };
        choices
            .iter()
            .map(|choice| (choice.value.clone(), choice.context_window))
            .collect()
    }

    #[test]
    fn model_choices_carry_their_resolved_models_window() {
        let (_host, options) = options_with(&[]);
        assert_eq!(windows(&options).len(), 5);
        for (model, window) in windows(&options) {
            assert_eq!(window, Some(1_000_000), "{model}");
        }

        let host = FakeHost::new(FENCE);
        let options = Options::new(FENCE, host.context(), &launch(&[]));
        options.on_initialize(&initialize_response(json!({ "models": [
            { "value": "sonnet", "resolvedModel": "claude-sonnet-4-6" },
            { "value": "sonnet[1m]", "resolvedModel": "claude-sonnet-4-6[1m]" },
            { "value": "gateway", "resolvedModel": "my-gateway-model" },
            { "value": "claude-alias" },
        ] })));
        let windows = windows(&options);
        assert_eq!(windows["sonnet"], Some(200_000));
        assert_eq!(windows["sonnet[1m]"], Some(1_000_000));
        assert_eq!(windows["gateway"], None);
        // Not resolved: unknown, whatever it is called.
        assert_eq!(windows["claude-alias"], None);
    }

    #[test]
    fn a_result_refines_the_window_of_the_models_it_used() {
        let (host, options) = options_with(&[]);
        let result = |window: u64| {
            message(json!({
                "type": "result", "subtype": "success", "session_id": "sess",
                "modelUsage": { "claude-haiku-5-5": { "contextWindow": window } },
            }))
        };
        let sent = patches(&host).len();
        // What was shown already, and no figure at all, change nothing.
        options.observe(&result(1_000_000));
        options.observe(&result(0));
        assert_eq!(patches(&host).len(), sent);
        assert_eq!(windows(&options)["haiku"], Some(1_000_000));

        options.observe(&result(400_000));
        assert_eq!(windows(&options)["haiku"], Some(400_000));
        assert_eq!(windows(&options)["opus"], Some(1_000_000));
        let published = patches(&host).pop().and_then(|patch| patch.options);
        assert_eq!(published, Some(options.catalog()));
    }

    #[test]
    fn the_catalog_comes_from_the_recorded_initialize() {
        let (host, options) = options_with(&["--model", "claude-haiku-5-5"]);
        let catalog = options.catalog();
        let ids: Vec<&str> = catalog.iter().map(|option| option.id.as_str()).collect();
        // haiku has the `xhigh` level, but no fast mode.
        assert_eq!(
            ids,
            [
                MODE_OPTION_ID,
                MODEL_OPTION_ID,
                EFFORT_OPTION_ID,
                ULTRACODE_OPTION_ID,
            ]
        );

        let mode = option(&catalog, MODE_OPTION_ID);
        assert_eq!(value(mode), Some("default"));
        assert_eq!(mode.value_source, ValueSource::Reported);
        assert_eq!(mode.category, OptionCategory::Mode);
        // haiku has auto mode; bypass isn't allowed by this launch.
        assert_eq!(choices(mode), ["default", "acceptEdits", "plan", "auto"]);

        let model = option(&catalog, MODEL_OPTION_ID);
        assert_eq!(value(model), Some("haiku"));
        assert_eq!(
            choices(model),
            ["default", "opus", "fable", "sonnet", "haiku"]
        );
        assert_eq!(model.recommended.as_deref(), Some(DEFAULT_CHOICE));
        let OptionKind::Select { choices: listed, .. } = &model.kind else {
            unreachable!()
        };
        assert_eq!(listed[4].model_id.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(listed[4].name, "Haiku");

        let effort = option(&catalog, EFFORT_OPTION_ID);
        assert_eq!(effort.category, OptionCategory::ThoughtLevel);
        assert_eq!(value(effort), Some(DEFAULT_CHOICE));
        assert_eq!(
            choices(effort),
            [DEFAULT_CHOICE, "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(effort.model_levels.len(), 5);
        assert_eq!(effort.model_levels["haiku"][0], DEFAULT_CHOICE);

        // One patch: the options and the CLI's commands.
        let sent = patches(&host);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].options.as_ref(), Some(&catalog));
        let commands = sent[0].commands.as_ref().unwrap();
        let compact = commands.iter().find(|c| c.name == "compact").unwrap();
        assert_eq!(
            compact.input_hint.as_deref(),
            Some("<optional custom summarization instructions>")
        );
        assert!(!commands.iter().any(|c| c.name.starts_with("__")));
        // Remote Control isn't available behind this gateway.
        assert!(!commands.iter().any(|c| c.name == REMOTE_CONTROL_COMMAND));
    }

    #[test]
    fn system_init_reports_the_model_mode_and_commands() {
        let (host, options) = options_with(&[]);
        assert_eq!(
            value(option(&options.catalog(), MODEL_OPTION_ID)),
            Some(DEFAULT_CHOICE)
        );
        options.observe(&init("claude-haiku-5-5", "acceptEdits"));
        let catalog = options.catalog();
        let model = option(&catalog, MODEL_OPTION_ID);
        assert_eq!(value(model), Some("haiku"));
        assert_eq!(model.value_source, ValueSource::Reported);
        assert_eq!(value(option(&catalog, MODE_OPTION_ID)), Some("acceptEdits"));
        let names: Vec<String> = options.commands().into_iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            ["compact", "context", MCP_COMMAND, PLUGIN_COMMAND, STATUS_COMMAND]
        );

        let last = patches(&host).pop().unwrap();
        assert_eq!(last.options, Some(catalog));
        assert_eq!(last.commands.unwrap().len(), 5);
        let (model, mode) = options.model_and_mode();
        assert_eq!(model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(mode.as_deref(), Some("Accept edits"));
        // The same again changes nothing.
        let before = patches(&host).len();
        options.observe(&init("claude-haiku-5-5", "acceptEdits"));
        assert_eq!(patches(&host).len(), before);
    }

    #[test]
    fn a_model_the_list_lacks_is_an_extra_choice() {
        let (_host, options) = options_with(&[]);
        options.observe(&init("claude-sonnet-4-9[1m]", "default"));
        let catalog = options.catalog();
        let model = option(&catalog, MODEL_OPTION_ID);
        assert_eq!(value(model), Some("claude-sonnet-4-9[1m]"));
        assert_eq!(choices(model).len(), 6);
        // It has no effort levels: only the default.
        assert_eq!(
            choices(option(&catalog, EFFORT_OPTION_ID)),
            [DEFAULT_CHOICE]
        );
        // The long-context variant of a listed model is that model.
        options.observe(&init("claude-sonnet-5-5[1m]", "default"));
        let catalog = options.catalog();
        assert_eq!(value(option(&catalog, MODEL_OPTION_ID)), Some("sonnet"));
        assert_eq!(choices(option(&catalog, MODEL_OPTION_ID)).len(), 5);
    }

    #[test]
    fn a_session_fallback_and_a_restriction_move_the_model_a_local_one_does_not() {
        let (_host, options) = options_with(&["--model", "fable"]);
        let model = || value(option(&options.catalog(), MODEL_OPTION_ID)).map(str::to_string);
        assert_eq!(model().as_deref(), Some("fable"));
        options.observe(&message(json!({
            "type": "system", "subtype": "model_refusal_fallback", "scope": "local",
            "original_model": "claude-fable-5-2", "fallback_model": "claude-opus-5-5",
        })));
        assert_eq!(model().as_deref(), Some("fable"));
        options.observe(&message(json!({
            "type": "system", "subtype": "model_refusal_fallback", "scope": "session",
            "original_model": "claude-fable-5-2", "fallback_model": "claude-opus-5-5",
        })));
        assert_eq!(model().as_deref(), Some("opus"));
        options.observe(&message(json!({
            "type": "system", "subtype": "informational",
            "model_restriction": {
                "requested_model": "claude-opus-5-5", "effective_model": "claude-sonnet-5-5",
            },
        })));
        assert_eq!(model().as_deref(), Some("sonnet"));
    }

    #[test]
    fn the_clis_mode_changes_are_followed_and_plan_remembers_where_it_came_from() {
        let (_host, options) = options_with(&["--allow-dangerously-skip-permissions"]);
        let mode = || value(option(&options.catalog(), MODE_OPTION_ID)).map(str::to_string);
        assert!(choices(option(&options.catalog(), MODE_OPTION_ID))
            .contains(&"bypassPermissions"));
        options.observe(&message(json!({
            "type": "system", "subtype": "status", "status": null,
            "permissionMode": "bypassPermissions",
        })));
        assert_eq!(mode().as_deref(), Some("bypassPermissions"));
        options.observe(&message(json!({
            "type": "system", "subtype": "status", "status": null, "permissionMode": "plan",
        })));
        assert_eq!(mode().as_deref(), Some("plan"));
        // The default model (opus) has auto mode.
        assert_eq!(
            options.plan_modes().modes,
            ["bypassPermissions", "auto", "acceptEdits", "default"]
        );
        // dontAsk shows only while it is the mode.
        assert!(!choices(option(&options.catalog(), MODE_OPTION_ID)).contains(&"dontAsk"));
        options.observe(&message(json!({
            "type": "system", "subtype": "status", "status": null, "permissionMode": "dontAsk",
        })));
        assert!(choices(option(&options.catalog(), MODE_OPTION_ID)).contains(&"dontAsk"));
        // Newer versions' name for the default one.
        options.observe(&message(json!({
            "type": "system", "subtype": "status", "status": null, "permissionMode": "manual",
        })));
        assert_eq!(mode().as_deref(), Some("default"));
        assert!(!choices(option(&options.catalog(), MODE_OPTION_ID)).contains(&"manual"));
    }

    #[test]
    fn a_session_that_may_not_bypass_permissions_is_not_offered_it() {
        let (_host, options) = options_with(&[]);
        assert!(!choices(option(&options.catalog(), MODE_OPTION_ID))
            .contains(&"bypassPermissions"));
    }

    #[test]
    fn commands_changed_replaces_the_list() {
        let (host, options) = options_with(&[]);
        options.observe(&message(json!({
            "type": "system", "subtype": "commands_changed",
            "commands": [
                { "name": "review", "description": "Review a PR", "argumentHint": "<pr>" },
            ],
        })));
        let last = patches(&host).pop().unwrap();
        let commands = last.commands.unwrap();
        assert_eq!(
            commands[..2],
            [
                SlashCommand {
                    name: "review".to_string(),
                    description: Some("Review a PR".to_string()),
                    input_hint: Some("<pr>".to_string()),
                },
                SlashCommand {
                    name: MCP_COMMAND.to_string(),
                    description: Some(MCP_DESCRIPTION.to_string()),
                    input_hint: Some(MCP_HINT.to_string()),
                },
            ]
        );
        // The rest are Codeg's own too.
        assert_eq!(commands.len(), 1 + OWN_COMMANDS.len());
        assert_eq!(last.options, None);
        assert!(options.cli_offers_command("review"));
    }

    #[test]
    fn commands_that_do_nothing_here_are_left_out_but_the_users_own_stay() {
        let (_host, options) = options_with(&[]);
        let names = |options: &Options| -> Vec<String> {
            options.commands().into_iter().map(|c| c.name).collect()
        };
        for hidden in ["clear", "fast", "doctor", "heapdump"] {
            assert!(!names(&options).iter().any(|name| name == hidden));
            assert!(!options.cli_offers_command(hidden));
        }
        options.observe(&message(json!({
            "type": "system", "subtype": "commands_changed",
            "commands": [
                { "name": "clear", "description": "Clear the board" },
                { "name": "clear", "builtin": true },
                { "name": "db:query (MCP)" },
                { "name": "two words" },
                { "name": "mcp", "builtin": true },
            ],
        })));
        assert_eq!(
            names(&options),
            ["clear", "mcp:db:query", MCP_COMMAND, PLUGIN_COMMAND, STATUS_COMMAND]
        );
        assert!(options.cli_offers_command("clear"));
        assert!(!options.cli_offers_command(MCP_COMMAND));
    }

    #[test]
    fn plugins_loaded_again_bring_their_commands_and_agents() {
        let (host, options) = options_with(&[]);
        options.observe(&init("claude-haiku-5-5", "default"));
        options.plugins_reloaded(&json!({
            "commands": [{ "name": "formatter:run", "description": "Format the code" }],
            "agents": [{ "name": "Explore" }, { "name": "formatter:reviewer" }],
            "plugins": [{ "name": "formatter", "path": "/p/formatter" }],
            "mcpServers": [],
            "error_count": 0,
        }));
        let last = patches(&host).pop().unwrap();
        assert_eq!(last.commands.unwrap()[0].name, "formatter:run");
        assert_eq!(
            choices(option(&last.options.unwrap(), AGENT_OPTION_ID)),
            [DEFAULT_CHOICE, "formatter:reviewer"]
        );
    }

    fn fast(state: &str, reason: Option<&str>) -> StreamMessage {
        message(json!({
            "type": "system", "subtype": "init", "session_id": "sess",
            "slash_commands": [],
            "fast_mode_state": state, "fast_mode_disabled_reason": reason,
        }))
    }

    #[tokio::test]
    async fn fast_mode_is_set_and_followed() {
        let rig = setter_rig(cli(json!({})));
        let shown = || {
            let catalog = rig.options.catalog();
            let fast = option(&catalog, FAST_OPTION_ID).clone();
            (value(&fast).unwrap().to_string(), fast.description.unwrap())
        };
        // Off because nobody asked for it: nothing to explain.
        assert_eq!(
            shown(),
            (
                OFF.to_string(),
                "Faster responses on supported models".to_string()
            )
        );
        assert_eq!(
            rig.set(FAST_OPTION_ID, ON).await.unwrap(),
            SetterOutcome::Accepted
        );
        let settings: Vec<Value> = rig
            .sent("apply_flag_settings")
            .iter()
            .map(|request| request["settings"].clone())
            .collect();
        assert_eq!(
            settings,
            [json!({ "fastMode": false }), json!({ "fastMode": true })]
        );
        assert_eq!(rig.options.observe(&fast(ON, None)), None);
        assert_eq!(rig.options.observe(&fast("cooldown", None)), None);
        assert_eq!(shown().0, ON);

        // The turn ends with it off: the user hears why, once.
        let result = message(json!({
            "type": "result", "subtype": "success",
            "fast_mode_state": "off", "fast_mode_disabled_reason": "extra_usage_disabled",
        }));
        assert_eq!(
            rig.options.observe(&result),
            Some(fast_mode_turned_off(
                "requires extra usage to be enabled for this account"
            ))
        );
        assert_eq!(rig.options.observe(&result), None);
        let (value, description) = shown();
        assert_eq!(value, OFF);
        assert!(
            description.ends_with("\u{2014} requires extra usage to be enabled for this account"),
            "{description}"
        );

        // A model without it has no such option.
        rig.set(MODEL_OPTION_ID, "haiku").await.unwrap();
        assert!(matches!(
            rig.set(FAST_OPTION_ID, ON).await,
            Err(DriverError::Unsupported { .. })
        ));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn an_effort_keeps_ultracode_on() {
        let rig = setter_rig(cli(json!({})));
        rig.set(ULTRACODE_OPTION_ID, ON).await.unwrap();
        rig.set(EFFORT_OPTION_ID, "low").await.unwrap();
        rig.set(ULTRACODE_OPTION_ID, OFF).await.unwrap();
        rig.set(EFFORT_OPTION_ID, "high").await.unwrap();
        let settings: Vec<Value> = rig
            .sent("apply_flag_settings")
            .iter()
            .map(|request| request["settings"].clone())
            .collect();
        assert_eq!(
            settings,
            [
                json!({ "ultracode": true }),
                json!({ "effortLevel": "low", "ultracode": true }),
                json!({ "ultracode": false }),
                json!({ "effortLevel": "high" }),
            ]
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn the_cli_says_whether_ultracode_can_run() {
        let answering = |available: bool| -> Responder {
            Arc::new(move |frame: &Value| {
                let id = frame["request_id"].as_str().unwrap_or_default();
                let applied =
                    json!({ "ultracodeAvailable": available, "ultracodeRequested": true });
                vec![control_success(id, json!({ "applied": applied }))]
            })
        };
        let rig = setter_rig(answering(true));
        let saved = [initial(ULTRACODE_OPTION_ID, ON)];
        let applied = rig.options.apply_initial(&rig.control, &saved, None).await;
        assert_eq!(applied[0].outcome, InitialOptionOutcome::Confirmed);
        // The user's own settings have it on already.
        assert!(rig.sent("apply_flag_settings").is_empty());
        assert_eq!(
            rig.options.current_choices(),
            [
                initial(MODE_OPTION_ID, "default"),
                initial(ULTRACODE_OPTION_ID, ON),
            ]
        );
        rig.transport.close().await;

        let rig = setter_rig(answering(false));
        rig.options.apply_initial(&rig.control, &[], None).await;
        let catalog = rig.options.catalog();
        assert!(!catalog.iter().any(|o| o.id == ULTRACODE_OPTION_ID));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn the_users_own_agents_can_be_the_main_thread() {
        let rig = setter_rig(cli(json!({})));
        // The CLI's own subagents are no choice.
        let agents = |rig: &Rig| {
            let catalog = rig.options.catalog();
            let agent = catalog.iter().find(|o| o.id == AGENT_OPTION_ID);
            agent.map(|agent| choices(agent).join(","))
        };
        assert_eq!(agents(&rig), None);
        let mut payload = recorded_initialize();
        payload["agents"].as_array_mut().unwrap().push(json!({
            "name": "reviewer", "description": "Reviews code",
        }));
        rig.options.on_initialize(&initialize_response(payload));
        assert_eq!(agents(&rig).as_deref(), Some("default,reviewer"));
        rig.set(AGENT_OPTION_ID, "reviewer").await.unwrap();
        rig.set(AGENT_OPTION_ID, DEFAULT_CHOICE).await.unwrap();
        let sent = rig.sent("apply_flag_settings");
        assert_eq!(sent[0]["settings"], json!({ "agent": "reviewer" }));
        assert_eq!(sent[1]["settings"], json!({ "agent": null }));
        rig.transport.close().await;
    }

    #[test]
    fn remote_control_is_listed_when_the_cli_says_it_is_available() {
        let mut payload = recorded_initialize();
        payload["remote_control_available"] = Value::Bool(true);
        let host = FakeHost::new(FENCE);
        let options = Options::new(FENCE, host.context(), &launch(&[]));
        options.on_initialize(&initialize_response(payload));
        assert!(options.remote_control_available());
        let command = options
            .commands()
            .into_iter()
            .find(|c| c.name == REMOTE_CONTROL_COMMAND)
            .unwrap();
        assert_eq!(command.input_hint.as_deref(), Some("[name | off]"));
    }

    #[test]
    fn a_failed_bridge_clears_remote_control() {
        let (host, options) = options_with(&[]);
        options.set_remote_control(Some(RemoteControl {
            session_url: None,
            at_startup: false,
        }));
        options.observe(&message(json!({
            "type": "system", "subtype": "bridge_state", "state": "failed", "detail": "Gone",
        })));
        assert_eq!(options.remote_control(), None);
        assert_eq!(patches(&host).pop().unwrap().remote_control, Some(None));
    }

    // Setters, against the CLI's in-memory stand-in.

    struct Rig {
        host: Arc<FakeHost>,
        options: Options,
        control: Arc<ControlChannel>,
        transport: Transport,
        spawner: MemorySpawner,
    }

    fn setter_rig(responder: Responder) -> Rig {
        let (host, options) = options_with(&[]);
        let spawner = MemorySpawner::new(responder);
        let (outbox, pipe) = Outbox::new();
        let control = Arc::new(ControlChannel::new(outbox, Arc::new(NoHandler)));
        let transport = Transport::start(
            spawner.open(),
            pipe,
            Arc::new(ProbeRouter(Arc::clone(&control))),
        );
        Rig {
            host,
            options,
            control,
            transport,
            spawner,
        }
    }

    impl Rig {
        async fn set(&self, id: &str, value: &str) -> Result<SetterOutcome, DriverError> {
            self.options
                .set(&self.control, id, OptionValue::String(value.to_string()))
                .await
        }

        fn sent(&self, subtype: &str) -> Vec<Value> {
            self.spawner.peers()[0]
                .received()
                .into_iter()
                .filter(|frame| frame["request"]["subtype"] == subtype)
                .map(|frame| frame["request"].clone())
                .collect()
        }
    }

    /// Answers `set_permission_mode` with `mode_answer` and refuses
    /// `set_model` for `fable`; every other request gets `{}`.
    fn cli(mode_answer: Value) -> Responder {
        Arc::new(move |frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            match frame["request"]["subtype"].as_str() {
                Some("set_permission_mode") => vec![control_success(id, mode_answer.clone())],
                Some("set_model") if frame["request"]["model"] == "fable" => {
                    vec![control_error(id, "Fable is not available on your plan")]
                }
                Some(_) => vec![control_success(id, json!({}))],
                None => Vec::new(),
            }
        })
    }

    #[tokio::test]
    async fn the_mode_setter_reports_the_clis_answer() {
        let rig = setter_rig(cli(json!({ "mode": "acceptEdits" })));
        assert_eq!(
            rig.set(MODE_OPTION_ID, "acceptEdits").await.unwrap(),
            SetterOutcome::Confirmed {
                current: OptionValue::String("acceptEdits".to_string())
            }
        );
        assert_eq!(rig.sent("set_permission_mode")[0]["mode"], "acceptEdits");
        let catalog = rig.options.catalog();
        let mode = option(&catalog, MODE_OPTION_ID);
        assert_eq!(value(mode), Some("acceptEdits"));
        assert_eq!(mode.value_source, ValueSource::Applied);
        assert_eq!(patches(&rig.host).pop().unwrap().options, Some(catalog));
        rig.transport.close().await;

        // A CLI that only acknowledges.
        let rig = setter_rig(cli(json!({})));
        assert_eq!(
            rig.set(MODE_OPTION_ID, "plan").await.unwrap(),
            SetterOutcome::Accepted
        );
        let catalog = rig.options.catalog();
        assert_eq!(
            option(&catalog, MODE_OPTION_ID).value_source,
            ValueSource::Dispatched
        );
        // The next status confirms it.
        rig.options.observe(&message(json!({
            "type": "system", "subtype": "status", "status": null, "permissionMode": "plan",
        })));
        assert_eq!(
            option(&rig.options.catalog(), MODE_OPTION_ID).value_source,
            ValueSource::Applied
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn the_model_and_effort_setters_send_the_native_requests() {
        let rig = setter_rig(cli(json!({})));
        assert_eq!(
            rig.set(MODEL_OPTION_ID, "sonnet").await.unwrap(),
            SetterOutcome::Accepted
        );
        assert_eq!(rig.sent("set_model")[0]["model"], "sonnet");
        assert_eq!(
            rig.set(MODEL_OPTION_ID, DEFAULT_CHOICE).await.unwrap(),
            SetterOutcome::Accepted
        );
        assert_eq!(rig.sent("set_model")[1].get("model"), None);

        assert_eq!(
            rig.set(EFFORT_OPTION_ID, "xhigh").await.unwrap(),
            SetterOutcome::Accepted
        );
        assert_eq!(
            rig.sent("apply_flag_settings")[0]["settings"],
            json!({ "effortLevel": "xhigh" })
        );
        rig.set(EFFORT_OPTION_ID, DEFAULT_CHOICE).await.unwrap();
        assert_eq!(
            rig.sent("apply_flag_settings")[1]["settings"],
            json!({ "effortLevel": null })
        );
        let catalog = rig.options.catalog();
        let effort = option(&catalog, EFFORT_OPTION_ID);
        assert_eq!(value(effort), Some(DEFAULT_CHOICE));
        assert_eq!(effort.value_source, ValueSource::Dispatched);
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn an_effort_the_new_model_does_not_have_is_taken_back() {
        let rig = setter_rig(cli(json!({})));
        rig.options.on_initialize(&initialize_response(json!({ "models": [
            { "value": "default", "supportedEffortLevels": ["low", "max"] },
            { "value": "opus", "supportedEffortLevels": ["low", "max"] },
            { "value": "relay", "supportsEffort": false },
        ] })));
        rig.set(EFFORT_OPTION_ID, "max").await.unwrap();
        rig.set(MODEL_OPTION_ID, "opus").await.unwrap();
        assert_eq!(rig.sent("apply_flag_settings").len(), 1, "opus has it too");
        rig.set(MODEL_OPTION_ID, "relay").await.unwrap();
        // Back on a model with that level, it isn't used unseen.
        rig.set(MODEL_OPTION_ID, "opus").await.unwrap();
        assert_eq!(
            value(option(&rig.options.catalog(), EFFORT_OPTION_ID)),
            Some(DEFAULT_CHOICE)
        );
        let settings: Vec<Value> = rig
            .sent("apply_flag_settings")
            .iter()
            .map(|request| request["settings"].clone())
            .collect();
        assert_eq!(
            settings,
            [
                json!({ "effortLevel": "max" }),
                json!({ "effortLevel": null }),
            ]
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_refusal_is_an_outcome_and_a_bad_value_an_error() {
        let rig = setter_rig(cli(json!({})));
        assert_eq!(
            rig.set(MODEL_OPTION_ID, "fable").await.unwrap(),
            SetterOutcome::Refused {
                message: "Fable is not available on your plan".to_string()
            }
        );
        assert_eq!(
            value(option(&rig.options.catalog(), MODEL_OPTION_ID)),
            Some(DEFAULT_CHOICE)
        );
        // Not a choice: nothing is sent.
        assert!(matches!(
            rig.set(MODE_OPTION_ID, "bypassPermissions").await,
            Err(DriverError::Failed(_))
        ));
        assert!(matches!(
            rig.set(EFFORT_OPTION_ID, "ludicrous").await,
            Err(DriverError::Failed(_))
        ));
        assert!(rig.sent("set_permission_mode").is_empty());
        assert!(matches!(
            rig.set("output_style", "Concise").await,
            Err(DriverError::Unsupported { .. })
        ));
        assert!(matches!(
            rig.options
                .set(&rig.control, MODE_OPTION_ID, OptionValue::Bool(true))
                .await,
            Err(DriverError::Failed(_))
        ));
        rig.transport.close().await;
    }

    /// The recorded model list with the Opus row running `version`.
    fn list_with_opus(version: &str) -> OptionState {
        let mut payload = recorded_initialize();
        for row in payload["models"].as_array_mut().unwrap() {
            if row["value"] == "opus" {
                row["description"] = Value::from(format!("Opus {version} · For complex work"));
            }
        }
        let mut state = OptionState::default();
        state.read_initialize(&initialize_response(payload));
        state
    }

    #[test]
    fn a_saved_model_the_list_renamed_moves_to_its_alias() {
        let listed = list_with_opus("5.5");
        // The same model under its alias, dated, and with the lane dropped.
        assert_eq!(listed.healed_model("claude-opus-5-5"), "opus");
        assert_eq!(listed.healed_model("claude-sonnet-5-5"), "sonnet");
        assert_eq!(listed.healed_model("claude-haiku-5-5-20260901"), "haiku");
        assert_eq!(listed.healed_model("claude-opus-5-5[1m]"), "opus");
        assert_eq!(listed.healed_model("sonnet[1m]"), "sonnet");
        // The alias runs a newer version now.
        let moved = list_with_opus("5.6");
        assert_eq!(moved.healed_model("claude-opus-5-5"), "opus");
        // Never an older one, nor another family; the rest is left alone.
        assert_eq!(listed.healed_model("claude-opus-5-6"), "claude-opus-5-6");
        assert_eq!(listed.healed_model("claude-mythos-5"), "claude-mythos-5");
        assert_eq!(listed.healed_model("glm-5"), "glm-5");
        for kept in ["opus", "sonnet", DEFAULT_CHOICE] {
            assert_eq!(listed.healed_model(kept), kept);
        }
        // No list: nothing to tell by.
        let empty = OptionState::default();
        assert_eq!(empty.healed_model("claude-opus-5-5"), "claude-opus-5-5");
    }

    #[test]
    fn versions_compare_by_part() {
        assert!(newer(&[5, 6], &[5, 5]));
        assert!(newer(&[5, 1], &[5]));
        assert!(newer(&[5, 10], &[5, 9]));
        assert!(!newer(&[5, 0], &[5]));
        assert!(!newer(&[4, 9], &[5]));
    }

    fn initial(id: &str, value: &str) -> InitialOption {
        InitialOption {
            id: id.to_string(),
            value: OptionValue::String(value.to_string()),
        }
    }

    #[tokio::test]
    async fn the_opening_options_are_set_in_band() {
        let rig = setter_rig(cli(json!({})));
        // Asked for effort first: the model still goes first.
        let asked = [
            initial(EFFORT_OPTION_ID, "xhigh"),
            initial(MODEL_OPTION_ID, "claude-sonnet-5-5"),
            initial(MODE_OPTION_ID, "plan"),
            initial("output_style", "Concise"),
        ];
        let results = rig
            .options
            .apply_initial(&rig.control, &asked, Some("plan"))
            .await;
        let outcomes: Vec<(&str, InitialOptionOutcome)> = results
            .iter()
            .map(|result| (result.id.as_str(), result.outcome))
            .collect();
        assert_eq!(
            outcomes,
            [
                (EFFORT_OPTION_ID, InitialOptionOutcome::Confirmed),
                (MODEL_OPTION_ID, InitialOptionOutcome::Confirmed),
                (MODE_OPTION_ID, InitialOptionOutcome::Confirmed),
                ("output_style", InitialOptionOutcome::NotExecuted),
            ]
        );
        assert_eq!(rig.sent("set_model")[0]["model"], "sonnet");
        assert_eq!(rig.sent("apply_flag_settings").len(), 1);
        // The mode went with the launch.
        assert!(rig.sent("set_permission_mode").is_empty());
        assert_eq!(
            rig.options.current_choices(),
            [
                initial(MODE_OPTION_ID, "default"),
                initial(MODEL_OPTION_ID, "sonnet"),
                initial(EFFORT_OPTION_ID, "xhigh"),
            ]
        );

        // Already so: nothing is sent again.
        rig.options
            .apply_initial(&rig.control, &asked[..2], None)
            .await;
        assert_eq!(rig.sent("set_model").len(), 1);
        assert_eq!(rig.sent("apply_flag_settings").len(), 1);

        // Another mode than the saved one runs: said, not hidden.
        for (saved, reported, outcome) in [
            ("auto", "default", InitialOptionOutcome::NotExecuted),
            ("default", "manual", InitialOptionOutcome::Confirmed),
        ] {
            let results = rig
                .options
                .apply_initial(&rig.control, &[initial(MODE_OPTION_ID, saved)], Some(reported))
                .await;
            assert_eq!(results[0].outcome, outcome, "{saved}");
        }

        // One the CLI refuses doesn't fail the open.
        let refused = rig
            .options
            .apply_initial(&rig.control, &[initial(MODEL_OPTION_ID, "fable")], None)
            .await;
        assert_eq!(refused[0].outcome, InitialOptionOutcome::NotExecuted);
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn the_probe_reads_the_catalog_from_initialize() {
        let spawner = MemorySpawner::new(answering_initialize(recorded_initialize()));
        let launch = ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("claude-fixture"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(
                CONFIG_DIR_VAR.to_string(),
                PathBuf::from("/nonexistent/claude-config"),
            )]),
            credential_binding: CredentialBinding::new("claude_code:fixture"),
            provider_binding: None,
        };
        let neutral = Path::new("/nonexistent/neutral");
        let catalog = probe_options(&spawner, &launch, neutral, None)
            .await
            .unwrap();
        let model = option(&catalog, MODEL_OPTION_ID);
        assert_eq!(value(model), Some(DEFAULT_CHOICE));
        assert_eq!(model.value_source, ValueSource::Default);
        assert_eq!(value(option(&catalog, MODE_OPTION_ID)), Some("default"));
        let ids: Vec<&str> = catalog.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                MODE_OPTION_ID,
                MODEL_OPTION_ID,
                EFFORT_OPTION_ID,
                FAST_OPTION_ID,
                ULTRACODE_OPTION_ID,
            ]
        );

        let launched = spawner.launches().pop().unwrap();
        assert_eq!(launched.spec.current_dir.as_deref(), Some(neutral));
        assert!(launched.files.is_empty() && launched.files_dir.is_none());
        let sent = spawner.peers()[0].received();
        assert_eq!(sent[0]["request"]["subtype"], "initialize");
    }

    #[tokio::test]
    async fn the_probe_offers_the_models_codeg_adds() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("settings.json"),
            r#"{"modelPicker":{"options":[{"model":"mine"}]}}"#,
        )
        .unwrap();
        // The CLI lists the rows of the settings it was given.
        let mut answer = recorded_initialize();
        answer["models"].as_array_mut().unwrap().push(json!({
            "value": "glm-5.2",
            "displayName": "glm-5.2",
            "description": "",
        }));
        let spawner = MemorySpawner::new(answering_initialize(answer));
        let launch = ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("claude-fixture"),
            args: Vec::new(),
            env_set: BTreeMap::from([(
                claude_model_picker::LAUNCH_KEY.to_string(),
                r#"["glm-5.2"]"#.to_string(),
            )]),
            env_remove: Vec::new(),
            home: BTreeMap::from([(CONFIG_DIR_VAR.to_string(), config)]),
            credential_binding: CredentialBinding::new("claude_code:fixture"),
            provider_binding: None,
        };
        let neutral = root.path().join("neutral");
        let catalog = probe_options(&spawner, &launch, &neutral, None)
            .await
            .unwrap();
        assert!(choices(option(&catalog, MODEL_OPTION_ID)).contains(&"glm-5.2"));

        let launched = spawner.launches().pop().unwrap();
        let settings: Value = serde_json::from_str(&launched.files[0].contents).unwrap();
        assert_eq!(
            settings,
            json!({"modelPicker": {"options": [{"model": "mine"}, {"model": "glm-5.2"}]}})
        );
        let key = claude_model_picker::LAUNCH_KEY;
        assert!(launched
            .spec
            .env
            .contains(&(key.to_string(), String::new())));
        // Gone with the probe.
        assert!(!launched.files[0].path.exists());
    }
}
