use sea_orm_migration::prelude::*;

/// The whole conversation can go along to a source that keeps its sessions in
/// another folder.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationSource::Table)
                    // Picked with the source for the next message. What was
                    // picked before this column was without it.
                    .add_column(
                        ColumnDef::new(ConversationSource::NextKeepAll)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationSource::Table)
                    .drop_column(ConversationSource::NextKeepAll)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum ConversationSource {
    Table,
    NextKeepAll,
}
