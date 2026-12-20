use sea_orm::entity::prelude::*;

/// A browser that uses direct access with its own token
/// (`m20261217_000001_direct_device`). The shared access token is only
/// exchanged for one of these; removing the row revokes that browser alone.
/// Only a hash of the device token is kept.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "direct_device")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The name shown in the device list.
    #[sea_orm(column_type = "Text")]
    pub name: String,
    /// The user agent the browser sent when it registered.
    #[sea_orm(column_type = "Text")]
    pub user_agent: String,
    /// Base64url SHA-256 of the device token; the token itself is never
    /// stored.
    #[sea_orm(unique, column_type = "Text")]
    pub token_hash: String,
    /// When the browser registered.
    pub created_at: DateTimeUtc,
    /// When a request of the browser was last let in; none if never since
    /// registering.
    pub last_seen_at: Option<DateTimeUtc>,
    /// Hours this computer ran with direct access on while the browser
    /// stayed away; a request zeroes it. At 2160 (90 days) the device is
    /// removed.
    pub inactive_hours: i32,
    /// The last hour (since the Unix epoch) counted into `inactive_hours`.
    pub counted_hour: i64,
    /// The phone this device is one way in of: the Codeg app's relay device
    /// on the same phone shares it (`m20261220_000001_device_group`).
    /// Removing one member removes the group. None when the device is
    /// the only one of its phone.
    #[sea_orm(column_type = "Text", nullable)]
    pub device_group: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
