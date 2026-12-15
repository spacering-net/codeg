use sea_orm::entity::prelude::*;

/// A device (phone, browser) paired with this Host through a relay
/// (`m20261216_000001_relay`). The Host tells every relay the devices'
/// `(tag, token_hash)` so the relay can admit a returning device without
/// asking the Host; the Host itself admits it by its Noise static key.
/// Removing a device deletes its row.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "relay_device")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The name shown in the device list (the device's own, or the user's).
    #[sea_orm(column_type = "Text")]
    pub name: String,
    /// The user agent the device sent when it paired.
    #[sea_orm(column_type = "Text")]
    pub user_agent: String,
    /// The device's Noise static public key, base64url without padding.
    #[sea_orm(unique, column_type = "Text")]
    pub noise_pk: String,
    /// The random id the device presents to a relay when it reconnects.
    #[sea_orm(unique, column_type = "Text")]
    pub tag: String,
    /// Base64url SHA-256 of the device's reconnect token; the token itself
    /// is never stored.
    #[sea_orm(column_type = "Text")]
    pub token_hash: String,
    /// When the device paired.
    pub created_at: DateTimeUtc,
    /// When a connection of the device was last accepted; none if never
    /// since pairing.
    pub last_seen_at: Option<DateTimeUtc>,
    /// The relay that connection came through (`srn`, `own-<id>`).
    #[sea_orm(column_type = "Text", nullable)]
    pub last_relay_id: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
