//! The native cut-over (DESIGN §9), the part SQL can do safely: what Claude
//! Code, Codex and Pi had installed is asked for again. The version recorded
//! was the adapter package's (`claude-agent-acp`, `codex-acp`, `pi-acp`);
//! these agents now run their own CLI, whose version is another number.
//!
//! The packages themselves stay where they are: the user may run them from
//! another editor. What needs code (JSON settings, option ids) is the startup
//! step `native_cutover` in `codeg-acp`. Backup accounts and automatic
//! switching get their defaults from `m20261222_000001_agent_instances`.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // `agent_type` is kept JSON-quoted in this table.
        manager
            .get_connection()
            .execute_unprepared(
                r#"UPDATE agent_setting SET installed_version = NULL
                   WHERE agent_type IN ('"claude_code"', '"codex"', '"pi"')"#,
            )
            .await?;
        Ok(())
    }

    /// Nothing to undo: an older build detects the version again too.
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    /// The first migration main's released schema does not have.
    const FIRST_NATIVE: &str = "m20261222_000001_agent_instances";

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    async fn settings(conn: &DatabaseConnection) -> Vec<(String, Option<String>, Option<String>)> {
        conn.query_all_raw(sql(
            "SELECT agent_type, installed_version, env_json FROM agent_setting ORDER BY id",
        ))
        .await
        .expect("query")
        .into_iter()
        .map(|row| {
            (
                row.try_get_by_index(0).expect("agent_type"),
                row.try_get_by_index(1).expect("installed_version"),
                row.try_get_by_index(2).expect("env_json"),
            )
        })
        .collect()
    }

    /// Only the three native agents forget their version, and nothing else
    /// about them changes.
    #[tokio::test]
    async fn only_the_native_agents_are_detected_again() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        let released = <Migrator as MigratorTrait>::migrations()
            .iter()
            .position(|m| m.name() == FIRST_NATIVE)
            .expect("the migration is registered");
        Migrator::up(&conn, Some(released as u32))
            .await
            .expect("main's schema");
        for (agent, version) in [
            ("claude_code", "0.119.2"),
            ("codex", "2.17.0"),
            ("pi", "0.0.36"),
            ("gemini", "0.60.0"),
            ("custom:codex", "1.0.0"),
        ] {
            conn.execute_raw(sql(&format!(
                "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, \
                 installed_version, env_json, created_at, updated_at) VALUES \
                 ('\"{agent}\"', '{agent}', 1, 0, '{version}', '{{\"K\":\"v\"}}', \
                  '2026-12-01 00:00:00', '2026-12-01 00:00:00')"
            )))
            .await
            .expect("a released setting");
        }

        Migrator::up(&conn, None).await.expect("upgrade");

        let env = || Some(r#"{"K":"v"}"#.to_string());
        let row = |agent: &str, version: Option<&str>| {
            (format!("\"{agent}\""), version.map(str::to_string), env())
        };
        assert_eq!(
            settings(&conn).await,
            [
                row("claude_code", None),
                row("codex", None),
                row("pi", None),
                row("gemini", Some("0.60.0")),
                row("custom:codex", Some("1.0.0")),
            ]
        );
    }
}
