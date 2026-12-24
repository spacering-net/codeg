use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// `project_todo`: the project checklist that sits above the work-task board
/// (see `m20260801_000001_work_task`). Rows are per project root folder, so
/// the list survives every machine's own worktrees; the three columns the
/// dispatch entries need are the two optional ids, and `blocked_by` stores
/// todo ids as a JSON array text — the only reader that cares is the list
/// itself, and an empty array means "ready".
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(ProjectTodo::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(ProjectTodo::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(ProjectTodo::ProjectId).integer().not_null())
                    .col(ColumnDef::new(ProjectTodo::Text).text().not_null())
                    .col(ColumnDef::new(ProjectTodo::Done).boolean().not_null().default(false))
                    .col(ColumnDef::new(ProjectTodo::SortOrder).integer().not_null().default(0))
                    .col(ColumnDef::new(ProjectTodo::PlanId).text())
                    .col(ColumnDef::new(ProjectTodo::BlockedBy).text().not_null().default("[]"))
                    .col(
                        ColumnDef::new(ProjectTodo::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ProjectTodo::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_project_todo_project")
                    .table(ProjectTodo::Table)
                    .col(ProjectTodo::ProjectId)
                    .col(ProjectTodo::SortOrder)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(ProjectTodo::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum ProjectTodo {
    Table,
    Id,
    ProjectId,
    Text,
    Done,
    SortOrder,
    PlanId,
    BlockedBy,
    CreatedAt,
    UpdatedAt,
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    #[tokio::test]
    async fn a_todo_row_round_trips_through_the_full_history() {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        Migrator::up(&conn, None).await.expect("migrations");
        conn.execute_raw(sql(
            "INSERT INTO project_todo (project_id, text, done, sort_order, blocked_by, \
             created_at, updated_at) VALUES \
             (1, 'Ship the checklist', 0, 1, '[7]', '2026-12-23 00:00:00', '2026-12-23 00:00:00')",
        ))
        .await
        .expect("a plain item");
        conn.execute_raw(sql(
            "INSERT INTO project_todo (project_id, text, done, sort_order, plan_id, \
             created_at, updated_at) VALUES \
             (1, 'Linked item', 1, 2, '6f6c1f2e-0000-4000-8000-000000000000', \
             '2026-12-23 00:00:00', '2026-12-23 00:00:00')",
        ))
        .await
        .expect("an item linked to a plan");
    }
}
