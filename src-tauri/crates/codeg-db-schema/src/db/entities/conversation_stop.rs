use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Where a stop stands. Whoever acts on one first moves it to `taken`, from
/// the state they read, and only acts when that worked: an answer on the
/// phone and one on the desktop, a timer and a cancel never both go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum StopState {
    /// The card asks the user.
    #[sea_orm(string_value = "asking")]
    Asking,
    /// Goes on by itself at `until`.
    #[sea_orm(string_value = "waiting")]
    Waiting,
    /// Someone is acting on it. Found at startup, it asks again: nothing is
    /// sent twice.
    #[sea_orm(string_value = "taken")]
    Taken,
}

/// A conversation that stopped because its source can't be used, until it
/// goes on; at most one row each. Gone once the turn that goes on produces
/// output, the user sends something else, or the work it belongs to ends.
/// Written only by `conversation_stop_service`; goes with its conversation.
/// See `m20261226_000001_sources`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_stop")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    /// The turn's attempt that stopped (`TurnRef`, `<turn>/<attempt>`): an
    /// answer names it, so one meant for an earlier stop does nothing.
    #[sea_orm(column_type = "Text")]
    pub attempt_id: String,
    /// The source it stopped on (`AgentInstanceId`).
    #[sea_orm(column_type = "Text")]
    pub instance: String,
    /// `OutReason`'s wire form.
    #[sea_orm(column_type = "Text")]
    pub reason: String,
    /// When the source is expected back; `None` = not known.
    pub until: Option<DateTimeUtc>,
    pub state: StopState,
    /// JSON `Failure`: what the agent said, for the card.
    #[sea_orm(column_type = "Text", nullable)]
    pub failure_json: Option<String>,
    /// JSON: the message that was on its way, with its attachments by
    /// reference.
    #[sea_orm(column_type = "Text", nullable)]
    pub input_json: Option<String>,
    /// JSON: whether the agent got the message, and whether it had begun to
    /// answer (`sources::stops`), so the verdict after a restart is
    /// the one before it.
    #[sea_orm(column_type = "Text", nullable)]
    pub evidence_json: Option<String>,
    /// JSON `StopOwner`: the automation run, board task or delegated work it
    /// belongs to.
    #[sea_orm(column_type = "Text", nullable)]
    pub task_ref_json: Option<String>,
    /// Nobody is there to ask.
    pub unattended: bool,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
