use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Newer upstream migrations and the account compatibility marker sort after the
// previous handoff marker. Keep all earlier migration IDs registered and place
// this marker last so releases and account-only builds reject backups carrying
// handoff schema tables.
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
