//! codex driver: `options` (task D3).
//!
//! The session's options and what the driver puts on the wire for them
//! (DESIGN §2.5, §7, §16.3, §16.9):
//!
//! - **model** and **effort** (the effort levels each model allows) from
//!   `model/list`, sent per turn (`turn/start.model` / `.effort`), and the
//!   model that the user's configuration names or the thread is on where Codex
//!   doesn't list it (a custom provider's);
//! - **mode**: Codex's own presets Read Only · Default · Auto-review · Full
//!   Access plus the user's named permission profiles, each an approval
//!   policy + sandbox (+ reviewer). Presets the admin's `configRequirements`
//!   forbid (approval policy, compared exactly; sandbox mode; reviewer;
//!   built-in permission profile) are left out; a stored mode that is no
//!   longer allowed falls back to Default, else the first allowed one.
//!   Changed with `thread/settings/update`: a preset carries its sandbox
//!   (with the user's configured details) unless only the reviewer changes
//!   and no named profile may be active; a profile carries `permissions`;
//! - **speed**, for a model whose catalog entry has a faster tier
//!   (`serviceTiers`), sent per turn (`turn/start.serviceTier`);
//! - **collaboration mode** (Default / Plan, `collaborationMode/list`), sent
//!   per turn.
//!
//! `model/list` names no context window. A model choice shows the one Codex
//! reported for the model in this session, else its catalog's
//! ([`model_capacity`]), with the user's `model_context_window` applied.
//!
//! New threads send no sandbox override; the effective settings are read back
//! from Codex ([`Effective`]). The approval policy is always explicit (live
//! check: an untrusted folder with no policy asks for every command), and
//! Full Access normally uses [`full_access_policy`] to keep MCP elicitations
//! working. A matching explicit `never` configuration stays in force.

use std::collections::BTreeMap;
use std::path::Path;

use codeg_protocol::agent::{
    ConfigChoice, ConfigOption, DisabledReason, OptionApply as ContractApply, OptionCategory,
    OptionKind, OptionValue, ValueSource,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::requests::invalid_input;
use super::types::{
    ActivePermissionProfile, ApprovalsReviewer, AskForApproval, CollaborationMode,
    CollaborationModeMask, CollaborationSettings, ConfigReadResponse, ConfigRequirements,
    GranularApproval, ModeKind, Model, ReadOnlySandbox, SandboxMode, SandboxPolicy,
    ThreadForkResponse, ThreadResumeResponse, ThreadSettings, ThreadSettingsUpdateParams,
    ThreadStartParams, ThreadStartResponse, TurnStartParams, WorkspaceWriteSandbox,
};
use crate::acp::model_capacity::{self, CodexWindow};
use crate::driver::DriverError;

/// Option ids.
pub const MODEL: &str = "model";
pub const EFFORT: &str = "effort";
pub const MODE: &str = "mode";
/// codex-acp's id: what is saved under it stays.
pub const SPEED: &str = "fast-mode";
pub const COLLABORATION_MODE: &str = "collaboration_mode";

/// The values of [`SPEED`].
const STANDARD: &str = "off";
pub const FAST: &str = "fast";
const ULTRAFAST: &str = "ultrafast";

/// Preset mode ids ([`Mode::id`]); a named profile is `profile:<name>`.
pub const READ_ONLY: &str = "read-only";
pub const AUTO: &str = "auto";
pub const AUTO_REVIEW: &str = "auto-review";
pub const FULL_ACCESS: &str = "full-access";
const PROFILE_PREFIX: &str = "profile:";

/// How a changed option reaches Codex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionApply {
    /// `thread/settings/update` now ([`Overrides::settings_update`]); Codex
    /// applies it from the next turn.
    ImmediateSettings,
    /// A `turn/start` field ([`Overrides::turn_start`]): the next turn.
    NextTurn,
    /// Only a new thread ([`Overrides::thread_start`]).
    NewSession,
}

impl OptionApply {
    /// The contract's view: both live paths wait for the running turn.
    pub fn contract(self) -> ContractApply {
        match self {
            Self::ImmediateSettings | Self::NextTurn => ContractApply::IdleOnly,
            Self::NewSession => ContractApply::NewSession,
        }
    }
}

/// What the catalog is built from.
#[derive(Debug, Clone, Default)]
pub struct OptionSources {
    /// `model/list` (every page, hidden models included); `None` until it
    /// has been read.
    pub models: Option<Vec<Model>>,
    /// `config/read` for the conversation's folder.
    pub config: Option<ConfigReadResponse>,
    /// `configRequirements/read`.
    pub requirements: Option<ConfigRequirements>,
    /// `collaborationMode/list`; empty on a server without it.
    pub collaboration_modes: Vec<CollaborationModeMask>,
    /// The thread's settings as Codex reported them; `None` before a thread.
    pub effective: Option<Effective>,
    /// The windows of the catalog file the config names ([`read_catalog`]).
    pub catalog: Vec<CodexWindow>,
    /// The context windows Codex reported this session, by model
    /// (`thread/tokenUsage/updated`).
    pub windows: BTreeMap<String, u64>,
}

/// The settings Codex reports for a thread (`thread/start`, `thread/resume`
/// responses, `thread/settings/updated`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Effective {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub sandbox: Option<SandboxPolicy>,
    /// `None`: the standard speed.
    pub service_tier: Option<String>,
    pub collaboration_mode: Option<ModeKind>,
    /// Which permission profile is active on the thread, as far as Codex
    /// said ([`ProfileReport`]).
    pub profile: ProfileReport,
}

/// What is known of the thread's active permission profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProfileReport {
    /// Codex didn't say (a thread Codeg started: its start parameters and
    /// the configuration decide).
    #[default]
    NotReported,
    /// A resumed thread: the profile it was saved with may be back.
    Unknown,
    /// Codex reported it (`activePermissionProfile.id`, as it opened the
    /// thread or in a `thread/settings/updated`; `None`: no profile).
    Reported(Option<String>),
}

impl ProfileReport {
    /// What the answer that opened a thread says, else `otherwise`: a `null`
    /// there only says that Codex doesn't know.
    fn opened(active: Option<&ActivePermissionProfile>, otherwise: Self) -> Self {
        match active {
            Some(profile) => Self::Reported(Some(profile.id.clone())),
            None => otherwise,
        }
    }
}

impl Effective {
    pub fn from_start(response: &ThreadStartResponse) -> Self {
        Self {
            model: response.model.clone(),
            effort: response.reasoning_effort.clone(),
            approval_policy: response.approval_policy.clone(),
            approvals_reviewer: response.approvals_reviewer.clone(),
            sandbox: response.sandbox.clone(),
            service_tier: response.service_tier.clone(),
            collaboration_mode: None,
            profile: ProfileReport::opened(
                response.active_permission_profile.as_ref(),
                ProfileReport::NotReported,
            ),
        }
    }

    /// The answer to a fork, which gets its parent's profile back as a
    /// resumed thread does.
    pub fn from_fork(response: &ThreadForkResponse) -> Self {
        Self {
            profile: ProfileReport::opened(
                response.active_permission_profile.as_ref(),
                ProfileReport::Unknown,
            ),
            ..Self::from_start(response)
        }
    }

    pub fn from_resume(response: &ThreadResumeResponse) -> Self {
        Self {
            model: response.model.clone(),
            effort: response.reasoning_effort.clone(),
            approval_policy: response.approval_policy.clone(),
            approvals_reviewer: response.approvals_reviewer.clone(),
            sandbox: response.sandbox.clone(),
            service_tier: response.service_tier.clone(),
            collaboration_mode: response
                .collaboration_mode
                .as_ref()
                .map(|mode| mode.mode.clone()),
            profile: ProfileReport::opened(
                response.active_permission_profile.as_ref(),
                ProfileReport::Unknown,
            ),
        }
    }

    /// Fold a `thread/settings/updated` into what was known.
    pub fn update(&mut self, settings: &ThreadSettings) {
        if let Some(model) = &settings.model {
            self.model = Some(model.clone());
        }
        if let Some(effort) = &settings.effort {
            self.effort = Some(effort.clone());
        }
        if let Some(policy) = &settings.approval_policy {
            self.approval_policy = Some(policy.clone());
        }
        if let Some(reviewer) = &settings.approvals_reviewer {
            self.approvals_reviewer = Some(reviewer.clone());
        }
        if let Some(sandbox) = &settings.sandbox_policy {
            self.sandbox = Some(sandbox.clone());
        }
        if let Some(tier) = &settings.service_tier {
            self.service_tier = tier.clone();
        }
        if let Some(mode) = &settings.collaboration_mode {
            self.collaboration_mode = Some(mode.mode.clone());
        }
        if let Some(profile) = &settings.active_permission_profile {
            let id = profile.as_ref().map(|profile| profile.id.clone());
            self.profile = ProfileReport::Reported(id);
        }
    }
}

/// A mode: one of Codex's presets or a named permission profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Mode {
    ReadOnly,
    Auto,
    AutoReview,
    FullAccess,
    Profile(String),
}

