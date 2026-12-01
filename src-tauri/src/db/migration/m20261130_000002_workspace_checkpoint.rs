use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(WorkspaceCheckpoint::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::ConversationId)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::FolderId)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::TurnIndex)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::ClientMessageId)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::AgentMessageId)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::PromptPreview)
                            .text()
                            .not_null()
                            .default(""),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::WorkspacePath)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::TreeHash)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WorkspaceCheckpoint::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_workspace_checkpoint_conversation_id")
                            .from(
                                WorkspaceCheckpoint::Table,
                                WorkspaceCheckpoint::ConversationId,
                            )
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_workspace_checkpoint_conv_turn")
                    .table(WorkspaceCheckpoint::Table)
                    .col(WorkspaceCheckpoint::ConversationId)
                    .col(WorkspaceCheckpoint::TurnIndex)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(WorkspaceCheckpoint::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum WorkspaceCheckpoint {
    Table,
    Id,
    ConversationId,
    FolderId,
    TurnIndex,
    ClientMessageId,
    AgentMessageId,
    PromptPreview,
    WorkspacePath,
    TreeHash,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Conversation {
    Table,
    Id,
}
