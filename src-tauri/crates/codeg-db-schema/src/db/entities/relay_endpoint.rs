use sea_orm::entity::prelude::*;

/// A self-hosted relay this Host connects to (`m20261216_000001_relay`). The
/// SpaceRing-hosted relay has no row: it is one switch in `app_metadata`
/// (`relay_srn_enabled`). The relay's access key is not stored here but in
/// the system keyring, as the secret `relay-key:<id>`; removing a relay
/// deletes its row.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "relay_endpoint")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The name shown in the relay list.
    #[sea_orm(column_type = "Text")]
    pub name: String,
    /// The relay's normalized origin (`https://relay.example.com`); a relay
    /// is in the list once.
    #[sea_orm(unique, column_type = "Text")]
    pub url: String,
    pub enabled: bool,
    /// Place in the relay list, ascending.
    pub position: i32,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
