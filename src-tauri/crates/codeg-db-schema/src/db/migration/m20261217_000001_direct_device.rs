use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // direct_device: the browsers that use direct access, each with its
        // own token. The shared access token is only exchanged for one of
        // these, so a single browser can be revoked without logging out the
        // others. Only a hash of the device token is kept. A new table: the
        // browsers already holding the shared token exchange it on their next
        // load, nothing here needs converting.
        manager
            .create_table(
                Table::create()
                    .table(DirectDevice::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(DirectDevice::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(DirectDevice::Name).text().not_null())
                    .col(ColumnDef::new(DirectDevice::UserAgent).text().not_null())
                    // Base64url SHA-256 of the device token.
                    .col(ColumnDef::new(DirectDevice::TokenHash).text().not_null())
                    .col(
                        ColumnDef::new(DirectDevice::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DirectDevice::LastSeenAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // Hours this computer ran with direct access on while the
                    // browser stayed away; a request zeroes it, and the
                    // device is removed at 90 days' worth. Counting only the
                    // hours the computer was up keeps one that was off for
                    // months from dropping every browser when it comes back.
                    .col(
                        ColumnDef::new(DirectDevice::InactiveHours)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    // The last hour (since the Unix epoch) counted into
                    // `inactive_hours`, so two runtimes scanning in the same
                    // hour count it once.
                    .col(
                        ColumnDef::new(DirectDevice::CountedHour)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;
        // Every request with a device token looks its hash up; a hash names
        // one device.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_direct_device_token_hash")
                    .table(DirectDevice::Table)
                    .col(DirectDevice::TokenHash)
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(DirectDevice::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum DirectDevice {
    Table,
    Id,
    Name,
    UserAgent,
    TokenHash,
    CreatedAt,
    LastSeenAt,
    InactiveHours,
    CountedHour,
}
