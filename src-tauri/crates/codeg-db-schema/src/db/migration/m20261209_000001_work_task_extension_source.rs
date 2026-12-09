use sea_orm::{ConnectionTrait, TransactionTrait};
use sea_orm_migration::prelude::*;

use super::m20261125_000001_personal_agent::add_column;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    // In one transaction, and each step skipped when it is done already: a
    // run cut short between the steps neither leaves half the change nor
    // fails on a column it added.
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        // A write first: the transaction holds the write lock from its start.
        txn.execute_unprepared("UPDATE seaql_migrations SET version = version WHERE 0")
            .await?;
        // The extension instance that created the task with `tasks/create`
        // (Jira extension plan §3): `InstanceId`'s display form (`acme.board`,
        // `dev:acme.board`), like `extension_timeline_items.instance_id`.
        // Written by the gateway at insert for every task an extension
        // creates, never by an extension itself and never afterwards. NULL =
        // not created by an extension. Deliberately apart from the forge
        // `source_kind`: that one means "from a forge" to the delivery, the
        // write-back and the folder move, and an extension's task is a plain
        // local task to all of them.
        add_column(&txn, "work_task", "ext_instance", "text NULL").await?;
        // JSON `{label, key, url?}`: what the extension said the task is
        // about (an issue key and its address), validated by the gateway.
        // Display only — "is this an extension's task" is `ext_instance`.
        add_column(&txn, "work_task", "ext_source", "text NULL").await?;
        // An extension lists the tasks it created.
        txn.execute_unprepared(
            r#"CREATE INDEX IF NOT EXISTS "idx_work_task_ext_instance" ON "work_task" ("ext_instance")"#,
        )
        .await?;
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .name("idx_work_task_ext_instance")
                    .table(WorkTask::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(WorkTask::Table)
                    .drop_column(WorkTask::ExtSource)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(WorkTask::Table)
                    .drop_column(WorkTask::ExtInstance)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum WorkTask {
    Table,
    ExtInstance,
    ExtSource,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    /// The two columns are there after the whole chain, a task from before
    /// reads them as NULL, and the instance column is indexed.
    #[tokio::test]
    async fn extension_source_migration_adds_nullable_columns() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        Migrator::up(&conn, None).await.expect("migrations");
        conn.execute_raw(sql(
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/tmp/repo', '2026-12-01 00:00:00', '2026-12-01 00:00:00', \
              '2026-12-01 00:00:00')",
        ))
        .await
        .expect("folder");
        conn.execute_raw(sql(
            "INSERT INTO work_task (id, folder_id, title, config, status, run_seq, sort_order, \
             created_at, updated_at) VALUES \
             (1, 1, 'old', '{}', 'todo', 0, 1, '2026-12-01 00:00:00', '2026-12-01 00:00:00')",
        ))
        .await
        .expect("an old task");
        let row = conn
            .query_one_raw(sql(
                "SELECT ext_instance, ext_source FROM work_task WHERE id = 1",
            ))
            .await
            .expect("reads")
            .expect("the row");
        assert_eq!(
            row.try_get::<Option<String>>("", "ext_instance")
                .expect("ext_instance"),
            None
        );
        assert_eq!(
            row.try_get::<Option<String>>("", "ext_source")
                .expect("ext_source"),
            None
        );

        let index = conn
            .query_one_raw(sql("SELECT name FROM sqlite_master WHERE type = 'index' \
                 AND name = 'idx_work_task_ext_instance'"))
            .await
            .expect("reads");
        assert!(index.is_some(), "indexed");
    }

    /// A run cut short after the first column (an upgrade before the
    /// migration was one transaction, or a crash): the next run finishes it.
    #[tokio::test]
    async fn extension_source_migration_finishes_a_run_cut_short() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let before = <Migrator as MigratorTrait>::migrations()
            .iter()
            .position(|m| m.name() == "m20261209_000001_work_task_extension_source")
            .expect("registered");
        Migrator::up(&conn, Some(before as u32))
            .await
            .expect("the migrations before");
        conn.execute_raw(sql(
            "ALTER TABLE work_task ADD COLUMN ext_instance text NULL",
        ))
        .await
        .expect("the first column");

        Migrator::up(&conn, None).await.expect("the rest");
        let columns = conn
            .query_all_raw(sql("SELECT name FROM pragma_table_info('work_task') \
                 WHERE name IN ('ext_instance', 'ext_source')"))
            .await
            .expect("reads");
        assert_eq!(columns.len(), 2);
        let index = conn
            .query_one_raw(sql("SELECT name FROM sqlite_master WHERE type = 'index' \
                 AND name = 'idx_work_task_ext_instance'"))
            .await
            .expect("reads");
        assert!(index.is_some(), "indexed");
    }

    /// Backups only know a database by its newest migration: this one has to
    /// come after every one already released.
    #[test]
    fn extension_source_migration_comes_after_the_timeline_migration() {
        let migrations = <Migrator as MigratorTrait>::migrations();
        let names: Vec<String> = migrations.iter().map(|m| m.name().to_string()).collect();
        let this = names
            .iter()
            .position(|n| n == "m20261209_000001_work_task_extension_source")
            .expect("registered");
        let before = names
            .iter()
            .position(|n| n == "m20261208_000001_extension_timeline")
            .expect("the timeline migration");
        assert!(this > before, "{names:?}");
    }
}