impl Mode {
    pub fn id(&self) -> String {
        match self {
            Self::ReadOnly => READ_ONLY.to_owned(),
            Self::Auto => AUTO.to_owned(),
            Self::AutoReview => AUTO_REVIEW.to_owned(),
            Self::FullAccess => FULL_ACCESS.to_owned(),
            Self::Profile(name) => format!("{PROFILE_PREFIX}{name}"),
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id {
            READ_ONLY => Some(Self::ReadOnly),
            AUTO => Some(Self::Auto),
            AUTO_REVIEW => Some(Self::AutoReview),
            FULL_ACCESS => Some(Self::FullAccess),
            _ => id
                .strip_prefix(PROFILE_PREFIX)
                .filter(|name| !name.is_empty())
                .map(|name| Self::Profile(name.to_owned())),
        }
    }

    /// Codex's own names (TUI `/approvals`).
    fn name(&self) -> String {
        match self {
            Self::ReadOnly => "Read Only".to_owned(),
            Self::Auto => "Default".to_owned(),
            Self::AutoReview => "Auto-review".to_owned(),
            Self::FullAccess => "Full Access".to_owned(),
            Self::Profile(name) => name.clone(),
        }
    }

    fn description(&self) -> Option<String> {
        let text = match self {
            Self::ReadOnly => {
                "Codex can read files in the current workspace. Approval is required to edit files or access the internet."
            }
            Self::Auto => {
                "Codex can read and edit files in the current workspace, and run commands. Approval is required to access the internet or edit other files."
            }
            Self::AutoReview => {
                "Same workspace-write permissions as Default, but eligible approval requests are reviewed automatically."
            }
            Self::FullAccess => {
                "Codex can edit files outside this workspace and access the internet without asking for approval. Exercise caution when using."
            }
            Self::Profile(_) => return None,
        };
        Some(text.to_owned())
    }

    fn sandbox_mode(&self) -> Option<SandboxMode> {
        match self {
            Self::ReadOnly => Some(SandboxMode::ReadOnly),
            Self::Auto | Self::AutoReview => Some(SandboxMode::WorkspaceWrite),
            Self::FullAccess => Some(SandboxMode::DangerFullAccess),
            Self::Profile(_) => None,
        }
    }

    /// The sandbox to send for this mode, carrying the user's configured
    /// details: the current policy's when it is already of that kind and
    /// `keep_current` (no named profile may have widened it), else
    /// `config/read`'s `[sandbox_workspace_write]` (writable roots, network
    /// access, tmp exclusions). Where the requirements gate permission
    /// profiles, Codex takes a sandbox only in its built-in profiles' shape
    /// (no network, writable roots no wider than the workspace, which it then
    /// drops; 0.179.0 `ConfigManager::legacy_profile_id`, `turn_processor.rs`
    /// `build_thread_settings_overrides`): the policy is cut to that.
    fn sandbox_policy(&self, sources: &OptionSources, keep_current: bool) -> Option<SandboxPolicy> {
        let current = sources
            .effective
            .as_ref()
            .and_then(|e| e.sandbox.as_ref())
            .filter(|_| keep_current);
        let policy = match self {
            Self::ReadOnly => match current {
                Some(SandboxPolicy::ReadOnly(current)) => {
                    Some(SandboxPolicy::ReadOnly(current.clone()))
                }
                _ => Some(SandboxPolicy::ReadOnly(ReadOnlySandbox {
                    network_access: false,
                })),
            },
            Self::Auto | Self::AutoReview => match current {
                Some(SandboxPolicy::WorkspaceWrite(current)) => {
                    Some(SandboxPolicy::WorkspaceWrite(current.clone()))
                }
                _ => Some(SandboxPolicy::WorkspaceWrite(configured_workspace_write(
                    sources,
                ))),
            },
            Self::FullAccess => Some(SandboxPolicy::DangerFullAccess(Default::default())),
            Self::Profile(_) => None,
        };
        let gated = sources
            .requirements
            .as_ref()
            .is_some_and(|r| r.allowed_permission_profiles.is_some());
        match policy {
            Some(SandboxPolicy::ReadOnly(_)) if gated => {
                Some(SandboxPolicy::ReadOnly(ReadOnlySandbox {
                    network_access: false,
                }))
            }
            Some(SandboxPolicy::WorkspaceWrite(mut workspace)) if gated => {
                workspace.network_access = false;
                workspace.writable_roots.clear();
                Some(SandboxPolicy::WorkspaceWrite(workspace))
            }
            other => other,
        }
    }

    /// The built-in permission profile the preset is (Codex's `:read-only`,
    /// `:workspace`, `:danger-full-access`), which `allowedPermissionProfiles`
    /// gates.
    fn builtin_profile(&self) -> Option<&'static str> {
        match self {
            Self::ReadOnly => Some(":read-only"),
            Self::Auto | Self::AutoReview => Some(":workspace"),
            Self::FullAccess => Some(":danger-full-access"),
            Self::Profile(_) => None,
        }
    }

    fn reviewer(&self) -> Option<ApprovalsReviewer> {
        match self {
            Self::AutoReview => Some(ApprovalsReviewer::AutoReview),
            Self::ReadOnly | Self::Auto | Self::FullAccess => Some(ApprovalsReviewer::User),
            Self::Profile(_) => None,
        }
    }

    fn profile(&self) -> Option<&str> {
        match self {
            Self::Profile(name) => Some(name),
            _ => None,
        }
    }
}

/// Full Access's default policy keeps MCP elicitations available. Codex
/// declines those itself under `never` (live check #1).
pub fn full_access_policy() -> AskForApproval {
    AskForApproval::Granular(GranularApproval {
        sandbox_approval: false,
        rules: false,
        skill_approval: false,
        request_permissions: false,
        mcp_elicitations: true,
    })
}

/// Only handle MCP tool approvals for the granular Full Access policy
/// confirmed by Codex, while the mode is still Full Access.
pub fn full_access(sources: &OptionSources, overrides: &Overrides) -> bool {
    let effective = sources.effective.as_ref();
    effective.and_then(|effective| effective.approval_policy.as_ref())
        == Some(&full_access_policy())
        && matches!(current_mode(sources, overrides), Some((Mode::FullAccess, _)))
}

/// What the user chose, as the driver sends it. Empty = nothing chosen:
/// Codex's own settings apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<Mode>,
    /// One of [`SPEED`]'s values.
    pub speed: Option<String>,
    pub collaboration_mode: Option<ModeKind>,
    /// The mode changed since the last `thread/settings/update`.
    pub settings_pending: bool,
    /// A named permission profile was chosen through Codeg on this thread
    /// and no sandbox policy has replaced it since.
    pub profile_applied: bool,
}

impl Overrides {
    /// Drop stored choices the sources no longer allow: a mode the
    /// requirements forbid becomes the first allowed mode, a model Codex
    /// doesn't have any more and an effort the model doesn't offer are cleared
    /// (Codex's default applies). Returns the ids of the options that changed.
    pub fn reconcile(&mut self, sources: &OptionSources) -> Vec<&'static str> {
        let mut changed = Vec::new();
        if let Some(mode) = &self.mode {
            if !allowed_modes(sources).contains(mode) {
                self.mode = fallback_mode(sources);
                self.settings_pending = self.mode.is_some();
                changed.push(MODE);
            }
        }
        if self.forget_unknown_model(sources) {
            changed.push(MODEL);
        }
        if let Some(effort) = &self.effort {
            if let Some(model) = current_model(sources, self).and_then(|(model, _)| {
                sources
                    .models
                    .as_deref()
                    .and_then(|models| find_model(models, &model))
            }) {
                if !offers_effort(model, effort) {
                    self.effort = None;
                    changed.push(EFFORT);
                }
            }
        }
        changed
    }

    /// Clear a chosen model that Codex doesn't have; whether there was one.
    /// Codex doesn't say so itself: it takes any name, and fails at the turn.
    pub fn forget_unknown_model(&mut self, sources: &OptionSources) -> bool {
        let unknown = self
            .model
            .as_deref()
            .is_some_and(|model| !has_model(sources, model));
        if unknown {
            self.model = None;
        }
        unknown
    }

    /// What a new thread gets: the chosen model and mode, and always an
    /// explicit approval policy. No sandbox override unless a mode was
    /// chosen.
    pub fn thread_start(&self, sources: &OptionSources, params: &mut ThreadStartParams) {
        if let Some(model) = &self.model {
            params.model = Some(model.clone());
        }
        params.approval_policy = Some(self.approval_policy(sources));
        if let Some(mode) = &self.chosen_mode(sources) {
            params.approvals_reviewer = mode.reviewer();
            params.sandbox = mode.sandbox_mode();
            params.permissions = mode.profile().map(str::to_owned);
        }
    }

    /// What the next turn carries: model, effort, speed and collaboration
    /// mode when chosen, each resolved against the sources (a model no longer
    /// listed, an effort or a speed the model doesn't offer sends the
    /// fallback).
    pub fn turn_start(&self, sources: &OptionSources, params: &mut TurnStartParams) {
        if self.model.is_some() {
            params.model = current_model(sources, self).map(|(model, _)| model);
        }
        if self.effort.is_some() {
            params.effort = current_effort(sources, self).map(|(effort, _)| effort);
        }
        if let Some(speed) = &self.speed {
            let offered = chosen_model(sources, self)
                .is_some_and(|model| speeds(model).iter().any(|choice| choice.value == *speed));
            params.service_tier = Some(offered.then(|| speed.clone()));
        }
        if let Some(mode) = &self.collaboration_mode {
            if let Some((model, _)) = current_model(sources, self) {
                params.collaboration_mode = Some(CollaborationMode {
                    mode: mode.clone(),
                    settings: CollaborationSettings {
                        model,
                        reasoning_effort: current_effort(sources, self).map(|(effort, _)| effort),
                        developer_instructions: None,
                    },
                });
            }
        }
    }

    /// The `thread/settings/update` for a changed mode; `None` when the mode
    /// hasn't changed since the last one ([`Self::settings_sent`]). A preset
    /// sends its sandbox policy, with the user's configured details, except
    /// for a reviewer-only change (Default → Auto-review: the same sandbox
    /// mode) while no named profile may be active
    /// (`named_profile_possible`). A profile sends `permissions`;
    /// never both (Codex refuses the pair).
    pub fn settings_update(
        &self,
        sources: &OptionSources,
        thread_id: &str,
    ) -> Option<ThreadSettingsUpdateParams> {
        if !self.settings_pending {
            return None;
        }
        let mode = self.chosen_mode(sources)?;
        // Leaving out the sandbox is only safe when nothing but the reviewer
        // changes: the same sandbox mode, and no named profile that may be
        // active (a profile stays active until a sandbox policy replaces it,
        // Codex 0.179.0 `Config::set_legacy_sandbox_policy`).
        let sandbox_policy = match mode.sandbox_mode() {
            Some(wanted)
                if current_sandbox_mode(sources).as_ref() == Some(&wanted)
                    && !self.named_profile_possible(sources) =>
            {
                None
            }
            Some(_) => mode.sandbox_policy(sources, !self.named_profile_possible(sources)),
            None => None,
        };
        Some(ThreadSettingsUpdateParams {
            thread_id: thread_id.to_owned(),
            approval_policy: Some(self.approval_policy(sources)),
            approvals_reviewer: mode.reviewer(),
            sandbox_policy,
            permissions: mode.profile().map(str::to_owned),
            ..Default::default()
        })
    }

    /// The chosen mode as it applies: one the sources no longer allow is
    /// the fallback mode (as [`Self::reconcile`] would store it).
    fn chosen_mode(&self, sources: &OptionSources) -> Option<Mode> {
        let mode = self.mode.as_ref()?;
        if allowed_modes(sources).contains(mode) {
            Some(mode.clone())
        } else {
            fallback_mode(sources)
        }
    }

    /// The update was sent. A preset's update carried a sandbox policy
    /// whenever a named profile may have been active, so none is any more.
    pub fn settings_sent(&mut self) {
        self.settings_pending = false;
        if !matches!(self.mode, Some(Mode::Profile(_))) {
            self.profile_applied = false;
        }
    }

    /// Whether a named permission profile may be active on the thread: one was
    /// chosen through Codeg; Codex reports one; or, when it hasn't said, one is
    /// configured as the default (`default_permissions`, the user's or
    /// the admin's), the thread was resumed with whatever it was saved with,
    /// or the configuration isn't known.
    fn named_profile_possible(&self, sources: &OptionSources) -> bool {
        let named = |name: &str| !name.is_empty() && !name.starts_with(':');
        let report = sources
            .effective
            .as_ref()
            .map(|effective| &effective.profile)
            .unwrap_or(&ProfileReport::NotReported);
        if self.profile_applied {
            return true;
        }
        match report {
            ProfileReport::Reported(active) => active.as_deref().is_some_and(named),
            ProfileReport::Unknown => true,
            ProfileReport::NotReported => {
                sources.config.is_none()
                    || config_value::<String>(sources, "default_permissions")
                        .is_some_and(|name| named(&name))
                    || sources
                        .requirements
                        .as_ref()
                        .and_then(|r| r.default_permissions.as_deref())
                        .is_some_and(named)
            }
        }
    }

    /// The approval policy to send: the chosen mode's, else the configured
    /// one, else `on-request`. A configuration that only turns the sandbox off
    /// shows as Full Access and asks all the same: nobody chose otherwise.
    pub fn approval_policy(&self, sources: &OptionSources) -> AskForApproval {
        if let Some(mode) = self.chosen_mode(sources) {
            return mode_policy(&mode, sources);
        }
        configured_policy(sources)
    }
}

