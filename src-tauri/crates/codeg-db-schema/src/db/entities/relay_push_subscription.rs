use sea_orm::entity::prelude::*;

/// The Web Push subscription of a device paired through a relay
/// (`m20261216_000001_relay`), one per device: subscribing again replaces
/// the row. Removing the device deletes it (foreign key cascade, and
/// explicitly by the service).
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "relay_push_subscription")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    #[sea_orm(unique)]
    pub device_id: i32,
    /// The push service URL the browser handed out.
    #[sea_orm(column_type = "Text")]
    pub endpoint: String,
    /// Base64url of the browser's P-256 public key (uncompressed point).
    #[sea_orm(column_type = "Text")]
    pub p256dh: String,
    /// Base64url of the browser's 16-byte auth secret.
    #[sea_orm(column_type = "Text")]
    pub auth: String,
    /// JSON array of the event names the device wants pushed.
    #[sea_orm(column_type = "Text")]
    pub events: String,
    /// Push only that something happened, not the conversation's title or
    /// agent.
    pub hide_content: bool,
    /// When the device subscribed (last replaced).
    pub created_at: DateTimeUtc,
    /// When the push service last accepted a push.
    pub last_ok_at: Option<DateTimeUtc>,
    /// The push service's status or the network error of the last failed
    /// push; cleared by the next accepted one.
    #[sea_orm(column_type = "Text", nullable)]
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTimeUtc>,
    /// When the push service said the subscription is gone (404/410);
    /// nothing is sent to an expired subscription until the device
    /// subscribes again.
    pub expired_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::relay_device::Entity",
        from = "Column::DeviceId",
        to = "super::relay_device::Column::Id",
        on_delete = "Cascade"
    )]
    RelayDevice,
}

impl Related<super::relay_device::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RelayDevice.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
