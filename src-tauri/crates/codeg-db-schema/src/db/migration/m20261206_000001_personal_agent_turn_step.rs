//! Where a timeline row stands in the turn that was running when it was
//! written: the turn's reply row (`turn_reply_id`) and the step the turn was
//! on (`turn_step`), so the page lays a turn's texts and the cards written
//! during it out in the order they came. A reply row names itself
//! (`turn_reply_id` = its own id): a turn laid out that way. Written once,
//! when the row is; rows from before have neither and are laid out as they
//! always were.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for column in [
            PersonalAgentTimeline::TurnReplyId,
            PersonalAgentTimeline::TurnStep,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(PersonalAgentTimeline::Table)
                        .add_column(ColumnDef::new(column).integer().null())
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for column in [
            PersonalAgentTimeline::TurnReplyId,
            PersonalAgentTimeline::TurnStep,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(PersonalAgentTimeline::Table)
                        .drop_column(column)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

#[derive(DeriveIden, Clone, Copy)]
enum PersonalAgentTimeline {
    Table,
    TurnReplyId,
    TurnStep,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    /// A row from before keeps no place in a turn: both columns empty.
    #[tokio::test]
    async fn rows_from_before_have_no_turn_place() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let idx = <Migrator as MigratorTrait>::migrations()
            .iter()
            .position(|m| {
                m.name()
                    .contains("m20261206_000001_personal_agent_turn_step")
            })
            .expect("migration is registered");
        Migrator::up(&conn, Some(idx as u32))
            .await
            .expect("released");
        conn.execute_unprepared(
            "INSERT INTO personal_agent_timeline (id, kind, body, created_at, updated_at, bot_id) \
             VALUES (7, 'owner', 'hi', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z', 1)",
        )
        .await
        .expect("row");
        Migrator::up(&conn, None).await.expect("upgrade");
        let row = conn
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT turn_reply_id IS NULL AND turn_step IS NULL FROM personal_agent_timeline WHERE id = 7"
                    .to_owned(),
            ))
            .await
            .expect("query")
            .expect("row");
        assert!(row.try_get_by_index::<bool>(0).expect("flag"));
    }
}