/// Set `option_id` to `value`. An unknown option or a value of the wrong
/// shape is refused; a value the sources don't offer is caught by the
/// catalog's fallback.
pub fn apply(
    overrides: &mut Overrides,
    option_id: &str,
    value: &OptionValue,
) -> Result<OptionApply, DriverError> {
    let OptionValue::String(value) = value else {
        return Err(invalid_input(format!("{option_id} takes a choice")));
    };
    if value.trim().is_empty() {
        return Err(invalid_input(format!("{option_id} needs a value")));
    }
    match option_id {
        MODEL => {
            overrides.model = Some(value.clone());
            Ok(OptionApply::NextTurn)
        }
        EFFORT => {
            overrides.effort = Some(value.clone());
            Ok(OptionApply::NextTurn)
        }
        MODE => {
            let mode = Mode::parse(value)
                .ok_or_else(|| invalid_input(format!("{value} is not a Codex mode")))?;
            // Choosing a profile, or leaving one, means a profile may be
            // active until a sandbox policy replaces it.
            if matches!(mode, Mode::Profile(_))
                || matches!(overrides.mode, Some(Mode::Profile(_)))
            {
                overrides.profile_applied = true;
            }
            overrides.mode = Some(mode);
            overrides.settings_pending = true;
            Ok(OptionApply::ImmediateSettings)
        }
        SPEED => {
            if ![STANDARD, FAST, ULTRAFAST].contains(&value.as_str()) {
                return Err(invalid_input(format!("{value} is not a Codex speed")));
            }
            overrides.speed = Some(value.clone());
            Ok(OptionApply::NextTurn)
        }
        COLLABORATION_MODE => {
            let mode = match value.as_str() {
                "default" => ModeKind::Default,
                "plan" => ModeKind::Plan,
                other => {
                    return Err(invalid_input(format!(
                        "{other} is not a Codex collaboration mode"
                    )))
                }
            };
            overrides.collaboration_mode = Some(mode);
            Ok(OptionApply::NextTurn)
        }
        other => Err(invalid_input(format!("Codex has no option {other}"))),
    }
}

/// The options as the session shows them.
pub fn catalog(sources: &OptionSources, overrides: &Overrides) -> Vec<ConfigOption> {
    let mut options = vec![mode_option(sources, overrides)];
    if let Some(option) = model_option(sources, overrides) {
        options.push(option);
    }
    if let Some(option) = effort_option(sources, overrides) {
        options.push(option);
    }
    if let Some(option) = speed_option(sources, overrides) {
        options.push(option);
    }
    if let Some(option) = collaboration_option(sources, overrides) {
        options.push(option);
    }
    options
}

// ---------------------------------------------------------------------------
// Modes.
// ---------------------------------------------------------------------------

fn mode_option(sources: &OptionSources, overrides: &Overrides) -> ConfigOption {
    let modes = allowed_modes(sources);
    let (value, value_source) = match current_mode(sources, overrides) {
        Some((mode, source)) => (Some(mode.id()), source),
        None => (None, ValueSource::Unknown),
    };
    ConfigOption {
        id: MODE.to_owned(),
        name: "Mode".to_owned(),
        description: None,
        category: OptionCategory::Mode,
        kind: OptionKind::Select {
            value,
            choices: modes
                .iter()
                .map(|mode| ConfigChoice {
                    value: mode.id(),
                    name: mode.name(),
                    description: mode.description(),
                    model_id: None,
                    context_window: None,
                })
                .collect(),
        },
        apply: OptionApply::ImmediateSettings.contract(),
        recommended: None,
        pending: None,
        value_source,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

/// The modes the requirements allow, presets first, then named profiles.
pub fn allowed_modes(sources: &OptionSources) -> Vec<Mode> {
    let mut modes: Vec<Mode> = [
        Mode::ReadOnly,
        Mode::Auto,
        Mode::AutoReview,
        Mode::FullAccess,
    ]
    .into_iter()
    .filter(|mode| preset_allowed(mode, sources))
    .collect();
    modes.extend(profiles(sources).into_iter().map(Mode::Profile));
    modes
}

/// The mode a forbidden one falls back to: Default when allowed, else the
/// first allowed.
fn fallback_mode(sources: &OptionSources) -> Option<Mode> {
    let modes = allowed_modes(sources);
    modes
        .iter()
        .find(|mode| **mode == Mode::Auto)
        .or_else(|| modes.first())
        .cloned()
}

/// A preset is allowed when the requirements allow the approval policy we
/// would send, its sandbox mode, its reviewer, and, when they list
/// permission profiles, its built-in profile (Codex's `is_permission_allowed`:
/// listed with `true`).
fn preset_allowed(mode: &Mode, sources: &OptionSources) -> bool {
    let Some(requirements) = sources.requirements.as_ref() else {
        return true;
    };
    let policy_ok = policy_allowed(Some(requirements), &mode_policy(mode, sources));
    let sandbox_ok = match (&requirements.allowed_sandbox_modes, mode.sandbox_mode()) {
        (Some(allowed), Some(sandbox)) => allowed.contains(&sandbox),
        _ => true,
    };
    let reviewer_ok = match (&requirements.allowed_approvals_reviewers, mode.reviewer()) {
        (Some(allowed), Some(reviewer)) => allowed.contains(&reviewer),
        _ => true,
    };
    let profile_ok = match (&requirements.allowed_permission_profiles, mode.builtin_profile()) {
        (Some(allowed), Some(profile)) => allowed.get(profile) == Some(&true),
        _ => true,
    };
    policy_ok && sandbox_ok && reviewer_ok && profile_ok
}

/// A policy is allowed when the requirements list none or list exactly it (a
/// granular policy only matches the same granular policy).
fn policy_allowed(requirements: Option<&ConfigRequirements>, policy: &AskForApproval) -> bool {
    let Some(allowed) = requirements.and_then(|r| r.allowed_approval_policies.as_ref()) else {
        return true;
    };
    allowed.contains(policy)
}

/// Picking or restoring Full Access over the same configured sandbox must
/// keep an explicit `never`. Codex can still prompt for dangerous commands
/// under the granular policy even with `sandbox_approval` off.
fn mode_policy(mode: &Mode, sources: &OptionSources) -> AskForApproval {
    match mode {
        Mode::FullAccess
            if configured_mode(sources) == Some(Mode::FullAccess)
                && configured_policy(sources) == AskForApproval::Never =>
        {
            AskForApproval::Never
        }
        Mode::FullAccess => full_access_policy(),
        Mode::Profile(_) => configured_policy(sources),
        _ => AskForApproval::OnRequest,
    }
}

/// The user's own approval policy, where the requirements allow it.
fn configured_policy(sources: &OptionSources) -> AskForApproval {
    let requirements = sources.requirements.as_ref();
    config_value::<AskForApproval>(sources, "approval_policy")
        .filter(|policy| policy_allowed(requirements, policy))
        .unwrap_or(AskForApproval::OnRequest)
}

/// The user's named permission profiles (`[permissions.<name>]`, the
/// configured `default_permissions`), those the requirements allow. Built-in
/// profiles (`:name`) are the presets.
fn profiles(sources: &OptionSources) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(Value::Object(table)) = config(sources).and_then(|c| c.get("permissions")) {
        names.extend(table.keys().cloned());
    }
    if let Some(default) = config_value::<String>(sources, "default_permissions") {
        names.push(default);
    }
    let allowed = sources
        .requirements
        .as_ref()
        .and_then(|r| r.allowed_permission_profiles.as_ref());
    if let Some(allowed) = allowed {
        names.extend(
            allowed
                .iter()
                .filter(|(_, ok)| **ok)
                .map(|(name, _)| name.clone()),
        );
    }
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if name.is_empty() || name.starts_with(':') || out.contains(&name) {
            continue;
        }
        if allowed.is_some_and(|allowed| allowed.get(&name) != Some(&true)) {
            continue;
        }
        out.push(name);
    }
    out
}

/// The current mode and where it comes from: the choice, else what Codex
/// reported, else the configuration; a mode no longer allowed falls back.
///
/// One that nobody chose is a [`ValueSource::Default`], reported or not: it is
/// the mode closest to what the user's configuration comes to, which may say
/// more (its own approval policy). As a choice it would replace that.
fn current_mode(sources: &OptionSources, overrides: &Overrides) -> Option<(Mode, ValueSource)> {
    let allowed = allowed_modes(sources);
    let reported = sources
        .effective
        .as_ref()
        .and_then(|effective| reported_mode(effective, &allowed));
    let found = match &overrides.mode {
        Some(mode) => {
            let source = if overrides.settings_pending || reported.as_ref() != Some(mode) {
                ValueSource::Dispatched
            } else {
                ValueSource::Applied
            };
            Some((mode.clone(), source))
        }
        None => reported
            .or_else(|| configured_mode(sources))
            .map(|mode| (mode, ValueSource::Default)),
    };
    match found {
        Some((mode, source)) if allowed.contains(&mode) => Some((mode, source)),
        Some(_) => fallback_mode(sources).map(|mode| (mode, ValueSource::Default)),
        None => None,
    }
}

/// The thread's sandbox mode now: what Codex reported, else the configured
/// `sandbox_mode`; `None` when neither is known (then a switch sends it).
fn current_sandbox_mode(sources: &OptionSources) -> Option<SandboxMode> {
    match sources.effective.as_ref().and_then(|e| e.sandbox.as_ref()) {
        Some(SandboxPolicy::ReadOnly(_)) => Some(SandboxMode::ReadOnly),
        Some(SandboxPolicy::WorkspaceWrite(_)) => Some(SandboxMode::WorkspaceWrite),
        Some(SandboxPolicy::DangerFullAccess(_)) => Some(SandboxMode::DangerFullAccess),
        Some(_) => None,
        None => config_value::<SandboxMode>(sources, "sandbox_mode")
            .filter(|mode| !matches!(mode, SandboxMode::Unknown(_))),
    }
}

