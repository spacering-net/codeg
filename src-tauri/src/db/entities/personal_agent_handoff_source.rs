use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// What holds a handoff bundle: a message handed on to another assistant, or
/// a dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum HolderKind {
    #[sea_orm(string_value = "message")]
    Message,
    #[sea_orm(string_value = "dispatch")]
    Dispatch,
}

/// What one source of a bundle is, which says how much it counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// The owner's own words, as they typed them: the requirement.
    #[sea_orm(string_value = "owner")]
    Owner,
    /// An assistant's reply or result, or a row a card wrote for the owner:
    /// context only.
    #[sea_orm(string_value = "assistant")]
    Assistant,
    /// An assistant's notes on handing it on: understanding or suggestions.
    #[sea_orm(string_value = "relay_note")]
    RelayNote,
    /// What codeg itself has the work do (a plan's step, a routine, a pull
    /// request to fix), with where it came from.
    #[sea_orm(string_value = "contract")]
    Contract,
    /// Data from outside (CI logs, conflicts, review comments): not
    /// instructions.
    #[sea_orm(string_value = "external")]
    External,
    /// What an assistant took up on its own, with nothing to answer to.
    #[sea_orm(string_value = "initiative")]
    Initiative,
}

/// One source of a handoff bundle: an input, as it was, in the bundle of a
/// message or a dispatch, from the version it joined at.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "personal_agent_handoff_source")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub holder_kind: HolderKind,
    pub holder_id: i32,
    /// Its place in the bundle.
    pub seq: i32,
    /// The bundle's version it joined at: 1 for a message's and for a
    /// dispatch's first; each addition to a dispatch one more.
    pub version: i32,
    pub kind: SourceKind,
    /// `owner`, `bot:<id>` or `codeg`.
    #[sea_orm(column_type = "Text")]
    pub author: String,
    /// Where it came from (`#83`, `m4`, `e12`, `plan:3/step:2`, …); one
    /// holder has each once.
    #[sea_orm(column_type = "Text")]
    pub input_ref: String,
    #[sea_orm(column_type = "Text")]
    pub body: String,
    /// JSON `PromptInputBlock[]`: its attachments.
    #[sea_orm(column_type = "Text", nullable)]
    pub blocks: Option<String>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
