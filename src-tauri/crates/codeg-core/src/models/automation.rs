use chrono::{DateTime, Utc};
use codeg_protocol::agent::AgentInstanceId;
use serde::{Deserialize, Serialize};

pub use crate::db::entities::automation::{IsolationMode, TriggerKind};
pub use crate::db::entities::automation_run::AutomationRunStatus;
pub use codeg_protocol::models::automation::*;

/// A saved, schedulable, replayable composer launch. Wire form mirrors
/// `src/lib/types.ts` (`Automation`).
#[derive(Debug, Clone, Serialize)]
pub struct AutomationInfo {
    pub id: i32,
    pub name: String,
    pub enabled: bool,
    pub trigger_kind: TriggerKind,
    pub cron: Option<String>,
    pub timezone: String,
    pub next_run_at: Option<DateTime<Utc>>,
    pub agent_type: String,
    /// The instance of `agent_type` it runs on: `agent_type` itself (its
    /// default instance) unless an added one was picked; `None` when
    /// `agent_type` names no agent codeg knows.
    pub agent_instance: Option<AgentInstanceId>,
    pub root_folder_id: Option<i32>,
    pub isolation: IsolationMode,
    pub branch: Option<String>,
    pub is_remote_branch: bool,
    /// Opaque captured composer snapshot (see `AutomationConfig`); replayed
    /// wholesale at fire, never queried.
    pub config: serde_json::Value,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_run_status: Option<String>,
    pub last_run_conversation_id: Option<i32>,
    pub unseen_failures: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One launch+settle of an automation. Wire form mirrors `AutomationRun` in
/// `types.ts`. `connection_id` is intentionally omitted (internal correlation).
#[derive(Debug, Clone, Serialize)]
pub struct AutomationRunInfo {
    pub id: i32,
    pub automation_id: i32,
    pub status: AutomationRunStatus,
    pub trigger: String,
    pub scheduled_for: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub conversation_id: Option<i32>,
    pub worktree_folder_id: Option<i32>,
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    pub summary: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Full create/update payload — the editor loads the whole automation and saves
/// it back wholesale (a "saved composer" has no partial-patch semantics).
#[derive(Debug, Clone, Deserialize)]
pub struct AutomationDraft {
    pub name: String,
    pub enabled: bool,
    pub trigger_kind: TriggerKind,
    pub cron: Option<String>,
    pub timezone: String,
    pub agent_type: String,
    /// The instance of `agent_type` to run on (`<agent_type>@<slug>`, or the
    /// bare `<agent_type>` for its default one). Absent: an update keeps the
    /// instance the automation has while `agent_type` stays the same; a new
    /// automation, or one moved to another agent, is on the default.
    #[serde(default)]
    pub agent_instance: Option<AgentInstanceId>,
    pub root_folder_id: Option<i32>,
    pub isolation: IsolationMode,
    pub branch: Option<String>,
    pub is_remote_branch: bool,
    pub config: serde_json::Value,
}

/// The structured shape stored inside `automation.config`. Kept tolerant
/// (`#[serde(default)]`) so an older/newer snapshot still deserializes; the fire
/// path reads `action` + `prompt_blocks` + `mode_id` + `config_values`, the
/// rest is display.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutomationConfig {
    #[serde(default)]
    pub action: AutomationAction,
    #[serde(default)]
    pub prompt_blocks: Vec<serde_json::Value>,
    #[serde(default)]
    pub display_text: String,
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub config_values: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub label_snapshot: Option<serde_json::Value>,
}