/// `[sandbox_workspace_write]` as `config/read` reports it; Codex's defaults
/// for what it leaves out.
fn configured_workspace_write(sources: &OptionSources) -> WorkspaceWriteSandbox {
    let table = config(sources)
        .and_then(|config| config.get("sandbox_workspace_write"))
        .and_then(Value::as_object);
    let flag = |key: &str| {
        table
            .and_then(|table| table.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    WorkspaceWriteSandbox {
        writable_roots: table
            .and_then(|table| table.get("writable_roots"))
            .and_then(Value::as_array)
            .map(|roots| {
                roots
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        network_access: flag("network_access"),
        exclude_tmpdir_env_var: flag("exclude_tmpdir_env_var"),
        exclude_slash_tmp: flag("exclude_slash_tmp"),
    }
}

/// The profile the thread runs in, when it is one of `allowed`, else the preset
/// with its sandbox and reviewer.
fn reported_mode(effective: &Effective, allowed: &[Mode]) -> Option<Mode> {
    if let ProfileReport::Reported(Some(name)) = &effective.profile {
        let profile = Mode::Profile(name.clone());
        if allowed.contains(&profile) {
            return Some(profile);
        }
    }
    let reviewer = effective.approvals_reviewer.as_ref();
    match effective.sandbox.as_ref()? {
        SandboxPolicy::DangerFullAccess(_) => Some(Mode::FullAccess),
        SandboxPolicy::ReadOnly(_) => Some(Mode::ReadOnly),
        SandboxPolicy::WorkspaceWrite(_) if reviewer == Some(&ApprovalsReviewer::AutoReview) => {
            Some(Mode::AutoReview)
        }
        SandboxPolicy::WorkspaceWrite(_) => Some(Mode::Auto),
        _ => None,
    }
}

fn configured_mode(sources: &OptionSources) -> Option<Mode> {
    if let Some(profile) = config_value::<String>(sources, "default_permissions")
        .filter(|name| !name.is_empty() && !name.starts_with(':'))
    {
        return Some(Mode::Profile(profile));
    }
    let reviewer = config_value::<ApprovalsReviewer>(sources, "approvals_reviewer");
    match config_value::<SandboxMode>(sources, "sandbox_mode")? {
        SandboxMode::DangerFullAccess => Some(Mode::FullAccess),
        SandboxMode::ReadOnly => Some(Mode::ReadOnly),
        SandboxMode::WorkspaceWrite if reviewer == Some(ApprovalsReviewer::AutoReview) => {
            Some(Mode::AutoReview)
        }
        SandboxMode::WorkspaceWrite => Some(Mode::Auto),
        SandboxMode::Unknown(_) => None,
    }
}

// ---------------------------------------------------------------------------
// Model and effort.
// ---------------------------------------------------------------------------

fn model_value(model: &Model) -> &str {
    if model.model.is_empty() {
        &model.id
    } else {
        &model.model
    }
}

fn find_model<'a>(models: &'a [Model], wanted: &str) -> Option<&'a Model> {
    models
        .iter()
        .find(|model| model_value(model) == wanted || model.id == wanted)
}

fn default_model(models: &[Model]) -> Option<&Model> {
    models
        .iter()
        .find(|model| model.is_default)
        .or_else(|| models.iter().find(|model| !model.hidden))
}

fn offers_effort(model: &Model, effort: &str) -> bool {
    model
        .supported_reasoning_efforts
        .iter()
        .any(|option| option.reasoning_effort == effort)
}

/// The model the user's configuration names.
fn configured_model(sources: &OptionSources) -> Option<String> {
    config_value::<String>(sources, "model").filter(|model| !model.trim().is_empty())
}

/// Whether Codex has `model`: it lists it, or hasn't said what it has. It also
/// runs a model that it doesn't list, a custom provider's: the one that the
/// configuration names or that the thread is on.
fn has_model(sources: &OptionSources, model: &str) -> bool {
    let models = sources.models.as_deref().unwrap_or_default();
    let reported = sources
        .effective
        .as_ref()
        .and_then(|effective| effective.model.as_deref());
    models.is_empty()
        || find_model(models, model).is_some()
        || reported == Some(model)
        || configured_model(sources).as_deref() == Some(model)
}

/// The current model: the choice, unless Codex doesn't have it any more, else
/// reported, else configured, else the default.
fn current_model(sources: &OptionSources, overrides: &Overrides) -> Option<(String, ValueSource)> {
    let reported = sources
        .effective
        .as_ref()
        .and_then(|effective| effective.model.clone());
    let found = overrides
        .model
        .clone()
        .filter(|model| has_model(sources, model))
        .map(|model| {
            let source = if reported.as_deref() == Some(model.as_str()) {
                ValueSource::Applied
            } else {
                ValueSource::Dispatched
            };
            (model, source)
        })
        .or_else(|| reported.map(|model| (model, ValueSource::Reported)))
        .or_else(|| configured_model(sources).map(|model| (model, ValueSource::Default)));
    let models = sources.models.as_deref().unwrap_or_default();
    match found {
        Some((model, source)) => {
            let listed = find_model(models, &model).map(|listed| model_value(listed).to_owned());
            Some((listed.unwrap_or(model), source))
        }
        None => {
            default_model(models).map(|model| (model_value(model).to_owned(), ValueSource::Default))
        }
    }
}

/// The catalog entry of the current model.
fn chosen_model<'a>(sources: &'a OptionSources, overrides: &Overrides) -> Option<&'a Model> {
    let (model, _) = current_model(sources, overrides)?;
    find_model(sources.models.as_deref()?, &model)
}

/// Whether the current model reads images; one that says nothing may.
pub fn takes_images(sources: &OptionSources, overrides: &Overrides) -> bool {
    chosen_model(sources, overrides).is_none_or(|model| {
        model.input_modalities.is_empty()
            || model.input_modalities.iter().any(|input| input == "image")
    })
}

/// The current effort, for the current model: one the model doesn't offer
/// falls back to the model's default.
fn current_effort(sources: &OptionSources, overrides: &Overrides) -> Option<(String, ValueSource)> {
    let reported = sources
        .effective
        .as_ref()
        .and_then(|effective| effective.effort.clone());
    let found = overrides
        .effort
        .clone()
        .map(|effort| {
            let source = if reported.as_deref() == Some(effort.as_str()) {
                ValueSource::Applied
            } else {
                ValueSource::Dispatched
            };
            (effort, source)
        })
        .or_else(|| reported.map(|effort| (effort, ValueSource::Reported)))
        .or_else(|| {
            config_value::<String>(sources, "model_reasoning_effort")
                .map(|effort| (effort, ValueSource::Default))
        });
    let model = current_model(sources, overrides).and_then(|(model, _)| {
        sources
            .models
            .as_deref()
            .and_then(|models| find_model(models, &model))
    });
    let Some(model) = model else {
        return found;
    };
    match found {
        Some((effort, source)) if offers_effort(model, &effort) => Some((effort, source)),
        _ => model
            .default_reasoning_effort
            .clone()
            .map(|effort| (effort, ValueSource::Default)),
    }
}

fn model_option(sources: &OptionSources, overrides: &Overrides) -> Option<ConfigOption> {
    let current = current_model(sources, overrides);
    let (choices, recommended, disabled_reason) = match sources.models.as_deref() {
        Some(models) => {
            let current_value = current.as_ref().map(|(model, _)| model.as_str());
            let mut choices: Vec<ConfigChoice> = models
                .iter()
                .filter(|model| !model.hidden || Some(model_value(model)) == current_value)
                .map(|model| model_choice(sources, model))
                .collect();
            for model in [configured_model(sources), current_value.map(str::to_owned)] {
                let unlisted = model.filter(|model| {
                    find_model(models, model).is_none()
                        && choices.iter().all(|choice| choice.value != *model)
                });
                if let Some(model) = unlisted {
                    choices.insert(0, unlisted_choice(sources, model));
                }
            }
            let recommended = models
                .iter()
                .find(|model| model.is_default)
                .map(|model| model_value(model).to_owned());
            (choices, recommended, None)
        }
        None => {
            let (model, _) = current.as_ref()?;
            let choice = ConfigChoice {
                value: model.clone(),
                name: model.clone(),
                description: None,
                model_id: None,
                context_window: None,
            };
            (vec![choice], None, Some(DisabledReason::ModelsLoading))
        }
    };
    let (value, value_source) = match current {
        Some((model, source)) => (Some(model), source),
        None => (None, ValueSource::Unknown),
    };
    Some(ConfigOption {
        id: MODEL.to_owned(),
        name: "Model".to_owned(),
        description: None,
        category: OptionCategory::Model,
        kind: OptionKind::Select { value, choices },
        apply: OptionApply::NextTurn.contract(),
        recommended,
        pending: None,
        value_source,
        disabled_reason,
        model_levels: BTreeMap::new(),
    })
}

/// A listed model.
fn model_choice(sources: &OptionSources, model: &Model) -> ConfigChoice {
    let value = model_value(model).to_owned();
    ConfigChoice {
        name: if model.display_name.is_empty() {
            value.clone()
        } else {
            model.display_name.clone()
        },
        description: Some(model.description.clone()).filter(|text| !text.is_empty()),
        model_id: Some(value.clone()),
        context_window: context_window(sources, &value),
        value,
    }
}

/// A model Codex has but doesn't list ([`has_model`]).
fn unlisted_choice(sources: &OptionSources, model: String) -> ConfigChoice {
    ConfigChoice {
        name: model.clone(),
        description: None,
        model_id: Some(model.clone()),
        context_window: context_window(sources, &model),
        value: model,
    }
}

/// The context window of `model`'s turns: as Codex reported it (the user's
/// setting is in it), else as Codex would count it.
fn context_window(sources: &OptionSources, model: &str) -> Option<u64> {
    if let Some(window) = sources.windows.get(model) {
        return Some(*window);
    }
    let configured = config_value::<u64>(sources, "model_context_window")
        .filter(|window| *window > 0);
    model_capacity::codex_context_window(model, &sources.catalog, configured)
}

