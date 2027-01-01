use sea_orm_migration::prelude::*;

/// Agents that start one another and talk to one another: who they are to each
/// other, what each works on, and every message between them. And the questions
/// an agent asked the user, which outlive the tool call that asked them.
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
                    .table(CollabSession::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(CollabSession::ConversationId)
                            .integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(CollabSession::RootId).integer().not_null())
                    .col(ColumnDef::new(CollabSession::ParentId).integer())
                    .col(
                        ColumnDef::new(CollabSession::Depth)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(CollabSession::Name).text())
                    // What names are compared by. NULL once the conversation is
                    // deleted: its name is free again.
                    .col(ColumnDef::new(CollabSession::NameKey).text())
                    .col(ColumnDef::new(CollabSession::Title).text())
                    .col(ColumnDef::new(CollabSession::Task).text())
                    .col(ColumnDef::new(CollabSession::Options).text())
                    .col(ColumnDef::new(CollabSession::WorktreeBase).text())
                    .col(ColumnDef::new(CollabSession::WorktreeBranch).text())
                    .col(ColumnDef::new(CollabSession::PausedAt).timestamp_with_time_zone())
                    .col(
                        ColumnDef::new(CollabSession::StopEpoch)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(CollabSession::Owner).text())
                    .col(
                        ColumnDef::new(CollabSession::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_collab_session_conversation")
                            .from(CollabSession::Table, CollabSession::ConversationId)
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        // NULLs are distinct to SQLite: only names in use are held to it.
        manager
            .create_index(
                Index::create()
                    .name("idx_collab_session_name")
                    .table(CollabSession::Table)
                    .col(CollabSession::RootId)
                    .col(CollabSession::NameKey)
                    .unique()
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_collab_session_parent")
                    .table(CollabSession::Table)
                    .col(CollabSession::ParentId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(CollabRun::Table)
                    .if_not_exists()
                    .col(ColumnDef::new(CollabRun::Id).text().not_null().primary_key())
                    .col(
                        ColumnDef::new(CollabRun::ConversationId)
                            .integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(CollabRun::RootId).integer().not_null())
                    .col(ColumnDef::new(CollabRun::State).text().not_null())
                    .col(ColumnDef::new(CollabRun::Request).text().not_null())
                    .col(ColumnDef::new(CollabRun::Recipients).text().not_null())
                    .col(
                        ColumnDef::new(CollabRun::UserSpoke)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(CollabRun::Nudged)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(CollabRun::Steps)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(CollabRun::Reply).text())
                    .col(ColumnDef::new(CollabRun::Error).text())
                    .col(ColumnDef::new(CollabRun::StoppedBy).text())
                    .col(ColumnDef::new(CollabRun::Denied).text())
                    .col(
                        ColumnDef::new(CollabRun::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(CollabRun::StateAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(ColumnDef::new(CollabRun::EndedAt).timestamp_with_time_zone())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_collab_run_conversation")
                            .from(CollabRun::Table, CollabRun::ConversationId)
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        // One conversation works on one thing at a time.
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_collab_run_open \
                 ON collab_run (conversation_id) \
                 WHERE state IN ('starting', 'running', 'waiting_for_agents')",
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_collab_run_root")
                    .table(CollabRun::Table)
                    .col(CollabRun::RootId)
                    .col(CollabRun::State)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(CollabMessage::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(CollabMessage::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(CollabMessage::RootId).integer().not_null())
                    .col(ColumnDef::new(CollabMessage::FromId).integer())
                    .col(ColumnDef::new(CollabMessage::ToId).integer().not_null())
                    .col(ColumnDef::new(CollabMessage::Kind).text().not_null())
                    .col(ColumnDef::new(CollabMessage::Body).text().not_null())
                    .col(ColumnDef::new(CollabMessage::About).text())
                    .col(ColumnDef::new(CollabMessage::RunId).text())
                    .col(ColumnDef::new(CollabMessage::QuestionId).text())
                    .col(ColumnDef::new(CollabMessage::State).text().not_null())
                    .col(ColumnDef::new(CollabMessage::Dropped).text())
                    .col(ColumnDef::new(CollabMessage::DeliveryId).text())
                    .col(ColumnDef::new(CollabMessage::LostDeliveryId).text())
                    .col(ColumnDef::new(CollabMessage::Channel).text())
                    .col(
                        ColumnDef::new(CollabMessage::Epoch)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    // It may have been received before.
                    .col(
                        ColumnDef::new(CollabMessage::Again)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(CollabMessage::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(ColumnDef::new(CollabMessage::SettledAt).timestamp_with_time_zone())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_collab_message_to")
                            .from(CollabMessage::Table, CollabMessage::ToId)
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        for index in [
            "CREATE INDEX IF NOT EXISTS idx_collab_message_inbox \
             ON collab_message (to_id, state)",
            "CREATE INDEX IF NOT EXISTS idx_collab_message_root \
             ON collab_message (root_id, state)",
            "CREATE INDEX IF NOT EXISTS idx_collab_message_delivery \
             ON collab_message (delivery_id)",
            "CREATE INDEX IF NOT EXISTS idx_collab_message_lost_delivery \
             ON collab_message (lost_delivery_id) WHERE lost_delivery_id IS NOT NULL",
            // A run reports once to each who hears of it, and a question is
            // answered once.
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_collab_message_report \
             ON collab_message (run_id, to_id) WHERE kind = 'report'",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_collab_message_answer \
             ON collab_message (question_id) WHERE question_id IS NOT NULL",
        ] {
            manager.get_connection().execute_unprepared(index).await?;
        }

        manager
            .create_table(
                Table::create()
                    .table(PendingQuestion::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(PendingQuestion::Id)
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(PendingQuestion::ConversationId)
                            .integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(PendingQuestion::State).text().not_null())
                    .col(ColumnDef::new(PendingQuestion::Questions).text().not_null())
                    .col(ColumnDef::new(PendingQuestion::Answer).text())
                    .col(ColumnDef::new(PendingQuestion::ForInput).text())
                    .col(
                        ColumnDef::new(PendingQuestion::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(ColumnDef::new(PendingQuestion::SettledAt).timestamp_with_time_zone())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_pending_question_conversation")
                            .from(PendingQuestion::Table, PendingQuestion::ConversationId)
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_pending_question_conversation")
                    .table(PendingQuestion::Table)
                    .col(PendingQuestion::ConversationId)
                    .col(PendingQuestion::State)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            Table::drop().table(PendingQuestion::Table).to_owned(),
            Table::drop().table(CollabMessage::Table).to_owned(),
            Table::drop().table(CollabRun::Table).to_owned(),
            Table::drop().table(CollabSession::Table).to_owned(),
        ] {
            manager.drop_table(table).await?;
        }
        Ok(())
    }
}

#[derive(DeriveIden)]
enum CollabSession {
    Table,
    ConversationId,
    RootId,
    ParentId,
    Depth,
    Name,
    NameKey,
    Title,
    Task,
    Options,
    WorktreeBase,
    WorktreeBranch,
    PausedAt,
    StopEpoch,
    Owner,
    CreatedAt,
}

#[derive(DeriveIden)]
enum CollabRun {
    Table,
    Id,
    ConversationId,
    RootId,
    State,
    Request,
    Recipients,
    UserSpoke,
    Nudged,
    Steps,
    Reply,
    Error,
    StoppedBy,
    Denied,
    CreatedAt,
    StateAt,
    EndedAt,
}

#[derive(DeriveIden)]
enum CollabMessage {
    Table,
    Id,
    RootId,
    FromId,
    ToId,
    Kind,
    Body,
    About,
    RunId,
    QuestionId,
    State,
    Dropped,
    DeliveryId,
    LostDeliveryId,
    Channel,
    Epoch,
    Again,
    CreatedAt,
    SettledAt,
}

#[derive(DeriveIden)]
enum PendingQuestion {
    Table,
    Id,
    ConversationId,
    State,
    Questions,
    Answer,
    ForInput,
    CreatedAt,
    SettledAt,
}

#[derive(DeriveIden)]
enum Conversation {
    Table,
    Id,
}
