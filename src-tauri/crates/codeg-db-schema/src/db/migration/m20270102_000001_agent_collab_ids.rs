use sea_orm_migration::prelude::*;

/// Agents are told apart by the id of their conversation alone: no names, and a
/// run reports to whoever started the agent, no list of who hears of it.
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
        run(
            manager,
            &[
                "DROP INDEX IF EXISTS idx_collab_session_name",
                "ALTER TABLE collab_session DROP COLUMN name",
                "ALTER TABLE collab_session DROP COLUMN name_key",
                "ALTER TABLE collab_session DROP COLUMN title",
                "ALTER TABLE collab_session ADD COLUMN deleting boolean NOT NULL DEFAULT FALSE",
                "ALTER TABLE collab_run DROP COLUMN recipients",
                "ALTER TABLE collab_run ADD COLUMN asked_in text",
                "CREATE INDEX IF NOT EXISTS idx_collab_run_asked_in \
                 ON collab_run (asked_in) WHERE asked_in IS NOT NULL",
                "ALTER TABLE collab_message DROP COLUMN about",
                "ALTER TABLE collab_message ADD COLUMN about_id integer",
                "ALTER TABLE collab_message ADD COLUMN from_epoch integer NOT NULL DEFAULT 0",
                "ALTER TABLE collab_message ADD COLUMN asked_in text",
            ],
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(
            manager,
            &[
                "ALTER TABLE collab_message DROP COLUMN asked_in",
                "ALTER TABLE collab_message DROP COLUMN from_epoch",
                "ALTER TABLE collab_message DROP COLUMN about_id",
                "ALTER TABLE collab_message ADD COLUMN about text",
                "DROP INDEX IF EXISTS idx_collab_run_asked_in",
                "ALTER TABLE collab_run DROP COLUMN asked_in",
                "ALTER TABLE collab_run ADD COLUMN recipients text NOT NULL DEFAULT '[]'",
                "ALTER TABLE collab_session DROP COLUMN deleting",
                "ALTER TABLE collab_session ADD COLUMN title text",
                "ALTER TABLE collab_session ADD COLUMN name_key text",
                "ALTER TABLE collab_session ADD COLUMN name text",
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_collab_session_name \
                 ON collab_session (root_id, name_key)",
            ],
        )
        .await
    }
}

async fn run(manager: &SchemaManager<'_>, statements: &[&str]) -> Result<(), DbErr> {
    for statement in statements {
        manager.get_connection().execute_unprepared(statement).await?;
    }
    Ok(())
}
