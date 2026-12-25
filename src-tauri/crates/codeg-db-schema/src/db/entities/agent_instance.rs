use sea_orm::entity::prelude::*;

/// An instance added to an agent kind: one more account (DESIGN §5). The
/// kind's default instance is its `agent_setting` row and has no row here.
///
/// Deleting an instance tombstones it (`removed_at`): the row stays with its
/// home, so its conversations stay readable and its id is never used again.
/// See `m20261222_000001_agent_instances`; written only by
/// `agent_instance_service`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "agent_instance")]
pub struct Model {
    /// The `AgentInstanceId`: `<agent_type>@<slug>` (a CHECK keeps it so).
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub id: String,
    /// The kind, its wire form (`claude_code`, `custom:<id>`) — plain, like
    /// `conversation.agent_type`, not JSON-quoted like `agent_setting`'s.
    #[sea_orm(column_type = "Text")]
    pub agent_type: String,
    #[sea_orm(column_type = "Text")]
    pub slug: String,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub color: Option<String>,
    /// `AccountMode`'s wire form: `separate_folder`, `share_history` or
    /// `preset`.
    #[sea_orm(column_type = "Text")]
    pub account_mode: String,
    /// The home directory exactly as the user gave it, never resolved (the
    /// keychain entry of a Claude home is keyed by the literal path). `None`:
    /// a directory Codeg makes for it (`agent-homes/<id>`), or, for a preset,
    /// the directory of the instance it shares with.
    #[sea_orm(column_type = "Text", nullable)]
    pub home_dir: Option<String>,
    /// `share_history` / `preset`: the `AgentInstanceId` it shares history or
    /// its directory with (a bare kind for the default instance). `None` for
    /// `separate_folder`.
    #[sea_orm(column_type = "Text", nullable)]
    pub share_with: Option<String>,
    /// JSON object: the env overlaid on the kind's, stored as the kind row's
    /// own env is (`agent_setting.env_json`).
    #[sea_orm(column_type = "Text", nullable)]
    pub env_json: Option<String>,
    /// JSON object: env name → keyring id of its value. Never a value.
    #[sea_orm(column_type = "Text", nullable)]
    pub secret_refs_json: Option<String>,
    /// The model provider it is bound to, as `agent_setting` stores one.
    pub model_provider_id: Option<i32>,
    #[sea_orm(column_type = "Text", nullable)]
    pub model_provider_protocol: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub model_provider_model: Option<String>,
    pub enabled: bool,
    /// "Use as a backup account" for usage-limit switching (§5C).
    pub use_as_backup: bool,
    /// Its place in its kind's Accounts list (and backup order), shared
    /// with `agent_setting.backup_order` of the default instance.
    pub backup_order: i32,
    /// JSON: the defaults a new session on it starts with.
    #[sea_orm(column_type = "Text", nullable)]
    pub defaults_json: Option<String>,
    /// JSON array of model ids.
    #[sea_orm(column_type = "Text", nullable)]
    pub favorite_models_json: Option<String>,
    /// New conversations on it start pinned ("Stay on this account").
    pub instance_pinned_default: bool,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub removed_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
