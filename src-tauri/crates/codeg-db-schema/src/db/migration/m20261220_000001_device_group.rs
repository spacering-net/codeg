use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `device_group` on both device tables: the Codeg app on one phone reaches
/// this computer both through a relay (`relay_device`) and directly
/// (`direct_device`), and the rows of that phone share a group id. The
/// device lists show a group as one device, and removing any member removes
/// the others too, so a phone taken off the list keeps no second way in.
/// Null for a device that is the only one of its phone (every row from
/// before).
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(DirectDevice::Table)
                    .add_column(ColumnDef::new(DirectDevice::DeviceGroup).text().null())
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(RelayDevice::Table)
                    .add_column(ColumnDef::new(RelayDevice::DeviceGroup).text().null())
                    .to_owned(),
            )
            .await?;
        // Removing a device looks its group's other members up.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_direct_device_group")
                    .table(DirectDevice::Table)
                    .col(DirectDevice::DeviceGroup)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_relay_device_group")
                    .table(RelayDevice::Table)
                    .col(RelayDevice::DeviceGroup)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .if_exists()
                    .name("idx_relay_device_group")
                    .table(RelayDevice::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_index(
                Index::drop()
                    .if_exists()
                    .name("idx_direct_device_group")
                    .table(DirectDevice::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(RelayDevice::Table)
                    .drop_column(RelayDevice::DeviceGroup)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(DirectDevice::Table)
                    .drop_column(DirectDevice::DeviceGroup)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum DirectDevice {
    Table,
    DeviceGroup,
}

#[derive(DeriveIden)]
enum RelayDevice {
    Table,
    DeviceGroup,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, EntityTrait, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::entities::{direct_device, relay_device};
    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    /// Devices from before come through without a group.
    #[tokio::test]
    async fn devices_from_before_have_no_group() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let migrations = <Migrator as MigratorTrait>::migrations();
        let idx = migrations
            .iter()
            .position(|m| m.name().contains("device_group"))
            .expect("migration is registered");
        Migrator::up(&conn, Some(idx as u32))
            .await
            .expect("earlier migrations");
        conn.execute_raw(sql(
            "INSERT INTO direct_device (id, name, user_agent, token_hash, created_at, \
             inactive_hours, counted_hour) VALUES \
             (1, 'Phone', 'UA', 'hash', '2026-12-01 00:00:00', 0, 0)",
        ))
        .await
        .expect("a direct device from before");
        conn.execute_raw(sql(
            "INSERT INTO relay_device (id, name, user_agent, noise_pk, tag, token_hash, \
             created_at, inactive_hours, counted_hour) VALUES \
             (1, 'Phone', 'UA', 'pk', 'tag', 'hash', '2026-12-01 00:00:00', 0, 0)",
        ))
        .await
        .expect("a relay device from before");

        Migrator::up(&conn, None)
            .await
            .expect("the group migration");

        let direct = direct_device::Entity::find_by_id(1)
            .one(&conn)
            .await
            .expect("row decodes")
            .expect("row exists");
        assert_eq!(direct.device_group, None);
        let relay = relay_device::Entity::find_by_id(1)
            .one(&conn)
            .await
            .expect("row decodes")
            .expect("row exists");
        assert_eq!(relay.device_group, None);
    }
}
