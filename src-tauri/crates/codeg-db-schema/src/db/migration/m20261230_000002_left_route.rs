use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// A start that is cut off in it leaves nothing behind for the next one to
    /// stumble over.
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Where the session a conversation leaves had its last turn: whether it goes
        // on there later depends on it.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::FromRoute).text())
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::FromRoute)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}

#[derive(DeriveIden)]
enum ConversationInstanceMove {
    Table,
    FromRoute,
}
