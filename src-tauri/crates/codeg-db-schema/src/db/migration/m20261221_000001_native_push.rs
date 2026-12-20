use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `native_push_subscription`: the Codeg mobile app's push subscription on
/// one phone, sent through Codeg's push gateway rather than a browser's push
/// service. One row per phone, made by whichever of its devices subscribed:
/// a device paired through a relay (`relay_device_id`) or a direct-access
/// device (`direct_device_id`), exactly one of the two. A new table beside
/// `relay_push_subscription`, whose `device_id` is a NOT NULL reference to
/// `relay_device` that SQLite cannot relax without rebuilding the released
/// table. Removing the device removes its subscription.
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(NativePushSubscription::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(NativePushSubscription::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::RelayDeviceId)
                            .integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::DirectDeviceId)
                            .integer()
                            .null(),
                    )
                    // `apns` or `fcm`, for display only.
                    .col(
                        ColumnDef::new(NativePushSubscription::Platform)
                            .text()
                            .not_null(),
                    )
                    // The gateway's sealed token for the phone (`h1.…`).
                    .col(
                        ColumnDef::new(NativePushSubscription::Handle)
                            .text()
                            .not_null(),
                    )
                    // Base64url of the app's P-256 key and auth secret for
                    // this computer.
                    .col(
                        ColumnDef::new(NativePushSubscription::P256dh)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::Auth)
                            .text()
                            .not_null(),
                    )
                    // JSON array of the event names to push.
                    .col(
                        ColumnDef::new(NativePushSubscription::Events)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::HideContent)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::LastOkAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // The gateway's status or the network error of the last
                    // failed push.
                    .col(
                        ColumnDef::new(NativePushSubscription::LastError)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(NativePushSubscription::LastErrorAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // Set when the gateway said the phone's token is gone
                    // (410): nothing is sent to it until the app subscribes
                    // again.
                    .col(
                        ColumnDef::new(NativePushSubscription::ExpiredAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // The device the subscription came in through: one of
                    // the two, never both, never neither.
                    .check(Expr::cust(
                        "(relay_device_id IS NULL) <> (direct_device_id IS NULL)",
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_native_push_subscription_relay_device_id")
                            .from(
                                NativePushSubscription::Table,
                                NativePushSubscription::RelayDeviceId,
                            )
                            .to(RelayDevice::Table, RelayDevice::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_native_push_subscription_direct_device_id")
                            .from(
                                NativePushSubscription::Table,
                                NativePushSubscription::DirectDeviceId,
                            )
                            .to(DirectDevice::Table, DirectDevice::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        // One row per device (SQLite lets any number of NULLs through).
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_native_push_subscription_relay_device_id")
                    .table(NativePushSubscription::Table)
                    .col(NativePushSubscription::RelayDeviceId)
                    .unique()
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_native_push_subscription_direct_device_id")
                    .table(NativePushSubscription::Table)
                    .col(NativePushSubscription::DirectDeviceId)
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(NativePushSubscription::Table)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum NativePushSubscription {
    Table,
    Id,
    RelayDeviceId,
    DirectDeviceId,
    Platform,
    Handle,
    #[sea_orm(iden = "p256dh")]
    P256dh,
    Auth,
    Events,
    HideContent,
    CreatedAt,
    LastOkAt,
    LastError,
    LastErrorAt,
    ExpiredAt,
}

#[derive(DeriveIden)]
enum RelayDevice {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum DirectDevice {
    Table,
    Id,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    async fn count(conn: &DatabaseConnection, query: &str) -> i64 {
        conn.query_one_raw(sql(query))
            .await
            .expect("query")
            .expect("a row")
            .try_get_by_index::<i64>(0)
            .expect("a count")
    }

    /// Codeg v0.56.0's last migration.
    const V0_56_0_LAST: &str = "m20261217_000001_direct_device";

    /// A v0.56.0 database: its migrations, a relay device with a Web Push
    /// subscription and a direct-access device.
    async fn v0_56_0_db() -> DatabaseConnection {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        conn.execute_raw(sql("PRAGMA foreign_keys=ON;"))
            .await
            .expect("foreign keys");
        let migrations = <Migrator as MigratorTrait>::migrations();
        let released = migrations
            .iter()
            .position(|m| m.name() == V0_56_0_LAST)
            .expect("v0.56.0's last migration is registered");
        Migrator::up(&conn, Some(released as u32 + 1))
            .await
            .expect("v0.56.0's migrations");
        conn.execute_raw(sql(
            "INSERT INTO relay_device (id, name, user_agent, noise_pk, tag, token_hash, \
             created_at, inactive_hours, counted_hour) VALUES \
             (1, 'Phone', 'UA', 'pk', 'tag', 'hash', '2026-12-01 00:00:00', 0, 0)",
        ))
        .await
        .expect("a relay device");
        conn.execute_raw(sql(
            "INSERT INTO relay_push_subscription (id, device_id, endpoint, p256dh, auth, \
             events, hide_content, created_at) VALUES \
             (1, 1, 'https://fcm.googleapis.com/x', 'p', 'a', '[]', 0, '2026-12-01 00:00:00')",
        ))
        .await
        .expect("its Web Push subscription");
        conn.execute_raw(sql(
            "INSERT INTO direct_device (id, name, user_agent, token_hash, created_at, \
             inactive_hours, counted_hour) VALUES \
             (1, 'Phone', 'UA', 'hash', '2026-12-01 00:00:00', 0, 0)",
        ))
        .await
        .expect("a direct device");
        conn
    }

    fn native_row(relay: &str, direct: &str) -> String {
        format!(
            "INSERT INTO native_push_subscription (relay_device_id, direct_device_id, \
             platform, handle, p256dh, auth, events, hide_content, created_at) VALUES \
             ({relay}, {direct}, 'apns', 'h1.x', 'p', 'a', '[]', 0, '2026-12-21 00:00:00')"
        )
    }

    /// Upgrading a v0.56.0 database adds the table and leaves the devices
    /// and their Web Push subscription as they were.
    #[tokio::test]
    async fn a_v0_56_0_database_gains_the_table_and_keeps_its_rows() {
        let conn = v0_56_0_db().await;
        Migrator::up(&conn, None)
            .await
            .expect("the newer migrations");

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM relay_device").await, 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM direct_device").await, 1);
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM relay_push_subscription").await,
            1
        );
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM native_push_subscription").await,
            0
        );
        conn.execute_raw(sql(&native_row("NULL", "1")))
            .await
            .expect("a direct device's subscription");
    }

    /// Exactly one of the two devices, one row each, and gone with its
    /// device.
    #[tokio::test]
    async fn one_device_per_row_and_the_row_goes_with_it() {
        let conn = v0_56_0_db().await;
        Migrator::up(&conn, None)
            .await
            .expect("the newer migrations");

        assert!(conn
            .execute_raw(sql(&native_row("NULL", "NULL")))
            .await
            .is_err());
        assert!(conn.execute_raw(sql(&native_row("1", "1"))).await.is_err());
        conn.execute_raw(sql(&native_row("1", "NULL")))
            .await
            .expect("a relay device's subscription");
        conn.execute_raw(sql(&native_row("NULL", "1")))
            .await
            .expect("a direct device's subscription");
        // A second row for either device is refused.
        assert!(conn
            .execute_raw(sql(&native_row("1", "NULL")))
            .await
            .is_err());
        assert!(conn
            .execute_raw(sql(&native_row("NULL", "1")))
            .await
            .is_err());
        // A device that is not there is refused too.
        assert!(conn
            .execute_raw(sql(&native_row("9", "NULL")))
            .await
            .is_err());

        conn.execute_raw(sql("DELETE FROM relay_device WHERE id = 1"))
            .await
            .expect("remove the relay device");
        assert_eq!(
            count(
                &conn,
                "SELECT COUNT(*) FROM native_push_subscription WHERE relay_device_id IS NOT NULL"
            )
            .await,
            0
        );
        conn.execute_raw(sql("DELETE FROM direct_device WHERE id = 1"))
            .await
            .expect("remove the direct device");
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM native_push_subscription").await,
            0
        );
    }
}
