//! `automations/*`: automations that send a prompt on a schedule or when run
//! by hand (`automations:read`, `automations:write`).
//!
//! The gateway (stream M2) fills them from `codeg/commands/automation.rs`
//! (`automation_list_core`, `automation_create_core`,
//! `automation_run_now_core`). `automations/runNow` waits until the agent
//! started and the prompt was sent, not for the turn to end; the run's end
//! arrives as the `automation.run.finished` event.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `automations/list`. No filters yet: send `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListAutomationsParams {}

/// Result of `automations/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutomationList {
    /// The automations.
    pub automations: Vec<Automation>,
}

/// An automation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Automation {
    /// The automation's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Whether its schedule is active.
    pub enabled: bool,
    /// How it is triggered.
    pub trigger: AutomationTrigger,
    /// Its cron expression (trigger `schedule`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// The IANA time zone its cron expression is read in.
    pub timezone: String,
    /// When it runs next (Unix epoch milliseconds), when scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<i64>,
    /// The agent each run uses.
    pub agent: String,
    /// The workspace folder each run works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Whether each run gets its own git worktree.
    pub isolation: AutomationIsolation,
    /// The branch runs start from, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// When it last ran (Unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    /// How its last run ended, or `running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<AutomationRunStatus>,
    /// The conversation of its last run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_conversation_id: Option<String>,
    /// When it was created (Unix epoch milliseconds).
    pub created_at: i64,
    /// When it last changed (Unix epoch milliseconds).
    pub updated_at: i64,
}

// How an automation is triggered (`schedule` or `manual`) and where its runs
// work (`worktree` or `shared`): the same types (and words) automation
// templates use in the manifest.
pub use crate::manifest::{AutomationIsolation, AutomationTrigger};

/// The trigger for Codeg's stored value (`schedule`, `manual`).
pub fn trigger_from_internal(value: &str) -> Option<AutomationTrigger> {
    match value {
        "schedule" => Some(AutomationTrigger::Schedule),
        "manual" => Some(AutomationTrigger::Manual),
        _ => None,
    }
}

/// The isolation for Codeg's stored value (`worktree_per_run`,
/// `shared_in_root`).
pub fn isolation_from_internal(value: &str) -> Option<AutomationIsolation> {
    match value {
        "worktree_per_run" => Some(AutomationIsolation::Worktree),
        "shared_in_root" => Some(AutomationIsolation::Shared),
        _ => None,
    }
}

/// How an automation run stands or ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AutomationRunStatus {
    /// Still running.
    Running,
    /// The turn ended normally.
    Succeeded,
    /// It failed to start, or its turn failed.
    Failed,
    /// It was cancelled.
    Cancelled,
    /// It did not run: the previous run was still going.
    Skipped,
}

impl AutomationRunStatus {
    /// The status for Codeg's stored value (`running`, `succeeded`,
    /// `failed`, `cancelled`, `skipped`).
    pub fn from_internal(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

/// Params of `automations/create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateAutomationParams {
    /// Its name.
    pub name: String,
    /// The prompt each run sends.
    pub prompt: String,
    /// The agent each run uses.
    pub agent: String,
    /// The workspace folder each run works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Run on this schedule; omitted = run only by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<AutomationSchedule>,
    /// Where runs work; omitted = `worktree`, a fresh git worktree per run
    /// (the folder must be a git repository; use `shared` otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<AutomationIsolation>,
    /// The branch runs start from; omitted = the folder's current branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether the schedule starts active; omitted = `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// The model, as the agent names it; omitted = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The agent mode; omitted = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// When a scheduled automation runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutomationSchedule {
    /// A five-field cron expression, e.g. `0 9 * * 1-5`.
    pub cron: String,
    /// The IANA time zone it is read in; omitted = the backend's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

/// Params of `automations/runNow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunAutomationParams {
    /// The automation's id.
    pub id: String,
}

/// Result of `automations/runNow`: the run started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunAutomationResult {
    /// The run's id, as `automation.run.started` and
    /// `automation.run.finished` report it.
    pub run_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn automations_enums_map_internal_values() {
        assert_eq!(
            trigger_from_internal("schedule"),
            Some(AutomationTrigger::Schedule)
        );
        assert_eq!(trigger_from_internal("cron"), None);
        for isolation in [AutomationIsolation::Worktree, AutomationIsolation::Shared] {
            assert_eq!(
                isolation_from_internal(isolation.isolation()),
                Some(isolation)
            );
        }
        assert_eq!(
            serde_json::to_value(AutomationIsolation::Worktree).expect("serialize"),
            json!("worktree")
        );
        for (internal, status) in [
            ("running", AutomationRunStatus::Running),
            ("succeeded", AutomationRunStatus::Succeeded),
            ("failed", AutomationRunStatus::Failed),
            ("cancelled", AutomationRunStatus::Cancelled),
            ("skipped", AutomationRunStatus::Skipped),
        ] {
            assert_eq!(AutomationRunStatus::from_internal(internal), Some(status));
            assert_eq!(
                serde_json::to_value(status).expect("serialize"),
                json!(internal)
            );
        }
        assert_eq!(AutomationRunStatus::from_internal("queued"), None);
    }

    #[test]
    fn automations_create_params_wire_form() {
        let params: CreateAutomationParams = serde_json::from_value(json!({
            "name": "Nightly triage",
            "prompt": "Triage new issues",
            "agent": "codex",
            "folderId": "3",
            "schedule": { "cron": "0 2 * * *", "timezone": "Asia/Shanghai" },
            "isolation": "shared"
        }))
        .expect("deserialize");
        assert_eq!(
            params.schedule,
            Some(AutomationSchedule {
                cron: "0 2 * * *".to_owned(),
                timezone: Some("Asia/Shanghai".to_owned()),
            })
        );
        assert_eq!(params.isolation, Some(AutomationIsolation::Shared));
        assert_eq!(params.enabled, None);
    }
}
