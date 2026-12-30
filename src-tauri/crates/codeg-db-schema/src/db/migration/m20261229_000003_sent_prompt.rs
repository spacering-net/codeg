use sea_orm_migration::prelude::*;

/// What became of the messages clients sent, for a client that didn't hear the
/// answer.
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
        manager
            .create_table(
                Table::create()
                    .table(SentPrompt::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(SentPrompt::ClientMessageId)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(SentPrompt::ConversationId)
                            .integer()
                            .not_null(),
                    )
                    // Written before the message goes to the agent.
                    .col(
                        ColumnDef::new(SentPrompt::SentAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    // When the agent had it.
                    .col(ColumnDef::new(SentPrompt::ConfirmedAt).timestamp_with_time_zone())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_sent_prompt_conversation")
                            .from(SentPrompt::Table, SentPrompt::ConversationId)
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_sent_prompt_sent_at")
                    .table(SentPrompt::Table)
                    .col(SentPrompt::SentAt)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(SentPrompt::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum SentPrompt {
    Table,
    ClientMessageId,
    ConversationId,
    SentAt,
    ConfirmedAt,
}

#[derive(DeriveIden)]
enum Conversation {
    Table,
    Id,
}
