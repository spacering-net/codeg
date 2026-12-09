use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // extension_timeline_items (extensions plan §6.2 `timeline:write`,
        // §8.5 "时间线条目", phase two): the items an extension adds to a
        // conversation's timeline with `conversations/appendTimelineItem`
        // and Codeg keeps. One row per (conversation, instance, kind, item
        // id): appending the same item again replaces `data` and
        // `updated_at`, and keeps `created_at`, its place in the timeline.
        // The writer checks the limits (64 items per instance per
        // conversation, 64 KiB of `data`). The conversation FK cascades,
        // like `prompt_rewrites`'; uninstalling an extension deletes its
        // instance's rows. Empty until an extension with `timeline:write`
        // writes to it.
        manager
            .create_table(
                Table::create()
                    .table(ExtensionTimelineItems::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::ConversationId)
                            .integer()
                            .not_null(),
                    )
                    // `InstanceId`'s display form (`acme.board`,
                    // `dev:acme.board`).
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::InstanceId)
                            .text()
                            .not_null(),
                    )
                    // One of the extension's `contributes.timelineItems` ids.
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::Kind)
                            .text()
                            .not_null(),
                    )
                    // The extension's own id for the item (1–128 bytes).
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::ItemId)
                            .text()
                            .not_null(),
                    )
                    // The item's JSON data, as text.
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::Data)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ExtensionTimelineItems::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_extension_timeline_items_conversation_id")
                            .from(
                                ExtensionTimelineItems::Table,
                                ExtensionTimelineItems::ConversationId,
                            )
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // One row per item; also serves "a conversation's items", read when
        // its timeline loads.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_extension_timeline_items_item")
                    .table(ExtensionTimelineItems::Table)
                    .col(ExtensionTimelineItems::ConversationId)
                    .col(ExtensionTimelineItems::InstanceId)
                    .col(ExtensionTimelineItems::Kind)
                    .col(ExtensionTimelineItems::ItemId)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // Uninstalling an extension deletes its instance's rows.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_extension_timeline_items_instance")
                    .table(ExtensionTimelineItems::Table)
                    .col(ExtensionTimelineItems::InstanceId)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(ExtensionTimelineItems::Table)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum ExtensionTimelineItems {
    Table,
    Id,
    ConversationId,
    InstanceId,
    Kind,
    ItemId,
    Data,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Conversation {
    Table,
    Id,
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, ConnectionTrait, Database, DatabaseConnection, DbBackend,
        EntityTrait, QueryFilter, Set, Statement,
    };
    use sea_orm_migration::MigratorTrait;

    use crate::db::entities::extension_timeline_items;
    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    /// A migrated in-memory database with foreign keys on (as the app opens
    /// it) and one conversation, id 7, in folder 1.
    async fn migrated_with_a_conversation() -> DatabaseConnection {
        let conn = Database::connect("sqlite::memory:").await.expect("db");
        conn.execute_raw(sql("PRAGMA foreign_keys = ON"))
            .await
            .expect("foreign keys");
        Migrator::up(&conn, None).await.expect("migrations");
        conn.execute_raw(sql(
            "INSERT INTO folder (id, name, path, last_opened_at, created_at, updated_at) VALUES \
             (1, 'repo', '/tmp/repo', '2026-12-01 00:00:00', '2026-12-01 00:00:00', \
              '2026-12-01 00:00:00')",
        ))
        .await
        .expect("folder");
        conn.execute_raw(sql(
            "INSERT INTO conversation (id, folder_id, title_locked, agent_type, status, kind, \
             message_count, created_at, updated_at) VALUES \
             (7, 1, 0, 'codex', 'completed', 'regular', 1, \
              '2026-12-01 00:00:00', '2026-12-01 00:00:00')",
        ))
        .await
        .expect("conversation");
        conn
    }

    fn item(instance: &str, item_id: &str) -> extension_timeline_items::ActiveModel {
        let now = Utc::now();
        extension_timeline_items::ActiveModel {
            conversation_id: Set(7),
            instance_id: Set(instance.into()),
            kind: Set("test-report".into()),
            item_id: Set(item_id.into()),
            data: Set(r#"{"passed":3}"#.into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
    }

    /// The table is there after the whole chain, keeps one row per item
    /// (another instance's same item is its own row), and its rows go with
    /// their conversation.
    #[tokio::test]
    async fn timeline_migration_creates_the_table_and_cascades() {
        let conn = migrated_with_a_conversation().await;
        assert!(extension_timeline_items::Entity::find()
            .all(&conn)
            .await
            .expect("reads")
            .is_empty());

        item("acme.board", "run-1")
            .insert(&conn)
            .await
            .expect("an item");
        item("dev:acme.board", "run-1")
            .insert(&conn)
            .await
            .expect("another instance's item");
        assert!(
            item("acme.board", "run-1").insert(&conn).await.is_err(),
            "the same item twice"
        );
        let stored = extension_timeline_items::Entity::find()
            .filter(extension_timeline_items::Column::InstanceId.eq("acme.board"))
            .one(&conn)
            .await
            .expect("reads")
            .expect("the item");
        assert_eq!(stored.data, r#"{"passed":3}"#);

        conn.execute_raw(sql("DELETE FROM conversation WHERE id = 7"))
            .await
            .expect("deleted");
        assert!(extension_timeline_items::Entity::find()
            .all(&conn)
            .await
            .expect("reads")
            .is_empty());
    }

    /// Backups only know a database by its newest migration: this one has to
    /// come after every one already released.
    #[test]
    fn timeline_migration_comes_after_the_extensions_migration() {
        let migrations = <Migrator as MigratorTrait>::migrations();
        let names: Vec<String> = migrations.iter().map(|m| m.name().to_string()).collect();
        let this = names
            .iter()
            .position(|n| n == "m20261208_000001_extension_timeline")
            .expect("registered");
        let before = names
            .iter()
            .position(|n| n == "m20261207_000001_extensions")
            .expect("the extensions migration");
        assert!(this > before, "{names:?}");
    }
}
