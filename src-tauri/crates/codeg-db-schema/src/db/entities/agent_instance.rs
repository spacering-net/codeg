use sea_orm::entity::prelude::*;

/// One source of an agent kind: something it can run on (a login, a key of a
/// model provider, what its own CLI is set up with). The interface calls it
/// 「接入方式」.
///
/// The kind's own settings are the row whose id is the bare kind
/// (`source_type` `own`, no slug); a kind Codeg found nothing for has none.
/// Deleting a source tombstones it (`removed_at`): the row stays with its
/// home, so its conversations stay readable and its id is never used again.
/// See `m20261226_000001_sources`; written only by `agent_instance_service`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "agent_instance")]
pub struct Model {
    /// The `AgentInstanceId`: `<agent_type>` for the kind's own settings,
    /// `<agent_type>@<slug>` for any other (a CHECK keeps it so).
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub id: String,
    /// The kind, its wire form (`claude_code`, `custom:<id>`) — plain, like
    /// `conversation.agent_type`, not JSON-quoted like `agent_setting`'s.
    #[sea_orm(column_type = "Text")]
    pub agent_type: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub slug: Option<String>,
    /// `SourceType`'s wire form: `own`, `login`, `provider` or `built_in`.
    #[sea_orm(column_type = "Text")]
    pub source_type: String,
    /// The user's name for it; empty = shown by what it is (the account, the
    /// provider, the address).
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub color: Option<String>,
    pub enabled: bool,
    /// A sign-in under way: in no list until it succeeds, gone when it
    /// doesn't.
    pub pending: bool,
    /// Its place in its kind's list, which is also the order it is picked in.
    pub sort_order: i32,
    /// Picked without the user: for new sessions, when another one stops
    /// working, for background work. Off = only when the user picks it.
    pub auto_use: bool,
    /// The model a conversation goes on with here when this source doesn't
    /// have the one it was on; `None` = never moved here on its own then.
    #[sea_orm(column_type = "Text", nullable)]
    pub fallback_model: Option<String>,
    /// When a session last started on it ("take turns").
    pub last_started_at: Option<DateTimeUtc>,
    /// When the user last started a conversation on it, or picked it ("the
    /// last one used").
    pub last_chosen_at: Option<DateTimeUtc>,
    /// `AccountMode`'s wire form: `separate_folder`, `share_history` or
    /// `same_folder`. `None` for the kind's own settings.
    #[sea_orm(column_type = "Text", nullable)]
    pub account_mode: Option<String>,
    /// The home directory exactly as the user gave it, never resolved (the
    /// keychain entry of a Claude home is keyed by the literal path). `None`:
    /// a directory Codeg makes for it (`agent-homes/<id>`), or the directory
    /// of the source it shares one with.
    #[sea_orm(column_type = "Text", nullable)]
    pub home_dir: Option<String>,
    /// `share_history` / `same_folder`: the `AgentInstanceId` it shares
    /// history or its directory with; `None` = the kind's own.
    #[sea_orm(column_type = "Text", nullable)]
    pub share_with: Option<String>,
    /// JSON object: env overlaid on the kind's, stored like
    /// `agent_setting.env_json` (it may hold keys: never sent to a client as
    /// it is).
    #[sea_orm(column_type = "Text", nullable)]
    pub env_json: Option<String>,
    /// JSON object: env name → keyring id, never a value.
    #[sea_orm(column_type = "Text", nullable)]
    pub secret_refs_json: Option<String>,
    /// A `provider` source: the model provider it uses, the format it speaks
    /// to it in (`ProviderProtocol`), and the agent's own model settings for
    /// it (Claude's slot JSON, Codex's model config, a plain model id).
    pub model_provider_id: Option<i32>,
    #[sea_orm(column_type = "Text", nullable)]
    pub model_provider_protocol: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub model_provider_model: Option<String>,
    /// A `built_in` source: the provider's id as the CLI reports it.
    #[sea_orm(column_type = "Text", nullable)]
    pub native_provider: Option<String>,
    /// The model new sessions on it start with; `None` = the CLI's own.
    #[sea_orm(column_type = "Text", nullable)]
    pub default_model: Option<String>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub removed_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
