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

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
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
}
