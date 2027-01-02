use sea_orm_migration::prelude::*;

/// Of a message: its sender had not read the receiver's last one yet.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let add = "ALTER TABLE collab_message ADD COLUMN crossed boolean NOT NULL DEFAULT FALSE";
        manager.get_connection().execute_unprepared(add).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let drop = "ALTER TABLE collab_message DROP COLUMN crossed";
        manager.get_connection().execute_unprepared(drop).await?;
        Ok(())
    }
}