fn effort_option(sources: &OptionSources, overrides: &Overrides) -> Option<ConfigOption> {
    let models = sources.models.as_deref()?;
    let (model, _) = current_model(sources, overrides)?;
    let model = find_model(models, &model)?;
    if model.supported_reasoning_efforts.is_empty() {
        return None;
    }
    let (value, value_source) = match current_effort(sources, overrides) {
        Some((effort, source)) => (Some(effort), source),
        None => (None, ValueSource::Unknown),
    };
    // Each model's levels, so a client can show the right ones as soon as the
    // model changes (the thought-level option carries them).
    let model_levels = models
        .iter()
        .filter(|model| !model.supported_reasoning_efforts.is_empty())
        .map(|model| {
            let levels = model
                .supported_reasoning_efforts
                .iter()
                .map(|option| option.reasoning_effort.clone())
                .collect();
            (model_value(model).to_owned(), levels)
        })
        .collect();
    Some(ConfigOption {
        id: EFFORT.to_owned(),
        name: "Reasoning effort".to_owned(),
        description: None,
        category: OptionCategory::ThoughtLevel,
        kind: OptionKind::Select {
            value,
            choices: model
                .supported_reasoning_efforts
                .iter()
                .map(|option| ConfigChoice {
                    value: option.reasoning_effort.clone(),
                    name: effort_name(&option.reasoning_effort),
                    description: Some(option.description.clone()).filter(|t| !t.is_empty()),
                    model_id: None,
                    context_window: None,
                })
                .collect(),
        },
        apply: OptionApply::NextTurn.contract(),
        recommended: model.default_reasoning_effort.clone(),
        pending: None,
        value_source,
        disabled_reason: None,
        model_levels,
    })
}

/// `xhigh` → `Extra high`, others capitalised (the TUI's wording).
fn effort_name(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra high".to_owned(),
        "none" => "None".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Speed.
// ---------------------------------------------------------------------------

/// The speeds `model` offers beside the standard one, in codex-acp's words.
fn speeds(model: &Model) -> Vec<ConfigChoice> {
    let choice = |value: &str, name: &str, description: &str| ConfigChoice {
        value: value.to_owned(),
        name: name.to_owned(),
        description: Some(description.to_owned()),
        model_id: None,
        context_window: None,
    };
    let mut choices = Vec::new();
    // `fast` is `priority` in Codex's catalog.
    let fast = |id: &String| tier_speed(Some(id)) == FAST;
    if model.service_tiers.iter().any(|tier| fast(&tier.id))
        || model.additional_speed_tiers.iter().any(fast)
    {
        choices.push(choice(FAST, "Fast", "1.5x speed, increased usage"));
    }
    if let Some(tier) = model.service_tiers.iter().find(|tier| tier.id == ULTRAFAST) {
        let description = match tier.description.trim() {
            "" => "The fastest available responses for latency-sensitive work.",
            described => described,
        };
        choices.push(choice(ULTRAFAST, "Ultrafast", description));
    }
    choices
}

/// The speed a thread with the service tier `tier` runs at.
fn tier_speed(tier: Option<&String>) -> &'static str {
    match tier.map(String::as_str) {
        Some("fast" | "priority") => FAST,
        Some("ultrafast") => ULTRAFAST,
        _ => STANDARD,
    }
}

