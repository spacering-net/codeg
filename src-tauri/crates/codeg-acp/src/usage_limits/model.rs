//! What the usage-limits page shows: one report per credential location.
//!
//! Every type here crosses to the frontend (`src/lib/types.ts` mirrors them),
//! so none of them may carry a token, a key or a credential fingerprint — the
//! fingerprint a report's data belongs to is kept beside it, in the service.

use chrono::{DateTime, Utc};
use codeg_protocol::agent::AgentInstanceId;
use serde::{Deserialize, Serialize};

use crate::models::agent::AgentType;

/// How often a source may be asked without the user asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshMode {
    /// On the page's interval while someone is looking.
    Auto,
    /// Only when the user presses refresh (Antigravity: every read refreshes
    /// the quota on Google's side).
    Manual,
}

/// One account's limits, as of its last read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageReport {
    /// `"{source}:{locator hash}"` — stable for as long as the credential
    /// location is.
    pub id: String,
    pub source: UsageSource,
    /// The provider's display name, for a model-provider report.
    pub provider_name: Option<String>,
    /// E-mail or account name, when the login says.
    pub account_label: Option<String>,
    /// "Max 5x" / "Plus" / "Coding Plan Lite".
    pub plan_label: Option<String>,
    /// The agents that use this credential location.
    pub agents: Vec<AgentType>,
    /// The sources whose credential this is: more than one when two lead to
    /// the same. A source no report names has no known usage.
    #[serde(default)]
    pub sources: Vec<AgentInstanceId>,
    pub state: UsageState,
    /// Last attempt, successful or not.
    pub checked_at: Option<DateTime<Utc>>,
    /// Last success.
    pub succeeded_at: Option<DateTime<Utc>>,
    /// Last figures that came from a session rather than a read.
    pub live_at: Option<DateTime<Utc>>,
    pub refresh: RefreshMode,
    /// Not asked again before this (a backoff, or the endpoint's own wait).
    pub retry_at: Option<DateTime<Utc>>,
    /// The minimum interval after the last read: not read before this either,
    /// a refresh pressed by hand included. Filled in when the snapshot is
    /// taken, so the page can say why a refresh did nothing.
    #[serde(default)]
    pub next_read_at: Option<DateTime<Utc>>,
    /// A read is running.
    pub fetching: bool,
    /// The latest times a session of this account was turned away by a
    /// limit, and the window each hit — a failed turn's own reset time (plan
    /// §8). Newest last, a few at most.
    pub rejections: Vec<LimitHit>,
    /// The extension and the source an extension's report comes from
    /// (`source` is [`UsageSource::Extension`]); absent for every built-in
    /// report, and then not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionUsageOrigin>,
}

/// Which extension's which usage source a report comes from (extensions plan
/// §8.5 "额度来源"): the frontend finds the source's title and icon by these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionUsageOrigin {
    /// The extension instance (`acme.usage`, or `dev:acme.usage`).
    pub instance: String,
    /// The source's id in its manifest's `usageSources`.
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitHit {
    /// The conversation whose turn was turned away: the reset line under a
    /// failed turn takes only its own conversation's rejection.
    pub conversation_id: Option<i32>,
    pub window_id: String,
    pub resets_at: Option<DateTime<Utc>>,
    pub at: DateTime<Utc>,
}

/// Where a report's figures come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    Claude,
    Codex,
    Antigravity,
    DeepSeek,
    Zhipu,
    MiniMax,
    OpenRouter,
    Kimi,
    Grok,
    Cursor,
    Gemini,
    #[serde(rename = "opencode")]
    OpenCode,
    Pi,
    /// An extension's usage source (`UsageReport::extension` says which).
    Extension,
}

