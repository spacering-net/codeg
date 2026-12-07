use sea_orm::entity::prelude::*;

/// One value an extension stored through the host API's `storage/*` methods
/// (extensions plan §6.2), one row per (instance, key). The instance is the
/// namespace, taken from the calling runtime's authenticated identity, never
/// from the request; a local development link (`dev:acme.board`) has its own,
/// apart from the installed extension's (`acme.board`).
///
/// The limits — a value at most 256 KB, an instance at most 5 MB in all,
/// both in bytes of `value` — are checked by the writer (the gateway's
/// storage methods) inside the write's transaction. Uninstalling an
/// extension deletes its instance's rows. See `m20261207_000001_extensions`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "extension_storage")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// `InstanceId`'s display form: `<publisher>.<name>`, or
    /// `dev:<publisher>.<name>` for a local development link.
    #[sea_orm(column_type = "Text")]
    pub instance_id: String,
    #[sea_orm(column_type = "Text")]
    pub key: String,
    /// The stored JSON value, as text.
    #[sea_orm(column_type = "Text")]
    pub value: String,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
