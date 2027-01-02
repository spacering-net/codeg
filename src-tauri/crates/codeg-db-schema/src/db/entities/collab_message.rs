use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// What an agent is started for.
    #[sea_orm(string_value = "task")]
    Task,
    /// From one agent to another.
    #[sea_orm(string_value = "message")]
    Message,
    /// How a run came out.
    #[sea_orm(string_value = "report")]
    Report,
    /// Codeg's word on what happened to an agent or a message.
    #[sea_orm(string_value = "notice")]
    Notice,
    /// The user's answer to a question the agent asked.
    #[sea_orm(string_value = "answer")]
    Answer,
}

impl MessageKind {
    /// Somebody waits for it, and it only tells: heard twice does no harm,
    /// not heard leaves them waiting. The others ask for work.
    pub fn only_tells(self) -> bool {
        matches!(self, Self::Report | Self::Notice | Self::Answer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum MessageState {
    #[sea_orm(string_value = "pending")]
    Pending,
    /// On its way under `delivery_id`; written before it goes out.
    #[sea_orm(string_value = "sending")]
    Sending,
    #[sea_orm(string_value = "delivered")]
    Delivered,
    /// It goes nowhere any more ([`Dropped`]).
    #[sea_orm(string_value = "dropped")]
    Dropped,
}

impl MessageState {
    pub const OPEN: [Self; 2] = [Self::Pending, Self::Sending];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum Dropped {
    /// The agent certainly never got it.
    #[sea_orm(string_value = "not_delivered")]
    NotDelivered,
    /// Nobody can tell whether it did.
    #[sea_orm(string_value = "unknown")]
    Unknown,
}

/// How a delivery goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// It begins a turn.
    #[sea_orm(string_value = "turn")]
    Turn,
    /// Into the running turn.
    #[sea_orm(string_value = "steer")]
    Steer,
    /// Handed out by `check_user_feedback`.
    #[sea_orm(string_value = "pull")]
    Pull,
    /// As the result of the tool call that asked.
    #[sea_orm(string_value = "tool_result")]
    ToolResult,
}

/// A message to an agent, from another, from Codeg or the user's answer.
/// Written only by `collab_service`; goes with the conversation it is to. See
/// `m20261231_000002_agent_collab`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "collab_message")]
pub struct Model {
    /// In the order they were written.
    #[sea_orm(primary_key)]
    pub id: i32,
    pub root_id: i32,
    /// `None`: Codeg itself, or the user.
    pub from_id: Option<i32>,
    pub to_id: i32,
    pub kind: MessageKind,
    #[sea_orm(column_type = "Text")]
    pub body: String,
    /// The sender's `stop_epoch` as it was written: stopped since, it isn't
    /// told what became of it.
    pub from_epoch: i32,
    /// The run it was written in, when the sender is an agent beside the
    /// receiver: what comes of it is that run's (`collab_run.asked_in`).
    #[sea_orm(column_type = "Text", nullable)]
    pub asked_in: Option<String>,
    /// On a notice: the conversation it is about; `None` when that is the one
    /// it is to.
    pub about_id: Option<i32>,
    /// On a report: the run it is of. On a task or a message: the run it
    /// began or joined, once delivered.
    #[sea_orm(column_type = "Text", nullable)]
    pub run_id: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub question_id: Option<String>,
    pub state: MessageState,
    pub dropped: Option<Dropped>,
    /// The delivery it goes out in, several of them together maybe.
    #[sea_orm(column_type = "Text", nullable)]
    pub delivery_id: Option<String>,
    /// The one before, that nobody knows arrived ([`Self::again`]).
    #[sea_orm(column_type = "Text", nullable)]
    pub lost_delivery_id: Option<String>,
    pub channel: Option<Channel>,
    /// The receiver's `stop_epoch` as it was claimed.
    pub epoch: i32,
    /// It may have been received before.
    pub again: bool,
    /// As it was written, its sender had not read the last message of the one
    /// it is to.
    pub crossed: bool,
    pub created_at: DateTimeUtc,
    pub settled_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
