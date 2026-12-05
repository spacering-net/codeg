use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Newer upstream migrations (through personal-agent handoff) sort after the
// previous compatibility marker. Keep all earlier migration IDs registered and
// place this marker last so older releases and earlier account builds reject
// backups created on this schema.
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
