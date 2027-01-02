use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Its agent is being started, and hasn't got the task yet.
    #[sea_orm(string_value = "starting")]
    Starting,
    #[sea_orm(string_value = "running")]
    Running,
    /// Its turn ended, and agents it started still work.
    #[sea_orm(string_value = "waiting_for_agents")]
    WaitingForAgents,
    #[sea_orm(string_value = "completed")]
    Completed,
    #[sea_orm(string_value = "failed")]
    Failed,
    #[sea_orm(string_value = "stopped")]
    Stopped,
}

impl RunState {
    pub const OPEN: [Self; 3] = [Self::Starting, Self::Running, Self::WaitingForAgents];

    pub fn is_open(self) -> bool {
        Self::OPEN.contains(&self)
    }
}

/// One thing an agent was asked to do, from the message that asked for it to
/// its report. An agent has at most one open. Written only by
/// `collab_service`; goes with its conversation. See
/// `m20261231_000002_agent_collab`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "collab_run")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub id: String,
    pub conversation_id: i32,
    pub root_id: i32,
    pub state: RunState,
    /// The task or message it began with.
    #[sea_orm(column_type = "Text")]
    pub request: String,
    /// The run of the agent beside it whose message began this one: that one
    /// isn't through before this is. Its report goes to its parent all the same.
    #[sea_orm(column_type = "Text", nullable)]
    pub asked_in: Option<String>,
    /// The user wrote to the agent while it ran.
    pub user_spoke: bool,
    /// It was told once to go on after requests nobody answered.
    pub nudged: bool,
    /// The tool calls its turns have finished so far.
    pub steps: i32,
    /// What its last turn said.
    #[sea_orm(column_type = "Text", nullable)]
    pub reply: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub error: Option<String>,
    /// `StoppedBy`'s wire form.
    #[sea_orm(column_type = "Text", nullable)]
    pub stopped_by: Option<String>,
    /// JSON `[String]`: what nobody approved in time.
    #[sea_orm(column_type = "Text", nullable)]
    pub denied: Option<String>,
    pub created_at: DateTimeUtc,
    /// Since when it is in `state`.
    pub state_at: DateTimeUtc,
    pub ended_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
