use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // relay_endpoint: the self-hosted relays this Host connects to, in
        // list order. The SpaceRing-hosted relay is not a row (its switch is
        // `relay_srn_enabled` in `app_metadata`), and a relay's access key is
        // kept in the system keyring, never here, so a database backup
        // carries no credential for it.
        manager
            .create_table(
                Table::create()
                    .table(RelayEndpoint::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RelayEndpoint::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(RelayEndpoint::Name).text().not_null())
                    // The normalized origin (`https://relay.example.com`).
                    .col(ColumnDef::new(RelayEndpoint::Url).text().not_null())
                    .col(
                        ColumnDef::new(RelayEndpoint::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(RelayEndpoint::Position)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(RelayEndpoint::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;
        // A relay is in the list once: the Host would log in to it twice
        // with the same identity, and each login would replace the other.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_relay_endpoint_url")
                    .table(RelayEndpoint::Table)
                    .col(RelayEndpoint::Url)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // relay_device: the devices paired through a relay. A device is found
        // by its Noise static key when it reconnects to the Host, and by its
        // tag when a relay admits it; each belongs to one device only. Only a
        // hash of the device's reconnect token is kept.
        manager
            .create_table(
                Table::create()
                    .table(RelayDevice::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RelayDevice::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(RelayDevice::Name).text().not_null())
                    .col(ColumnDef::new(RelayDevice::UserAgent).text().not_null())
                    // Base64url (no padding) of the device's Noise static key.
                    .col(ColumnDef::new(RelayDevice::NoisePk).text().not_null())
                    .col(ColumnDef::new(RelayDevice::Tag).text().not_null())
                    // Base64url SHA-256 of the reconnect token.
                    .col(ColumnDef::new(RelayDevice::TokenHash).text().not_null())
                    .col(
                        ColumnDef::new(RelayDevice::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RelayDevice::LastSeenAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // `srn` or `own-<relay_endpoint.id>`; no foreign key: it
                    // only says where the device was last seen, and a removed
                    // relay must not take the device with it.
                    .col(ColumnDef::new(RelayDevice::LastRelayId).text().null())
                    // Hours this Host ran with relay access on while the
                    // device stayed away; a connection zeroes it, and the
                    // device is removed at 90 days' worth. Counting only the
                    // hours the Host was up keeps a computer that was off for
                    // months from dropping every device when it comes back.
                    .col(
                        ColumnDef::new(RelayDevice::InactiveHours)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    // The last hour (since the Unix epoch) counted into
                    // `inactive_hours`, so two runtimes scanning in the same
                    // hour count it once.
                    .col(
                        ColumnDef::new(RelayDevice::CountedHour)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_relay_device_noise_pk")
                    .table(RelayDevice::Table)
                    .col(RelayDevice::NoisePk)
                    .unique()
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_relay_device_tag")
                    .table(RelayDevice::Table)
                    .col(RelayDevice::Tag)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // relay_push_subscription: the Web Push subscription of a paired
        // device, one per device (a new subscription replaces the old). The
        // push service's keys are the browser's, not a credential to this
        // Host. Removing the device removes its subscription.
        manager
            .create_table(
                Table::create()
                    .table(RelayPushSubscription::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RelayPushSubscription::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::DeviceId)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::Endpoint)
                            .text()
                            .not_null(),
                    )
                    // Base64url of the browser's P-256 key and auth secret.
                    .col(
                        ColumnDef::new(RelayPushSubscription::P256dh)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::Auth)
                            .text()
                            .not_null(),
                    )
                    // JSON array of the event names to push.
                    .col(
                        ColumnDef::new(RelayPushSubscription::Events)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::HideContent)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::LastOkAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // The push service's status or the network error of the
                    // last failed push.
                    .col(
                        ColumnDef::new(RelayPushSubscription::LastError)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(RelayPushSubscription::LastErrorAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    // Set when the push service said the subscription is gone
                    // (404/410): nothing is sent to it any more.
                    .col(
                        ColumnDef::new(RelayPushSubscription::ExpiredAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_relay_push_subscription_device_id")
                            .from(
                                RelayPushSubscription::Table,
                                RelayPushSubscription::DeviceId,
                            )
                            .to(RelayDevice::Table, RelayDevice::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_relay_push_subscription_device_id")
                    .table(RelayPushSubscription::Table)
                    .col(RelayPushSubscription::DeviceId)
                    .unique()
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(RelayPushSubscription::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(RelayDevice::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(RelayEndpoint::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum RelayEndpoint {
    Table,
    Id,
    Name,
    Url,
    Enabled,
    Position,
    CreatedAt,
}

#[derive(DeriveIden)]
enum RelayDevice {
    Table,
    Id,
    Name,
    UserAgent,
    NoisePk,
    Tag,
    TokenHash,
    CreatedAt,
    LastSeenAt,
    LastRelayId,
    InactiveHours,
    CountedHour,
}

#[derive(DeriveIden)]
enum RelayPushSubscription {
    Table,
    Id,
    DeviceId,
    Endpoint,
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