/// `None` for a model with the standard speed only.
fn speed_option(sources: &OptionSources, overrides: &Overrides) -> Option<ConfigOption> {
    let mut choices = speeds(chosen_model(sources, overrides)?);
    if choices.is_empty() {
        return None;
    }
    choices.insert(
        0,
        ConfigChoice {
            value: STANDARD.to_owned(),
            name: "Standard".to_owned(),
            description: Some("Default speed, normal usage".to_owned()),
            model_id: None,
            context_window: None,
        },
    );
    let reported = sources
        .effective
        .as_ref()
        .map(|effective| tier_speed(effective.service_tier.as_ref()));
    let (value, value_source) = match (overrides.speed.as_deref(), reported) {
        (Some(chosen), reported) if reported == Some(chosen) => (chosen, ValueSource::Applied),
        (Some(chosen), _) => (chosen, ValueSource::Dispatched),
        (None, Some(reported)) => (reported, ValueSource::Reported),
        (None, None) => (STANDARD, ValueSource::Default),
    };
    let value = if choices.iter().any(|choice| choice.value == value) {
        value
    } else {
        STANDARD
    };
    Some(ConfigOption {
        id: SPEED.to_owned(),
        name: "Speed".to_owned(),
        description: Some("Response speed and usage".to_owned()),
        category: OptionCategory::Speed,
        kind: OptionKind::Select {
            value: Some(value.to_owned()),
            choices,
        },
        apply: OptionApply::NextTurn.contract(),
        recommended: None,
        pending: None,
        value_source,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// Collaboration mode.
// ---------------------------------------------------------------------------

fn collaboration_option(sources: &OptionSources, overrides: &Overrides) -> Option<ConfigOption> {
    let choices: Vec<ConfigChoice> = sources
        .collaboration_modes
        .iter()
        .filter_map(|mask| {
            let value = mask.mode.as_ref()?.as_wire()?.to_owned();
            Some(ConfigChoice {
                name: if mask.name.is_empty() {
                    value.clone()
                } else {
                    mask.name.clone()
                },
                value,
                description: None,
                model_id: None,
                context_window: None,
            })
        })
        .collect();
    if choices.is_empty() {
        return None;
    }
    let reported = sources
        .effective
        .as_ref()
        .and_then(|effective| effective.collaboration_mode.clone());
    let (value, value_source) = match (&overrides.collaboration_mode, &reported) {
        (Some(mode), reported) => {
            let source = if reported.as_ref() == Some(mode) {
                ValueSource::Applied
            } else {
                ValueSource::Dispatched
            };
            (mode.as_wire().map(str::to_owned), source)
        }
        (None, Some(mode)) => (mode.as_wire().map(str::to_owned), ValueSource::Reported),
        (None, None) => (Some("default".to_owned()), ValueSource::Default),
    };
    Some(ConfigOption {
        id: COLLABORATION_MODE.to_owned(),
        name: "Collaboration mode".to_owned(),
        description: None,
        category: OptionCategory::Other,
        kind: OptionKind::Select { value, choices },
        apply: OptionApply::NextTurn.contract(),
        recommended: None,
        pending: None,
        value_source,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// Config.
// ---------------------------------------------------------------------------

/// The windows of the config's `model_catalog_json`: what Codeg writes for a
/// home with models of the user's own, or the user's file.
pub async fn read_catalog(config: &ConfigReadResponse) -> Vec<CodexWindow> {
    let path = config
        .config
        .get("model_catalog_json")
        .and_then(Value::as_str)
        .map(Path::new)
        .filter(|path| path.is_absolute());
    let Some(path) = path else {
        return Vec::new();
    };
    match tokio::fs::read(path).await {
        Ok(text) => model_capacity::codex_catalog(&text),
        Err(error) => {
            tracing::debug!(
                target: "codeg_lib::drivers::codex::options",
                "[codex] could not read the model catalog {}: {error}",
                path.display()
            );
            Vec::new()
        }
    }
}

fn config(sources: &OptionSources) -> Option<&Map<String, Value>> {
    sources.config.as_ref().map(|read| &read.config)
}

/// A non-null config value of the expected shape.
fn config_value<T: DeserializeOwned>(sources: &OptionSources, key: &str) -> Option<T> {
    let value = config(sources)?.get(key).filter(|value| !value.is_null())?;
    serde_json::from_value(value.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    /// `config/read` as recorded (0.179.0, `cfg-vocab`).
    fn recorded_config() -> ConfigReadResponse {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/codex/0.179.0/cfg-vocab/wire-all-5.ndjson");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|frame| {
                let result = frame["line"].get("result")?;
                (result.get("config").is_some() && result.get("origins").is_some())
                    .then(|| serde_json::from_value(result.clone()).expect("config/read"))
            })
            .expect("a config/read response")
    }

    /// `model/list` in the 0.179.0 schema's shape.
    fn models() -> Vec<Model> {
        serde_json::from_value(json!([
            {
                "id": "gpt-6.3-astra", "model": "gpt-6.3-astra", "upgrade": null,
                "displayName": "GPT-6.3 Astra", "description": "Frontier", "hidden": false,
                "supportedReasoningEfforts": [
                    {"reasoningEffort": "low", "description": "Fast"},
                    {"reasoningEffort": "medium", "description": ""},
                    {"reasoningEffort": "high", "description": ""},
                    {"reasoningEffort": "xhigh", "description": ""}
                ],
                "defaultReasoningEffort": "medium", "inputModalities": ["text"], "isDefault": true
            },
            {
                "id": "gpt-6.3-mini", "model": "gpt-6.3-mini", "upgrade": null,
                "displayName": "GPT-6.3 Mini", "description": "", "hidden": false,
                "supportedReasoningEfforts": [
                    {"reasoningEffort": "low", "description": ""},
                    {"reasoningEffort": "medium", "description": ""}
                ],
                "defaultReasoningEffort": "low", "inputModalities": ["text"], "isDefault": false
            },
            {
                "id": "legacy", "model": "legacy", "upgrade": "gpt-6.3-astra",
                "displayName": "Legacy", "description": "", "hidden": true,
                "supportedReasoningEfforts": [], "defaultReasoningEffort": null,
                "inputModalities": [], "isDefault": false
            }
        ]))
        .unwrap()
    }

    fn requirements(value: Value) -> ConfigRequirements {
        serde_json::from_value(value).unwrap()
    }

    fn sources() -> OptionSources {
        OptionSources {
            models: Some(models()),
            config: Some(recorded_config()),
            requirements: None,
            collaboration_modes: serde_json::from_value(json!([
                {"name": "Default", "mode": "default", "model": null, "reasoning_effort": null},
                {"name": "Plan", "mode": "plan", "model": null, "reasoning_effort": "medium"}
            ]))
            .unwrap(),
            ..OptionSources::default()
        }
    }

    fn option<'a>(options: &'a [ConfigOption], id: &str) -> &'a ConfigOption {
        options.iter().find(|option| option.id == id).expect(id)
    }

    fn select(option: &ConfigOption) -> (Option<&str>, Vec<&str>) {
        match &option.kind {
            OptionKind::Select { value, choices } => (
                value.as_deref(),
                choices.iter().map(|choice| choice.value.as_str()).collect(),
            ),
            other => panic!("not a select: {other:?}"),
        }
    }

    fn text(value: &str) -> OptionValue {
        OptionValue::String(value.to_owned())
    }

    #[test]
    fn catalog_from_recorded_config_and_model_list() {
        let sources = sources();
        let options = catalog(&sources, &Overrides::default());
        let ids: Vec<&str> = options.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, [MODE, MODEL, EFFORT, COLLABORATION_MODE]);

        // The recorded config names the model; hidden models stay out.
        let model = option(&options, MODEL);
        assert_eq!(
            select(model),
            (Some("gpt-6.3-astra"), vec!["gpt-6.3-astra", "gpt-6.3-mini"])
        );
        assert_eq!(model.value_source, ValueSource::Default);
        assert_eq!(model.recommended.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(model.apply, ContractApply::IdleOnly);
        assert!(model.model_levels.is_empty());

        // No configured effort: the model's default.
        let effort = option(&options, EFFORT);
        assert_eq!(
            select(effort),
            (Some("medium"), vec!["low", "medium", "high", "xhigh"])
        );
        assert_eq!(effort.category, OptionCategory::ThoughtLevel);
        // The thought-level option carries every model's levels.
        assert_eq!(
            effort.model_levels.get("gpt-6.3-mini"),
            Some(&vec!["low".to_owned(), "medium".to_owned()])
        );
        assert!(!effort.model_levels.contains_key("legacy"));

        // The recorded config sets no sandbox: no mode until Codex reports one.
        let mode = option(&options, MODE);
        assert_eq!(
            select(mode),
            (None, vec![READ_ONLY, AUTO, AUTO_REVIEW, FULL_ACCESS])
        );
        assert_eq!(mode.category, OptionCategory::Mode);

        let collaboration = option(&options, COLLABORATION_MODE);
        assert_eq!(select(collaboration), (Some("default"), vec!["default", "plan"]));
    }

    #[test]
    fn reported_settings_set_the_current_values() {
        let mut sources = sources();
        sources.effective = Some(Effective {
            model: Some("gpt-6.3-mini".to_owned()),
            effort: Some("low".to_owned()),
            approval_policy: Some(AskForApproval::OnRequest),
            approvals_reviewer: Some(ApprovalsReviewer::AutoReview),
            sandbox: Some(SandboxPolicy::WorkspaceWrite(WorkspaceWriteSandbox {
                writable_roots: Vec::new(),
                network_access: false,
                exclude_tmpdir_env_var: false,
                exclude_slash_tmp: false,
            })),
            service_tier: None,
            collaboration_mode: Some(ModeKind::Plan),
            profile: ProfileReport::NotReported,
        });
        let options = catalog(&sources, &Overrides::default());
        assert_eq!(select(option(&options, MODE)).0, Some(AUTO_REVIEW));
        assert_eq!(option(&options, MODE).value_source, ValueSource::Default);
        assert_eq!(select(option(&options, MODEL)).0, Some("gpt-6.3-mini"));
        assert_eq!(option(&options, MODEL).value_source, ValueSource::Reported);
        assert_eq!(
            select(option(&options, EFFORT)),
            (Some("low"), vec!["low", "medium"])
        );
        assert_eq!(select(option(&options, COLLABORATION_MODE)).0, Some("plan"));
    }

    /// What the user's own configuration comes to shows as the closest mode.
    /// Nobody chose that one, and what is sent stays what the user wrote.
    #[test]
    fn a_configuration_of_the_users_own_is_no_chosen_mode() {
        let granular = json!({"granular": {
            "sandbox_approval": true, "rules": false, "skill_approval": false,
            "request_permissions": true, "mcp_elicitations": true
        }});
        let on_request = json!("on-request");
        let full = SandboxPolicy::DangerFullAccess(Default::default());
        for (config, sandbox, profile, shown, policy) in [
            (
                json!({"approval_policy": "never", "sandbox_mode": "workspace-write"}),
                workspace(&[], false),
                ":workspace",
                AUTO,
                json!("never"),
            ),
            (
                json!({"approval_policy": granular, "sandbox_mode": "workspace-write"}),
                workspace(&[], false),
                ":workspace",
                AUTO,
                granular.clone(),
            ),
            (
                json!({"approval_policy": on_request, "sandbox_mode": "danger-full-access"}),
                full.clone(),
                ":danger-full-access",
                FULL_ACCESS,
                on_request.clone(),
            ),
            (
                json!({"sandbox_mode": "danger-full-access"}),
                full,
                ":danger-full-access",
                FULL_ACCESS,
                on_request.clone(),
            ),
            (
                json!({"default_permissions": "locked", "permissions": {"locked": {}}}),
                workspace(&[], false),
                "locked",
                "profile:locked",
                on_request,
            ),
        ] {
            let case = config.to_string();
            let mut sources = sources();
            let written = config.as_object().expect("a table").clone();
            sources.config.as_mut().unwrap().config.extend(written);
            let nobody = Overrides::default();
            let mut start = ThreadStartParams::default();
            nobody.thread_start(&sources, &mut start);
            assert_eq!(json!(start.approval_policy), policy, "{case}");
            assert_eq!((start.sandbox, start.permissions), (None, None), "{case}");

            sources.effective = Some(Effective {
                approval_policy: start.approval_policy,
                sandbox: Some(sandbox),
                profile: ProfileReport::Reported(Some(profile.to_owned())),
                ..Effective::default()
            });
            let options = catalog(&sources, &nobody);
            let mode = option(&options, MODE);
            assert_eq!(select(mode).0, Some(shown), "{case}");
            assert_eq!(mode.value_source, ValueSource::Default, "{case}");
            assert!(!full_access(&sources, &nobody), "{case}");
            assert_eq!(json!(nobody.approval_policy(&sources)), policy, "{case}");
        }
    }

    #[test]
    fn speed_is_offered_where_the_model_has_a_faster_tier() {
        let mut sources = sources();
        let mut overrides = Overrides::default();
        let ids = |options: &[ConfigOption]| -> Vec<String> {
            options.iter().map(|option| option.id.clone()).collect()
        };
        assert!(!ids(&catalog(&sources, &overrides)).contains(&SPEED.to_owned()));

        let models = sources.models.as_mut().unwrap();
        models[0].service_tiers = serde_json::from_value(json!([
            {"id": "priority", "name": "Fast", "description": ""},
            {"id": "ultrafast", "name": "Ultrafast", "description": "As fast as it gets."}
        ]))
        .unwrap();
        models[1].additional_speed_tiers = vec!["fast".to_owned()];

        let options = catalog(&sources, &overrides);
        assert_eq!(ids(&options), [MODE, MODEL, EFFORT, SPEED, COLLABORATION_MODE]);
        let speed = option(&options, SPEED);
        assert_eq!(speed.category, OptionCategory::Speed);
        assert_eq!(select(speed), (Some("off"), vec!["off", "fast", "ultrafast"]));

        // Nothing chosen: nothing sent, the thread's own speed shows.
        let mut turn = TurnStartParams::default();
        overrides.turn_start(&sources, &mut turn);
        assert_eq!(turn.service_tier, None);
        sources.effective = Some(Effective {
            service_tier: Some("priority".to_owned()),
            ..Effective::default()
        });
        let options = catalog(&sources, &overrides);
        assert_eq!(select(option(&options, SPEED)).0, Some("fast"));

        assert_eq!(
            apply(&mut overrides, SPEED, &text("off")).unwrap(),
            OptionApply::NextTurn
        );
        overrides.turn_start(&sources, &mut turn);
        assert_eq!(turn.service_tier, Some(None));
        assert_eq!(serde_json::to_value(&turn).unwrap()["serviceTier"], Value::Null);
        apply(&mut overrides, SPEED, &text("ultrafast")).unwrap();
        overrides.turn_start(&sources, &mut turn);
        assert_eq!(turn.service_tier, Some(Some("ultrafast".to_owned())));

        // A model without that tier runs at the standard speed.
        overrides.model = Some("gpt-6.3-mini".to_owned());
        let options = catalog(&sources, &overrides);
        assert_eq!(
            select(option(&options, SPEED)),
            (Some("off"), vec!["off", "fast"])
        );
        overrides.turn_start(&sources, &mut turn);
        assert_eq!(turn.service_tier, Some(None));

        // codex-acp's old switch is converted at the cut-over, not here.
        assert!(apply(&mut overrides, SPEED, &text("on")).is_err());
    }

    #[test]
    fn requirements_filter_modes_and_a_stored_mode_falls_back() {
        let mut sources = sources();
        sources.requirements = Some(requirements(json!({
            "allowedApprovalPolicies": ["on-request", "untrusted"],
            "allowedSandboxModes": ["read-only", "workspace-write"],
            "allowedApprovalsReviewers": ["user"]
        })));
        assert_eq!(allowed_modes(&sources), [Mode::ReadOnly, Mode::Auto]);

        // A stored Full Access is no longer allowed: Default instead.
        let mut overrides = Overrides {
            mode: Some(Mode::FullAccess),
            ..Default::default()
        };
        let options = catalog(&sources, &overrides);
        assert_eq!(select(option(&options, MODE)), (Some(AUTO), vec![READ_ONLY, AUTO]));
        assert_eq!(option(&options, MODE).value_source, ValueSource::Default);

        assert_eq!(overrides.reconcile(&sources), [MODE]);
        assert_eq!(overrides.mode, Some(Mode::Auto));
        assert!(overrides.settings_pending);

        // Without Default, the first allowed mode.
        sources.requirements = Some(requirements(json!({
            "allowedSandboxModes": ["read-only"]
        })));
        let mut overrides = Overrides {
            mode: Some(Mode::AutoReview),
            ..Default::default()
        };
        overrides.reconcile(&sources);
        assert_eq!(overrides.mode, Some(Mode::ReadOnly));
    }

    fn sources_with_approval(sandbox: &str, approval: &str) -> OptionSources {
        let read = json!({"config": {"sandbox_mode": sandbox, "approval_policy": approval}});
        OptionSources {
            config: Some(serde_json::from_value(read).unwrap()),
            ..OptionSources::default()
        }
    }

    #[test]
    fn picking_full_access_keeps_an_explicit_full_access_never_pair() {
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(FULL_ACCESS)).unwrap();
        for (sandbox, approval, expected) in [
            ("danger-full-access", "never", AskForApproval::Never),
            ("workspace-write", "never", full_access_policy()),
            ("danger-full-access", "on-request", full_access_policy()),
        ] {
            let sources = sources_with_approval(sandbox, approval);
            let mut start = ThreadStartParams::default();
            overrides.thread_start(&sources, &mut start);
            assert_eq!(start.sandbox, Some(SandboxMode::DangerFullAccess));
            assert_eq!(
                start.approval_policy.as_ref(),
                Some(&expected),
                "{sandbox} {approval}"
            );
            let update = overrides.settings_update(&sources, "thread-1").unwrap();
            assert_eq!(
                update.approval_policy,
                Some(expected),
                "{sandbox} {approval}"
            );
        }
    }

    #[test]
    fn full_access_checks_the_policy_it_will_send_against_requirements() {
        let mut sources = sources_with_approval("danger-full-access", "never");
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(FULL_ACCESS)).unwrap();

        sources.requirements = Some(requirements(json!({"allowedApprovalPolicies": ["never"]})));
        assert_eq!(allowed_modes(&sources), [Mode::FullAccess]);
        assert_eq!(overrides.approval_policy(&sources), AskForApproval::Never);

        sources.requirements = Some(requirements(json!({
            "allowedApprovalPolicies": [full_access_policy()]
        })));
        assert_eq!(allowed_modes(&sources), [Mode::FullAccess]);
        assert_eq!(overrides.approval_policy(&sources), full_access_policy());

        sources.requirements = Some(requirements(json!({
            "allowedApprovalPolicies": ["never", "on-request"],
            "allowedSandboxModes": ["workspace-write"]
        })));
        assert!(!allowed_modes(&sources).contains(&Mode::FullAccess));
        assert_eq!(
            overrides.approval_policy(&sources),
            AskForApproval::OnRequest
        );
    }

    #[test]
    fn full_access_sends_the_granular_policy() {
        let sources = sources();
        let overrides = Overrides {
            mode: Some(Mode::FullAccess),
            settings_pending: true,
            ..Default::default()
        };
        let update = overrides.settings_update(&sources, "thread-1").unwrap();
        assert_eq!(
            serde_json::to_value(&update).unwrap(),
            json!({
                "threadId": "thread-1",
                "approvalPolicy": {"granular": {
                    "sandbox_approval": false, "rules": false, "skill_approval": false,
                    "request_permissions": false, "mcp_elicitations": true
                }},
                "approvalsReviewer": "user",
                "sandboxPolicy": {"type": "dangerFullAccess"}
            })
        );
        let mut start = ThreadStartParams::default();
        overrides.thread_start(&sources, &mut start);
        assert_eq!(start.approval_policy, Some(full_access_policy()));
        assert_eq!(start.sandbox, Some(SandboxMode::DangerFullAccess));

        // Allowing `never` alone doesn't opt the user into losing MCP questions.
        // A stored Full Access falls back to Default.
        let mut never_only = sources.clone();
        never_only.requirements = Some(requirements(json!({
            "allowedApprovalPolicies": ["never", "on-request"]
        })));
        assert!(!allowed_modes(&never_only).contains(&Mode::FullAccess));
        assert_eq!(
            overrides.approval_policy(&never_only),
            AskForApproval::OnRequest
        );
        let update = overrides.settings_update(&never_only, "thread-1").unwrap();
        assert_eq!(update.approval_policy, Some(AskForApproval::OnRequest));
        assert_eq!(update.approvals_reviewer, Some(ApprovalsReviewer::User));
        let mut stored = overrides.clone();
        assert_eq!(stored.reconcile(&never_only), [MODE]);
        assert_eq!(stored.mode, Some(Mode::Auto));

        // A granular policy is compared exactly: another one doesn't allow
        // Full Access, the same one does.
        let mut other_granular = sources.clone();
        other_granular.requirements = Some(requirements(json!({
            "allowedApprovalPolicies": ["on-request", {"granular": {
                "sandbox_approval": false, "rules": false, "skill_approval": false,
                "request_permissions": false, "mcp_elicitations": false
            }}]
        })));
        assert!(!allowed_modes(&other_granular).contains(&Mode::FullAccess));
        let mut same_granular = sources.clone();
        same_granular.requirements = Some(requirements(json!({
            "allowedApprovalPolicies": ["on-request", {"granular": {
                "sandbox_approval": false, "rules": false, "skill_approval": false,
                "request_permissions": false, "mcp_elicitations": true
            }}]
        })));
        assert!(allowed_modes(&same_granular).contains(&Mode::FullAccess));
    }

    #[test]
    fn allowed_permission_profiles_gate_the_presets() {
        let mut sources = sources();
        sources.requirements = Some(requirements(json!({
            "allowedPermissionProfiles": {
                ":read-only": true, ":workspace": true, ":danger-full-access": false
            }
        })));
        assert_eq!(
            allowed_modes(&sources),
            [Mode::ReadOnly, Mode::Auto, Mode::AutoReview]
        );
        sources.requirements = Some(requirements(json!({
            "allowedPermissionProfiles": {":read-only": true}
        })));
        assert_eq!(allowed_modes(&sources), [Mode::ReadOnly]);
        let mut overrides = Overrides {
            mode: Some(Mode::Auto),
            ..Default::default()
        };
        assert_eq!(overrides.reconcile(&sources), [MODE]);
        assert_eq!(overrides.mode, Some(Mode::ReadOnly));
    }

    fn workspace(roots: &[&str], network: bool) -> SandboxPolicy {
        SandboxPolicy::WorkspaceWrite(WorkspaceWriteSandbox {
            writable_roots: roots.iter().map(|root| (*root).to_owned()).collect(),
            network_access: network,
            exclude_tmpdir_env_var: true,
            exclude_slash_tmp: false,
        })
    }

    #[test]
    fn a_reviewer_only_change_sends_no_sandbox() {
        let mut sources = sources();
        sources.effective = Some(Effective {
            approval_policy: Some(AskForApproval::OnRequest),
            approvals_reviewer: Some(ApprovalsReviewer::User),
            sandbox: Some(workspace(&["/fixture/extra"], true)),
            ..Default::default()
        });
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(AUTO_REVIEW)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.sandbox_policy, None);
        assert_eq!(update.approvals_reviewer, Some(ApprovalsReviewer::AutoReview));
        assert_eq!(update.approval_policy, Some(AskForApproval::OnRequest));
    }

    /// The user's `[permissions.locked]` profile, configured with
    /// `[sandbox_workspace_write]` details of its own.
    fn sources_with_profile(default_profile: bool) -> OptionSources {
        let mut sources = sources();
        let mut config = recorded_config();
        config
            .config
            .insert("permissions".to_owned(), json!({"locked": {}}));
        config.config.insert(
            "sandbox_workspace_write".to_owned(),
            json!({"writable_roots": [], "network_access": false,
                   "exclude_tmpdir_env_var": true, "exclude_slash_tmp": false}),
        );
        if default_profile {
            config
                .config
                .insert("default_permissions".to_owned(), json!("locked"));
        }
        sources.config = Some(config);
        // The profile's own, wider sandbox, as Codex reports it.
        sources.effective = Some(Effective {
            sandbox: Some(workspace(&["/fixture/wide"], true)),
            ..Default::default()
        });
        sources
    }

    #[test]
    fn leaving_a_named_profile_for_a_preset_sends_the_sandbox() {
        let sources = sources_with_profile(false);
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text("profile:locked")).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.permissions.as_deref(), Some("locked"));
        overrides.settings_sent();

        // Same sandbox mode (workspace-write), but the profile must go: the
        // preset's sandbox replaces it, from the configuration, not from the
        // profile's wider current policy. Exactly one of the two is sent.
        apply(&mut overrides, MODE, &text(AUTO)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.permissions, None);
        assert_eq!(update.sandbox_policy, Some(workspace(&[], false)));
        overrides.settings_sent();

        // The profile is gone now: a reviewer-only change sends no sandbox.
        apply(&mut overrides, MODE, &text(AUTO_REVIEW)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.sandbox_policy, None);
        assert_eq!(update.approvals_reviewer, Some(ApprovalsReviewer::AutoReview));
    }

    #[test]
    fn a_configured_default_profile_is_replaced_by_a_preset() {
        let sources = sources_with_profile(true);
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(AUTO)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.sandbox_policy, Some(workspace(&[], false)));
        assert_eq!(update.permissions, None);

        // A new thread: the preset's sandbox mode overrides the configured
        // profile (Codex 0.179.0 `resolve_permission_config`), alone.
        let mut start = ThreadStartParams::default();
        overrides.thread_start(&sources, &mut start);
        assert_eq!(start.sandbox, Some(SandboxMode::WorkspaceWrite));
        assert_eq!(start.permissions, None);

        // What Codex reports decides once it has: a resumed thread may have
        // its saved profile back; a reported built-in profile is no profile.
        let mut reported = sources_with_profile(false);
        let mut effective = reported.effective.take().unwrap();
        effective.profile = ProfileReport::Unknown;
        reported.effective = Some(effective.clone());
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(AUTO)).unwrap();
        assert!(overrides
            .settings_update(&reported, "t")
            .unwrap()
            .sandbox_policy
            .is_some());
        effective.profile = ProfileReport::Reported(Some(":workspace".to_owned()));
        reported.effective = Some(effective);
        assert_eq!(
            overrides
                .settings_update(&reported, "t")
                .unwrap()
                .sandbox_policy,
            None
        );
    }

    #[test]
    fn under_profile_requirements_the_sandbox_takes_the_builtin_shape() {
        let mut sources = sources_with_profile(true);
        if let Some(config) = sources.config.as_mut() {
            config.config.insert(
                "sandbox_workspace_write".to_owned(),
                json!({"writable_roots": ["/fixture/extra"], "network_access": true,
                       "exclude_tmpdir_env_var": true, "exclude_slash_tmp": false}),
            );
        }
        sources.requirements = Some(requirements(json!({
            "allowedPermissionProfiles": {":workspace": true, "locked": true}
        })));
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(AUTO)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.sandbox_policy, Some(workspace(&[], false)));
    }

    #[test]
    fn a_sandbox_change_carries_the_configured_details() {
        let mut sources = sources();
        let mut config = recorded_config();
        config.config.insert(
            "sandbox_workspace_write".to_owned(),
            json!({
                "writable_roots": ["/fixture/extra"], "network_access": true,
                "exclude_tmpdir_env_var": true, "exclude_slash_tmp": false
            }),
        );
        sources.config = Some(config);
        sources.effective = Some(Effective {
            sandbox: Some(SandboxPolicy::ReadOnly(ReadOnlySandbox {
                network_access: false,
            })),
            ..Default::default()
        });
        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text(AUTO)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(
            update.sandbox_policy,
            Some(workspace(&["/fixture/extra"], true))
        );

        // Back to Read Only from the workspace: a read-only sandbox.
        sources.effective = Some(Effective {
            sandbox: Some(workspace(&["/fixture/extra"], true)),
            ..Default::default()
        });
        apply(&mut overrides, MODE, &text(READ_ONLY)).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(
            update.sandbox_policy,
            Some(SandboxPolicy::ReadOnly(ReadOnlySandbox {
                network_access: false
            }))
        );
    }

    #[test]
    fn new_threads_always_send_an_approval_policy_and_no_sandbox() {
        let sources = sources();
        let mut start = ThreadStartParams::default();
        Overrides::default().thread_start(&sources, &mut start);
        assert_eq!(start.approval_policy, Some(AskForApproval::OnRequest));
        assert_eq!(start.sandbox, None);
        assert_eq!(start.model, None);
        assert!(Overrides::default()
            .settings_update(&sources, "thread-1")
            .is_none());
    }

    #[test]
    fn apply_sets_overrides_and_says_how_they_reach_codex() {
        let mut overrides = Overrides::default();
        assert_eq!(
            apply(&mut overrides, MODE, &text(READ_ONLY)).unwrap(),
            OptionApply::ImmediateSettings
        );
        assert!(overrides.settings_pending);
        assert_eq!(
            apply(&mut overrides, MODEL, &text("gpt-6.3-mini")).unwrap(),
            OptionApply::NextTurn
        );
        assert_eq!(
            apply(&mut overrides, EFFORT, &text("high")).unwrap(),
            OptionApply::NextTurn
        );
        assert_eq!(
            apply(&mut overrides, COLLABORATION_MODE, &text("plan")).unwrap(),
            OptionApply::NextTurn
        );
        assert_eq!(OptionApply::ImmediateSettings.contract(), ContractApply::IdleOnly);

        for (id, value) in [
            (MODE, text("yolo")),
            (COLLABORATION_MODE, text("pair")),
            ("speed", text("fast")),
            (MODEL, OptionValue::Bool(true)),
            (MODEL, text(" ")),
        ] {
            assert!(apply(&mut overrides, id, &value).is_err(), "{id}");
        }

        // `high` isn't offered by the mini model: the catalog and the turn
        // fall back to its default.
        let sources = sources();
        let options = catalog(&sources, &overrides);
        assert_eq!(select(option(&options, EFFORT)).0, Some("low"));
        let mut turn = TurnStartParams::default();
        overrides.turn_start(&sources, &mut turn);
        assert_eq!(turn.model.as_deref(), Some("gpt-6.3-mini"));
        assert_eq!(turn.effort.as_deref(), Some("low"));
        let collaboration = turn.collaboration_mode.unwrap();
        assert_eq!(collaboration.mode, ModeKind::Plan);
        assert_eq!(collaboration.settings.model, "gpt-6.3-mini");
        assert_eq!(collaboration.settings.reasoning_effort.as_deref(), Some("low"));

        assert_eq!(overrides.reconcile(&sources), [EFFORT]);
        assert_eq!(overrides.effort, None);
    }

    /// Each model choice's id and context window.
    fn windows(sources: &OptionSources) -> Vec<(String, Option<u64>)> {
        let options = catalog(sources, &Overrides::default());
        match &option(&options, MODEL).kind {
            OptionKind::Select { choices, .. } => choices
                .iter()
                .map(|choice| (choice.value.clone(), choice.context_window))
                .collect(),
            other => panic!("not a select: {other:?}"),
        }
    }

    /// Sources listing GPT-6.3 Astra and a gateway's own model.
    fn sources_with_a_gateway_model() -> OptionSources {
        let mut sources = sources();
        let mut listed = models();
        listed[1].id = "my-gateway-model".to_owned();
        listed[1].model = "my-gateway-model".to_owned();
        sources.models = Some(listed);
        sources
    }

    #[test]
    fn model_choices_carry_the_catalogs_window() {
        // The bundled catalog's; a model nothing knows has none.
        assert_eq!(
            windows(&sources_with_a_gateway_model()),
            [
                ("gpt-6.3-astra".to_owned(), Some(258_400)),
                ("my-gateway-model".to_owned(), None),
            ]
        );
    }

    #[tokio::test]
    async fn the_homes_catalog_file_gives_its_models_windows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("codeg-model-catalog.json");
        let entry = json!({"slug": "my-gateway-model", "context_window": 400_000});
        std::fs::write(&path, json!({ "models": [entry] }).to_string()).unwrap();
        let mut sources = sources_with_a_gateway_model();
        let config = sources.config.as_mut().unwrap();
        // The recorded one is gone: no windows, no failure.
        assert!(read_catalog(config).await.is_empty());
        config
            .config
            .insert("model_catalog_json".to_owned(), json!(path));
        let catalog = read_catalog(config).await;
        sources.catalog = catalog;
        assert_eq!(windows(&sources)[1].1, Some(380_000));
    }

    #[test]
    fn the_users_context_window_wins_over_the_catalog() {
        let mut sources = sources_with_a_gateway_model();
        let config = sources.config.as_mut().unwrap();
        config
            .config
            .insert("model_context_window".to_owned(), json!(128_000));
        // As Codex counts it: 95 % is used.
        let configured = [
            ("gpt-6.3-astra".to_owned(), Some(121_600)),
            ("my-gateway-model".to_owned(), Some(121_600)),
        ];
        assert_eq!(windows(&sources), configured);
    }

    #[test]
    fn a_reported_window_refines_its_own_model_only() {
        let mut sources = sources_with_a_gateway_model();
        sources
            .windows
            .insert("my-gateway-model".to_owned(), 64_000);
        assert_eq!(windows(&sources)[0].1, Some(258_400));
        assert_eq!(windows(&sources)[1].1, Some(64_000));
    }

    #[test]
    fn a_model_no_longer_listed_falls_back_to_the_default() {
        let sources = sources();
        let mut overrides = Overrides {
            model: Some("gpt-5-retired".to_owned()),
            ..Default::default()
        };
        let options = catalog(&sources, &overrides);
        assert_eq!(select(option(&options, MODEL)).0, Some("gpt-6.3-astra"));
        assert_eq!(option(&options, MODEL).value_source, ValueSource::Default);
        assert_eq!(overrides.reconcile(&sources), [MODEL]);
        assert_eq!(overrides.model, None);
    }

    /// A custom provider's model, which only the user's configuration names.
    #[test]
    fn a_model_codex_does_not_list_is_one_of_its_models() {
        const OWN: &str = "house-model";
        let mut sources = sources();
        let config = sources.config.as_mut().unwrap();
        config.config.insert(MODEL.to_owned(), json!(OWN));
        let all = [OWN, "gpt-6.3-astra", "gpt-6.3-mini"];
        let shown = |sources: &OptionSources, overrides: &Overrides| {
            let options = catalog(sources, overrides);
            let model = option(&options, MODEL);
            let (value, choices) = select(model);
            assert_eq!(choices, all);
            (value.map(str::to_owned), model.value_source)
        };
        let own = || Some(OWN.to_owned());
        let mut overrides = Overrides::default();
        assert_eq!(shown(&sources, &overrides), (own(), ValueSource::Default));
        let on = |model: &str| {
            Some(Effective {
                model: Some(model.to_owned()),
                ..Effective::default()
            })
        };
        sources.effective = on(OWN);
        assert_eq!(shown(&sources, &overrides), (own(), ValueSource::Reported));
        assert!(takes_images(&sources, &overrides), "nobody says that it doesn't");

        // Plan mode names a model with every turn.
        apply(&mut overrides, COLLABORATION_MODE, &text("plan")).unwrap();
        let mut turn = TurnStartParams::default();
        overrides.turn_start(&sources, &mut turn);
        assert_eq!(turn.model, None);
        assert_eq!(turn.collaboration_mode.unwrap().settings.model, OWN);

        // Another one is picked, and then this one again.
        for (picked, runs) in [("gpt-6.3-mini", "gpt-6.3-mini"), (OWN, "gpt-6.3-mini")] {
            apply(&mut overrides, MODEL, &text(picked)).unwrap();
            assert!(overrides.reconcile(&sources).is_empty(), "{picked}");
            let mut turn = TurnStartParams::default();
            overrides.turn_start(&sources, &mut turn);
            assert_eq!(turn.model.as_deref(), Some(picked));
            sources.effective = on(runs);
            assert_eq!(shown(&sources, &overrides).0.as_deref(), Some(picked));
        }

        // Out of the configuration it is still there while the thread is on it.
        sources.config = Some(recorded_config());
        sources.effective = on(OWN);
        assert_eq!(shown(&sources, &overrides), (own(), ValueSource::Applied));
        assert!(!overrides.forget_unknown_model(&sources));
        sources.effective = on("gpt-6.3-mini");
        assert!(overrides.forget_unknown_model(&sources));
        assert_eq!(overrides.model, None);
    }

    #[test]
    fn models_not_yet_read_show_the_configured_model_disabled() {
        let mut sources = sources();
        sources.models = None;
        let options = catalog(&sources, &Overrides::default());
        let model = option(&options, MODEL);
        assert_eq!(select(model), (Some("gpt-6.3-astra"), vec!["gpt-6.3-astra"]));
        assert_eq!(model.disabled_reason, Some(DisabledReason::ModelsLoading));
        assert!(options.iter().all(|option| option.id != EFFORT));
    }

    #[test]
    fn named_profiles_are_modes_when_allowed() {
        let mut sources = sources();
        let mut config = recorded_config();
        config.config.insert(
            "permissions".to_owned(),
            json!({"locked": {}, "open": {}, ":workspace": {}}),
        );
        config
            .config
            .insert("default_permissions".to_owned(), json!("locked"));
        sources.config = Some(config);
        sources.requirements = Some(requirements(json!({
            "allowedPermissionProfiles": {"locked": true, "open": false}
        })));
        // No built-in profile is listed, so no preset is allowed either.
        let modes = allowed_modes(&sources);
        assert_eq!(modes, [Mode::Profile("locked".to_owned())]);

        let options = catalog(&sources, &Overrides::default());
        assert_eq!(select(option(&options, MODE)).0, Some("profile:locked"));

        let mut overrides = Overrides::default();
        apply(&mut overrides, MODE, &text("profile:locked")).unwrap();
        let update = overrides.settings_update(&sources, "t").unwrap();
        assert_eq!(update.permissions.as_deref(), Some("locked"));
        assert_eq!(update.sandbox_policy, None);
        assert_eq!(update.approval_policy, Some(AskForApproval::OnRequest));
    }

    #[test]
    fn thread_settings_report_the_active_profile() {
        let settings = |profile: Option<Value>| -> ThreadSettings {
            let mut value = json!({"model": "gpt-6.3-astra"});
            if let Some(profile) = profile {
                value["activePermissionProfile"] = profile;
            }
            serde_json::from_value(value).expect("thread settings")
        };
        let mut effective = Effective {
            profile: ProfileReport::Unknown,
            ..Effective::default()
        };
        // An older server leaves the field out: what was known stays.
        effective.update(&settings(None));
        assert_eq!(effective.profile, ProfileReport::Unknown);
        effective.update(&settings(Some(json!({"id": ":workspace", "extends": null}))));
        assert_eq!(
            effective.profile,
            ProfileReport::Reported(Some(":workspace".to_owned()))
        );
        effective.update(&settings(Some(Value::Null)));
        assert_eq!(effective.profile, ProfileReport::Reported(None));

        // The answer that opens a thread has a `null` where Codex can't tell.
        for (active, started, forked) in [
            (Value::Null, ProfileReport::NotReported, ProfileReport::Unknown),
            (
                json!({"id": "locked", "extends": ":workspace"}),
                ProfileReport::Reported(Some("locked".to_owned())),
                ProfileReport::Reported(Some("locked".to_owned())),
            ),
        ] {
            let answer = json!({"thread": {"id": "t"}, "activePermissionProfile": active});
            let response = serde_json::from_value(answer.clone()).expect("a start");
            assert_eq!(Effective::from_start(&response).profile, started);
            assert_eq!(Effective::from_fork(&response).profile, forked);
            let response = serde_json::from_value(answer).expect("a resume");
            assert_eq!(Effective::from_resume(&response).profile, forked);
        }
    }
}
