use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE IF EXISTS conversation_collaborator")
            .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // The upstream schema never created this table.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database;
    use sea_orm_migration::MigratorTrait;

    #[tokio::test]
    async fn drops_the_legacy_table_without_reintroducing_it_on_rollback() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        conn.execute_unprepared("CREATE TABLE conversation_collaborator (source_id INTEGER)")
            .await
            .expect("legacy table");
        crate::db::migration::Migrator::up(&conn, None)
            .await
            .expect("up");
        let manager = SchemaManager::new(&conn);
        assert!(!manager
            .has_table("conversation_collaborator")
            .await
            .unwrap());
        crate::db::migration::Migrator::down(&conn, Some(1))
            .await
            .expect("down");
        assert!(!manager
            .has_table("conversation_collaborator")
            .await
            .unwrap());
        crate::db::migration::Migrator::up(&conn, None)
            .await
            .expect("up again");
    }
}
