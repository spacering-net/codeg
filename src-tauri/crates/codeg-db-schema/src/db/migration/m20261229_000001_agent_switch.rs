use sea_orm_migration::prelude::*;

/// A conversation can go on with another agent.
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
        // What another agent, picked for the next message, starts with (JSON,
        // `SwitchStart`).
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationSource::Table)
                    .add_column(ColumnDef::new(ConversationSource::NextSettings).text())
                    .to_owned(),
            )
            .await?;
        // The background work the user agreed ends with the switch, by name (JSON).
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationSource::Table)
                    .add_column(ColumnDef::new(ConversationSource::NextStopsWork).text())
                    .to_owned(),
            )
            .await?;
        // The mode and options the conversation was left with (JSON,
        // `ConversationSelection`), for when it comes back.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::FromSelection).text())
                    .to_owned(),
            )
            .await?;
        // The same of what the agent it goes to was opened with, for when the move
        // is committed.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::ToSelection).text())
                    .to_owned(),
            )
            .await?;
        // The id of the last item the session it leaves had: the end of its
        // segment, whatever is written into that session later. NULL on rows
        // from before: the segment is all of the session.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::FromEnd).text())
                    .to_owned(),
            )
            .await?;
        // The id of the item after which the opened segment begins in its
        // session; NULL: at the session's start.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::ToStart).text())
                    .to_owned(),
            )
            .await?;
        // The message that carries the handoff, and the id it is sent under
        // (`sent_prompt`), while the move is pending.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::FirstMessage).text())
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::FirstMessageId).text())
                    .to_owned(),
            )
            .await?;
        // What the user wrote, where an extension made that message of it.
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .add_column(ColumnDef::new(ConversationInstanceMove::FirstWritten).text())
                    .to_owned(),
            )
            .await?;
        // The agent a turn ran on, once its conversation has left that agent;
        // NULL: the conversation's.
        manager
            .alter_table(
                Table::alter()
                    .table(TokenUsageTurn::Table)
                    .add_column(ColumnDef::new(TokenUsageTurn::AgentType).text())
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(TokenUsageTurn::Table)
                    .drop_column(TokenUsageTurn::AgentType)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::FirstWritten)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::FirstMessageId)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::FirstMessage)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::ToStart)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::FromEnd)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::ToSelection)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationInstanceMove::Table)
                    .drop_column(ConversationInstanceMove::FromSelection)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationSource::Table)
                    .drop_column(ConversationSource::NextStopsWork)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(ConversationSource::Table)
                    .drop_column(ConversationSource::NextSettings)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}

#[derive(DeriveIden)]
enum ConversationSource {
    Table,
    NextSettings,
    NextStopsWork,
}

#[derive(DeriveIden)]
enum ConversationInstanceMove {
    Table,
    FromSelection,
    ToSelection,
    FromEnd,
    ToStart,
    FirstMessage,
    FirstMessageId,
    FirstWritten,
}

#[derive(DeriveIden)]
enum TokenUsageTurn {
    Table,
    AgentType,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    /// The next start goes on from a migration that broke off.
    #[tokio::test]
    async fn runs_again_after_it_broke_off_halfway() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let before = Migrator::migrations()
            .iter()
            .position(|m| m.name().contains("agent_switch"))
            .expect("migration is registered");
        Migrator::up(&conn, Some(before as u32))
            .await
            .expect("legacy migrations");

        // Its last step finds no table.
        conn.execute_unprepared("ALTER TABLE token_usage_turn RENAME TO away")
            .await
            .expect("rename");
        Migrator::up(&conn, None).await.expect_err("no such table");
        conn.execute_unprepared("ALTER TABLE away RENAME TO token_usage_turn")
            .await
            .expect("rename back");

        Migrator::up(&conn, None).await.expect("the next start");
    }
}