impl UsageSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::DeepSeek => "deepseek",
            Self::Zhipu => "zhipu",
            Self::MiniMax => "minimax",
            Self::OpenRouter => "openrouter",
            Self::Kimi => "kimi",
            Self::Grok => "grok",
            Self::Cursor => "cursor",
            Self::Gemini => "gemini",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Extension => "extension",
        }
    }

    /// A model provider's balance rather than an agent's subscription.
    pub fn is_provider(self) -> bool {
        matches!(
            self,
            Self::DeepSeek | Self::Zhipu | Self::MiniMax | Self::OpenRouter
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UsageState {
    Available(UsageFigures),
    /// The last read failed; `last` holds the figures of the last success
    /// for the same credential, when there are any.
    Unavailable {
        problem: UsageProblem,
        last: Option<UsageFigures>,
    },
    /// A manual source nobody has asked yet, or a fresh location.
    NotFetched,
}

impl UsageState {
    /// The figures on show, current or kept from the last success.
    pub fn figures(&self) -> Option<&UsageFigures> {
        match self {
            Self::Available(figures) => Some(figures),
            Self::Unavailable { last, .. } => last.as_ref(),
            Self::NotFetched => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageFigures {
    pub windows: Vec<UsageWindow>,
    pub balances: Vec<UsageBalance>,
    /// Codex reset credits available (shown, never redeemed).
    pub reset_credits: Option<u32>,
}

impl UsageFigures {
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.balances.is_empty() && self.reset_credits.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Session,
    Weekly,
    Monthly,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// `five_hour` / `weekly` / `weekly_model:{name}` / `weekly_surface:{name}`
    /// / `monthly` / `monthly_spend` / `{vendor}:{bucket}`.
    pub id: String,
    pub kind: WindowKind,
    /// English fallback; the frontend translates by `id` / `kind` and keeps
    /// model and group names as they are.
    pub label: String,
    /// What the label is about beyond its kind ("Opus", "Gemini"), shown as is.
    pub scope_label: Option<String>,
    /// 0–100.
    pub used_percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
    pub duration_mins: Option<u32>,
    /// Non-empty when only these models draw on the window.
    pub model_scope: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "code", rename_all = "snake_case")]
pub enum BalanceUnit {
    Currency(String),
    Credits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageBalance {
    /// `balance:{currency}` / `spend_daily` / `extra_usage` / `credits` …
    pub id: String,
    pub label: String,
    pub unit: BalanceUnit,
    pub used: Option<f64>,
    pub remaining: Option<f64>,
    pub limit: Option<f64>,
    /// DeepSeek's split of the balance: topped up and granted.
    pub topped_up: Option<f64>,
    pub granted: Option<f64>,
}

impl UsageBalance {
    pub fn new(id: impl Into<String>, label: impl Into<String>, unit: BalanceUnit) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            unit,
            used: None,
            remaining: None,
            limit: None,
            topped_up: None,
            granted: None,
        }
    }
}

/// Why a read did not produce figures. Text inside comes from the vendor or
/// the CLI with tokens redacted; local paths are kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UsageProblem {
    /// No login found where the agent keeps it.
    NotSignedIn,
    /// The stored token has expired; running the agent once renews it.
    Expired {
        expires_at: Option<DateTime<Utc>>,
        refreshed_by: AgentType,
    },
    /// 401 / 403.
    Rejected { status: u16 },
    /// The usage endpoint itself said 429.
    RateLimited { until: DateTime<Utc> },
    /// Signed in, but there is no plan to measure (an API-key login, a
    /// provider account without a coding plan).
    NoSubscription { message: Option<String> },
    /// The CLI is too old to report usage.
    Outdated { min_version: String },
    /// Anything else.
    Failed { message: String },
}

/// Why an enabled agent has no report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotApplicable {
    /// Its env sends it through an API key or a gateway (`var` names it), or
    /// a file of its CLI does (`var` is the file).
    ApiKey { var: String },
    /// Bound to a model provider codeg has no balance endpoint for.
    ProviderWithoutBalance { provider_name: String },
    /// Bound to a provider whose key is empty: the key the agent uses is
    /// somewhere else.
    ProviderWithoutKey { provider_name: String },
    /// The provider's endpoint is not one a key may be sent to (§10).
    ProviderEndpointRefused { provider_name: String },
    /// No known usage endpoint.
    NoSource,
    /// The auth method on record cannot be read or is not a Google sign-in.
    UnknownAuth,
    /// The agent's home is moved in a way its usage command cannot follow.
    CustomHome { var: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentUsageStatus {
    /// Measured by `report_id`.
    Report {
        report_id: String,
    },
    NotApplicable {
        reason: NotApplicable,
    },
    /// The user switched usage reads off for this agent.
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentUsageRow {
    pub agent_type: AgentType,
    pub status: AgentUsageStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageLimitsSettings {
    /// Master switch.
    pub enabled: bool,
    /// Auto-refresh interval (5 / 10 / 15 / 30). Claude never goes below 15.
    pub interval_mins: u32,
    /// Agents whose credentials are not to be read.
    pub disabled_agents: Vec<AgentType>,
    /// The tightest windows in the status bar (plan §9.2). While it shows,
    /// it is someone looking: the figures refresh as on the page.
    pub status_bar: bool,
}

impl Default for UsageLimitsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_mins: 10,
            disabled_agents: Vec::new(),
            status_bar: true,
        }
    }
}

/// Everything the page draws, in one answer and in every event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsSnapshot {
    /// This process's run, so a client never compares revisions across a
    /// restart.
    pub generation: String,
    /// Rises with every snapshot: an answer that arrives after a newer event
    /// is older than what the client holds.
    pub revision: u64,
    pub settings: UsageLimitsSettings,
    pub reports: Vec<UsageReport>,
    pub agents: Vec<AgentUsageRow>,
}
