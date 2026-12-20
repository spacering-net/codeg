use sea_orm::entity::prelude::*;

/// The Codeg mobile app's push subscription on one phone
/// (`m20261221_000001_native_push`), sent through Codeg's push gateway. One
/// row per phone: subscribing again from any of the phone's devices (its
/// device group) replaces it. Made by exactly one device, a relay device or
/// a direct-access device; removing that device deletes it (foreign key
/// cascade, and explicitly by the services).
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "native_push_subscription")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The relay device the app subscribed through; `None` when it was a
    /// direct-access device.
    #[sea_orm(unique)]
    pub relay_device_id: Option<i32>,
    /// The direct-access device the app subscribed through; `None` when it
    /// was a relay device.
    #[sea_orm(unique)]
    pub direct_device_id: Option<i32>,
    /// `apns` or `fcm`, for display only.
    #[sea_orm(column_type = "Text")]
    pub platform: String,
    /// The gateway's sealed token of the phone (`h1.…`).
    #[sea_orm(column_type = "Text")]
    pub handle: String,
    /// Base64url of the app's P-256 public key for this computer
    /// (uncompressed point).
    #[sea_orm(column_type = "Text")]
    pub p256dh: String,
    /// Base64url of the app's 16-byte auth secret for this computer.
    #[sea_orm(column_type = "Text")]
    pub auth: String,
    /// JSON array of the event names the phone wants pushed.
    #[sea_orm(column_type = "Text")]
    pub events: String,
    /// Push only that something happened, not the conversation's title or
    /// agent.
    pub hide_content: bool,
    /// When the app subscribed (last replaced).
    pub created_at: DateTimeUtc,
    /// When the gateway last accepted a push.
    pub last_ok_at: Option<DateTimeUtc>,
    /// The gateway's status or the network error of the last failed push;
    /// cleared by the next accepted one.
    #[sea_orm(column_type = "Text", nullable)]
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTimeUtc>,
    /// When the gateway said the phone's token is gone (410); nothing is
    /// sent until the app subscribes again.
    pub expired_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::relay_device::Entity",
        from = "Column::RelayDeviceId",
        to = "super::relay_device::Column::Id",
        on_delete = "Cascade"
    )]
    RelayDevice,
    #[sea_orm(
        belongs_to = "super::direct_device::Entity",
        from = "Column::DirectDeviceId",
        to = "super::direct_device::Column::Id",
        on_delete = "Cascade"
    )]
    DirectDevice,
}

impl Related<super::relay_device::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RelayDevice.def()
    }
}

impl Related<super::direct_device::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::DirectDevice.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
