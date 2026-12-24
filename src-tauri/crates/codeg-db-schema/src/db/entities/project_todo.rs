use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// A project's checklist: the paper-thin layer under the work-task board.
/// Checked off here, an item is gone from the list; dispatched as a board
/// task, the work happens in `work_task`. `blocked_by` holds todo ids whose
/// `done` gates this one (ids of deleted rows read as done, so removing a
/// blocker never strands what it blocked).
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "project_todo")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The project's root folder id — the same key project knowledge uses, so
    /// worktree folders share one list.
    pub project_id: i32,
    #[sea_orm(column_type = "Text")]
    pub text: String,
    pub done: bool,
    /// Position in the list, maintained by append and reorder only.
    pub sort_order: i32,
    /// Project-knowledge plan id (uuid as text) this item serves, if any. A
    /// dangling id renders as unlinked.
    pub plan_id: Option<String>,
    /// Todo ids whose `done` gates this one, as a JSON array — the same shape
    /// `personal_agent_plan_step::depends_on` uses.
    #[sea_orm(column_type = "Text")]
    pub blocked_by: String,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

impl Model {
    /// The items it waits for.
    pub fn blockers(&self) -> Vec<i32> {
        serde_json::from_str(&self.blocked_by).unwrap_or_default()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
