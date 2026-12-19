use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Stamps `turn_ended_at` whenever a turn ends: the row leaves `in_progress`
/// for `pending_review` or `cancelled`, whoever wrote it and however — the
/// status service, an entity saved directly, a conditional `update_many`.
/// Server clock, Unix milliseconds. Each stamp is strictly later than the
/// last one on the row, so a clock that steps back never makes a new turn
/// look as if it was already read.
///
/// Fires on `UPDATE OF status` only, so its own update (of `turn_ended_at`)
/// does not fire it again; SQLite does not run triggers recursively anyway.
const CREATE_TRIGGER: &str = r#"CREATE TRIGGER IF NOT EXISTS conversation_turn_ended
AFTER UPDATE OF status ON conversation
WHEN OLD.status = 'in_progress' AND NEW.status IN ('pending_review', 'cancelled')
BEGIN
  UPDATE conversation
     SET turn_ended_at = MAX(
       COALESCE(turn_ended_at, 0) + 1,
       CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
     )
   WHERE id = NEW.id;
END"#;

const DROP_TRIGGER: &str = "DROP TRIGGER IF EXISTS conversation_turn_ended";

/// For the inbox's unseen finished turns (`list_unread_finished` and its
/// count): live top-level rows by when their latest turn ended. `parent_id`
/// leads so the query's `parent_id IS NULL` is a seek here — with
/// `turn_ended_at` alone the planner takes `idx_conversation_parent_id`
/// instead and walks every top-level row.
const CREATE_TURN_ENDED_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "idx_conversation_turn_ended" ON "conversation" ("parent_id", "turn_ended_at") WHERE "deleted_at" IS NULL"#;

const DROP_TURN_ENDED_INDEX: &str = r#"DROP INDEX IF EXISTS "idx_conversation_turn_ended""#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Read state is a watermark: `turn_ended_at` is when the latest turn
        // ended, `read_through_at` the `turn_ended_at` of the latest turn the
        // user has seen. Unread ⟺ turn_ended_at IS NOT NULL AND
        // (read_through_at IS NULL OR read_through_at < turn_ended_at).
        // Neither is backfilled: every conversation from before has no turn
        // end on record, so it reads as read, and turns unread the next time
        // one of its turns ends. Integer milliseconds, not a DateTime: the
        // trigger writes it, a client echoes it back, and both must compare
        // equal to the bit.
        manager
            .alter_table(
                Table::alter()
                    .table(Conversation::Table)
                    .add_column(ColumnDef::new(Conversation::TurnEndedAt).big_integer().null())
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Conversation::Table)
                    .add_column(
                        ColumnDef::new(Conversation::ReadThroughAt)
                            .big_integer()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .get_connection()
            .execute_unprepared(CREATE_TRIGGER)
            .await?;
        manager
            .get_connection()
            .execute_unprepared(CREATE_TURN_ENDED_INDEX)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(DROP_TURN_ENDED_INDEX)
            .await?;
        manager
            .get_connection()
            .execute_unprepared(DROP_TRIGGER)
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Conversation::Table)
                    .drop_column(Conversation::ReadThroughAt)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Conversation::Table)
                    .drop_column(Conversation::TurnEndedAt)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum Conversation {
    Table,
    TurnEndedAt,
    ReadThroughAt,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, EntityTrait, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::entities::conversation;
    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    async fn turn_ended_at(conn: &sea_orm::DatabaseConnection, id: i32) -> Option<i64> {
        conversation::Entity::find_by_id(id)
            .one(conn)
            .await
            .expect("row decodes")
            .expect("row exists")
            .turn_ended_at
    }

    async fn set_status(conn: &sea_orm::DatabaseConnection, id: i32, status: &str) {
        conn.execute_raw(sql(&format!(
            "UPDATE conversation SET status = '{status}' WHERE id = {id}"
        )))
        .await
        .expect("status write");
    }

    /// A conversation from before reads back read, and the trigger stamps
    /// only a turn's end.
    #[tokio::test]
    async fn legacy_rows_read_back_read_and_only_a_turn_end_is_stamped() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let migrations = <Migrator as MigratorTrait>::migrations();
        let idx = migrations
            .iter()
            .position(|m| m.name().contains("conversation_read_state"))
            .expect("migration is registered");
        Migrator::up(&conn, Some(idx as u32))
            .await
            .expect("legacy migrations");
        conn.execute_raw(sql(
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/tmp/repo', '2026-10-01 00:00:00', '2026-10-01 00:00:00', \
              '2026-10-01 00:00:00')",
        ))
        .await
        .expect("legacy folder");
        conn.execute_raw(sql(
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, created_at, updated_at) VALUES \
             (7, 1, 0, 'codex', 'pending_review', 'regular', 1, \
              '2026-10-01 00:00:00', '2026-10-01 00:00:00')",
        ))
        .await
        .expect("legacy row");

        Migrator::up(&conn, None)
            .await
            .expect("the read state migration");

        let row = conversation::Entity::find_by_id(7)
            .one(&conn)
            .await
            .expect("row decodes")
            .expect("row exists");
        assert_eq!(row.turn_ended_at, None);
        assert_eq!(row.read_through_at, None);
        assert!(
            conn.query_one_raw(sql("SELECT 1 FROM sqlite_master WHERE type = 'index' \
                 AND name = 'idx_conversation_turn_ended'"))
                .await
                .expect("schema query")
                .is_some(),
            "the inbox index is created"
        );

        // Not a turn end: from something other than in_progress, or into
        // something other than pending_review / cancelled.
        set_status(&conn, 7, "completed").await;
        set_status(&conn, 7, "cancelled").await;
        set_status(&conn, 7, "in_progress").await;
        set_status(&conn, 7, "completed").await;
        assert_eq!(turn_ended_at(&conn, 7).await, None);

        // A turn ends.
        set_status(&conn, 7, "in_progress").await;
        set_status(&conn, 7, "pending_review").await;
        let first = turn_ended_at(&conn, 7).await.expect("stamped");
        assert!(first > 1_700_000_000_000, "unix ms, got {first}");

        // Another field written alone leaves it be.
        conn.execute_raw(sql("UPDATE conversation SET title = 't' WHERE id = 7"))
            .await
            .expect("title write");
        assert_eq!(turn_ended_at(&conn, 7).await, Some(first));

        // The next end is strictly later, even within the same millisecond
        // or with a clock that stepped back.
        conn.execute_raw(sql(
            "UPDATE conversation SET turn_ended_at = 99999999999999 WHERE id = 7",
        ))
        .await
        .expect("a stamp from the future");
        set_status(&conn, 7, "in_progress").await;
        set_status(&conn, 7, "cancelled").await;
        assert_eq!(turn_ended_at(&conn, 7).await, Some(100_000_000_000_000));
    }
}
