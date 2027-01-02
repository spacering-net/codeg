use sea_orm::entity::prelude::*;

/// A conversation as one of a tree of agents: the one that started the others,
/// and each it (or one of those) started. A row for the root is written with
/// its first agent's. Written only by `collab_service`; goes with its
/// conversation. See `m20261231_000002_agent_collab` and
/// `m20270102_000001_agent_collab_ids`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "collab_session")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    /// Its own id for the root.
    pub root_id: i32,
    /// `None` for the root.
    pub parent_id: Option<i32>,
    /// 0 for the root.
    pub depth: i32,
    /// What it was started for.
    #[sea_orm(column_type = "Text", nullable)]
    pub task: Option<String>,
    /// The settings the user named for it (`model=…&effort=…`).
    #[sea_orm(column_type = "Text", nullable)]
    pub options: Option<String>,
    /// The commit its own worktree began at; empty until that is made, `None`
    /// when it works in none.
    #[sea_orm(column_type = "Text", nullable)]
    pub worktree_base: Option<String>,
    /// The branch that is made with it, its name fixed from the start.
    #[sea_orm(column_type = "Text", nullable)]
    pub worktree_branch: Option<String>,
    /// The user stopped it, and hasn't said to go on.
    pub paused_at: Option<DateTimeUtc>,
    /// One up with every stop: what was decided before it is void.
    pub stop_epoch: i32,
    /// Its conversation is being deleted: nothing is told to it any more.
    pub deleting: bool,
    /// On the root: the runtime that runs the tree (`runtimes`).
    #[sea_orm(column_type = "Text", nullable)]
    pub owner: Option<String>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
