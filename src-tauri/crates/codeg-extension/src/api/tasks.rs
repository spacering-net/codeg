//! `tasks/*`: the board's tasks (`tasks:read`, `tasks:write`).
//!
//! The gateway (stream M2) fills them from `codeg-work/commands/work_task.rs`
//! (`work_task_list_core`, `work_task_get_core`, `work_task_create_core`,
//! `work_task_start_core`, `work_task_cancel_core`,
//! `work_task_add_note_core`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `tasks/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListTasksParams {
    /// Only the tasks of this workspace folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Also list archived tasks (default: no).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_archived: bool,
    /// Page size, 1 to 200 (default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<u32>,
    /// The `nextCursor` of the previous page; omit for the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One page of `tasks/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskList {
    /// The tasks, in the board's order.
    pub tasks: Vec<Task>,
    /// Pass it as `cursor` for the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Params of `tasks/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GetTaskParams {
    /// The task's id.
    pub id: String,
}

/// A board task: a work order an agent runs in its own git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    /// The task's id.
    pub id: String,
    /// The workspace folder it belongs to.
    pub folder_id: String,
    /// Its title.
    pub title: String,
    /// Its work order, as text.
    pub prompt: String,
    /// Where it stands.
    pub status: TaskStatus,
    /// The agent that runs (or ran) it, when one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The conversation of its current run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The folder of its worktree, once created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_folder_id: Option<String>,
    /// The branch its worktree started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The branch its work is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_branch: Option<String>,
    /// Why it failed (status `failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    /// The agent's summary of the result, once it finished a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    /// Files changed by its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_changed: Option<u32>,
    /// Lines added by its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u32>,
    /// Lines removed by its work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u32>,
    /// When it is planned to start (Unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<i64>,
    /// Whether it is archived.
    pub archived: bool,
    /// When it was created (Unix epoch milliseconds).
    pub created_at: i64,
    /// When it last changed (Unix epoch milliseconds).
    pub updated_at: i64,
    /// When its current run started (Unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// When it finished (Unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

/// Where a board task stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    /// Waiting in the to-do column.
    Todo,
    /// Claimed, waiting for a free slot.
    Queued,
    /// Setting up: worktree, the folder's init command, starting the agent.
    Preparing,
    /// The agent is working.
    Running,
    /// The agent waits for an answer (a question, a permission, a plan).
    AwaitingInput,
    /// The agent finished; waiting for the user to accept, return or drop
    /// it.
    Review,
    /// Its work is being merged.
    Merging,
    /// Done.
    Done,
    /// Failed.
    Failed,
    /// Cancelled; it can be queued again.
    Cancelled,
}

impl TaskStatus {
    /// The status for Codeg's stored value (`todo`, `queued`, `preparing`,
    /// `running`, `awaiting_input`, `review`, `merging`, `done`, `failed`,
    /// `canceled`); `None` for anything else.
    pub fn from_internal(value: &str) -> Option<Self> {
        match value {
            "todo" => Some(Self::Todo),
            "queued" => Some(Self::Queued),
            "preparing" => Some(Self::Preparing),
            "running" => Some(Self::Running),
            "awaiting_input" => Some(Self::AwaitingInput),
            "review" => Some(Self::Review),
            "merging" => Some(Self::Merging),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            "canceled" | "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Whether the task is being worked on: queued, preparing, running,
    /// awaiting input or merging.
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Preparing | Self::Running | Self::AwaitingInput | Self::Merging
        )
    }
}

/// Params of `tasks/create`. The task lands in the to-do column; call
/// `tasks/start` to run it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskParams {
    /// The workspace folder (a git repository) the task works in.
    pub folder_id: String,
    /// Its title.
    pub title: String,
    /// Its work order: the prompt the agent gets.
    pub prompt: String,
    /// The agent to run it with; omitted = the folder's task settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The model, as the agent names it; omitted = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The agent mode; omitted = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The branch its worktree starts from and its work lands on; omitted =
    /// whatever the folder has checked out when the task starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

/// Params of `tasks/start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StartTaskParams {
    /// The task's id.
    pub id: String,
}

/// Params of `tasks/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CancelTaskParams {
    /// The task's id.
    pub id: String,
    /// Why, shown on the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Params of `tasks/addNote`: a note for the next run of a task waiting to
/// run again (to do, or queued). The next run gives it to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AddTaskNoteParams {
    /// The task's id.
    pub id: String,
    /// The note.
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tasks_status_maps_every_internal_value() {
        let cases = [
            ("todo", TaskStatus::Todo, "todo"),
            ("queued", TaskStatus::Queued, "queued"),
            ("preparing", TaskStatus::Preparing, "preparing"),
            ("running", TaskStatus::Running, "running"),
            ("awaiting_input", TaskStatus::AwaitingInput, "awaitingInput"),
            ("review", TaskStatus::Review, "review"),
            ("merging", TaskStatus::Merging, "merging"),
            ("done", TaskStatus::Done, "done"),
            ("failed", TaskStatus::Failed, "failed"),
            ("canceled", TaskStatus::Cancelled, "cancelled"),
        ];
        for (internal, status, wire) in cases {
            assert_eq!(TaskStatus::from_internal(internal), Some(status));
            assert_eq!(
                serde_json::to_value(status).expect("serialize"),
                json!(wire)
            );
        }
        assert_eq!(TaskStatus::from_internal("archived"), None);
        assert!(TaskStatus::AwaitingInput.is_active());
        assert!(!TaskStatus::Review.is_active());
    }

    #[test]
    fn tasks_list_params_omit_defaults() {
        let params = ListTasksParams::default();
        assert_eq!(serde_json::to_value(&params).expect("serialize"), json!({}));
        let read: ListTasksParams = serde_json::from_value(json!({
            "folderId": "2",
            "includeArchived": true,
            "limit": 10
        }))
        .expect("deserialize");
        assert!(read.include_archived);
        assert_eq!(read.folder_id.as_deref(), Some("2"));
    }
}
