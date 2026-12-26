//! Session options (DESIGN §2.5, Kettu's `ConfigOption` as the base) and the
//! answers to setting them (§2.1 `set_option`, §16.1 `initial_options`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One option of the catalog: a selector or a toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub category: OptionCategory,
    #[serde(flatten)]
    pub kind: OptionKind,
    /// When a change takes effect; ConnectionShell schedules it accordingly.
    pub apply: OptionApply,
    /// The choice the agent recommends (Codex `model/list` `isDefault`, ACP
    /// `session/options`' fresh-session value): the "Recommended" chip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// A change that was asked for and hasn't taken effect yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingValue>,
    /// Where the current value comes from.
    pub value_source: ValueSource,
    /// Why the option can't be changed right now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<DisabledReason>,
    /// For a thought-level option: the levels each model choice allows, by
    /// the model choice's `value`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_levels: BTreeMap<String, Vec<String>>,
}

/// Open: unknown reads as [`OptionCategory::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum OptionCategory {
    Mode,
    Model,
    ThoughtLevel,
    ModelConfig,
    /// ACP's `speed` category (§16.5).
    Speed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OptionKind {
    Select {
        /// The current choice's `value`; absent when none is known yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        choices: Vec<ConfigChoice>,
    },
    Boolean {
        value: bool,
    },
}

/// One choice of a select option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Model choices: the resolved concrete model id (snapshot dates and
    /// context variants kept). Absent = an alias that couldn't be resolved,
    /// which never allows an automatic account switch (§5C).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Model choices: the context capacity in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionApply {
    /// Takes effect at once, even mid-turn.
    Live,
    /// Only between turns; a change made mid-turn waits.
    IdleOnly,
    /// Only for a new session.
    NewSession,
}

/// An option value: a select choice's `value` or a toggle's state.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OptionValue {
    Bool(bool),
    String(String),
}

/// A change waiting to take effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingValue {
    pub value: OptionValue,
    pub wait: PendingWait,
}

/// What a pending change waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingWait {
    /// The running turn to end.
    Turn,
    /// Background work to end.
    Background,
    /// The agent to restart.
    Restarting,
}

/// Where an option's current value comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueSource {
    /// The agent confirmed it.
    Applied,
    /// Sent, not yet confirmed.
    Dispatched,
    /// The agent reported it unprompted.
    Reported,
    /// The default for new sessions.
    Default,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Why an option is disabled. Open: unknown reads as
/// [`DisabledReason::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DisabledReason {
    AvailableAfterSessionStart,
    SetWhenSessionStarts,
    ModelsLoading,
    /// "Sign in to see available models" (§8A).
    SignInForModels,
    #[serde(other)]
    Other,
}

/// The agent's answer to one `set_option`, sorted by what it proves (mirrors
/// the existing `connection::SetterOutcome`). Headless callers read it to know
/// whether their own request took effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SetterOutcome {
    /// The answer names the value now in effect.
    Confirmed { current: OptionValue },
    /// The agent took it but didn't say what took effect.
    Accepted,
    /// Nothing was sent.
    NotExecuted,
    /// The agent refused.
    Refused { message: String },
}

/// An option to apply when a session opens (`new_session` / `load_session` /
/// `resume_session`, §16.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitialOption {
    pub id: String,
    pub value: OptionValue,
}

/// What became of one [`InitialOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitialOptionResult {
    pub id: String,
    pub outcome: InitialOptionOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InitialOptionOutcome {
    /// The session started with it.
    Confirmed,
    /// The agent silently ignored it.
    NotExecuted,
}
