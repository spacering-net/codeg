use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // The extension system's tables (extensions plan §6.2, §7.3), all
        // empty until "Experimental: Extensions" is turned on and an
        // extension writes to them. Created together, up front, so no later
        // change to the extension system needs a migration of its own.

        // prompt_rewrites: the original of every prompt an extension's
        // `prompt.before` hook rewrote, so a reloaded conversation can show
        // "rewritten by extension X · view original". Keyed by the send id the
        // host writes into the prompt's `send-ref v1` frame: a reloaded turn
        // finds its row by that id, never by its text; the hash of the
        // rewritten text only checks the pairing. The conversation FK
        // cascades, like `tool_approval`'s.
        manager
            .create_table(
                Table::create()
                    .table(PromptRewrites::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(PromptRewrites::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(PromptRewrites::ConversationId)
                            .integer()
                            .not_null(),
                    )
                    // Host-generated: ASCII letters, digits and `-`.
                    .col(ColumnDef::new(PromptRewrites::SendId).text().not_null())
                    // SHA-256 (lowercase hex) of the rewritten visible text.
                    .col(
                        ColumnDef::new(PromptRewrites::RewrittenTextSha256)
                            .text()
                            .not_null(),
                    )
                    // The person's own visible text.
                    .col(
                        ColumnDef::new(PromptRewrites::OriginalText)
                            .text()
                            .not_null(),
                    )
                    // JSON: the whole original draft, kept only when it
                    // carried attachments (uploads as their markers, never
                    // their bytes).
                    .col(ColumnDef::new(PromptRewrites::OriginalBlocks).text().null())
                    // JSON array of the rewriting extension instances, in
                    // chain order (`acme.board`, `dev:acme.board`).
                    .col(ColumnDef::new(PromptRewrites::Extensions).text().not_null())
                    .col(
                        ColumnDef::new(PromptRewrites::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_prompt_rewrites_conversation_id")
                            .from(PromptRewrites::Table, PromptRewrites::ConversationId)
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // One row per (conversation, send id); also serves "a conversation's
        // rewrites", read when its history loads.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_prompt_rewrites_conversation_send")
                    .table(PromptRewrites::Table)
                    .col(PromptRewrites::ConversationId)
                    .col(PromptRewrites::SendId)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // extension_storage: the `storage/*` host API, a key-value store per
        // extension instance (`acme.board`; a local development link is its
        // own instance, `dev:acme.board`). The value is the JSON text the
        // extension stored. The limits (a value at most 256 KB, an instance at
        // most 5 MB in all) are checked by the writer, in bytes of `value`.
        // No foreign key: instances live in the install records, not here;
        // uninstalling deletes an instance's rows.
        manager
            .create_table(
                Table::create()
                    .table(ExtensionStorage::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(ExtensionStorage::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(ExtensionStorage::InstanceId)
                            .text()
                            .not_null(),
                    )
                    .col(ColumnDef::new(ExtensionStorage::Key).text().not_null())
                    .col(ColumnDef::new(ExtensionStorage::Value).text().not_null())
                    .col(
                        ColumnDef::new(ExtensionStorage::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // A key once per instance; also serves "an instance's keys" and the
        // per-instance total.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_extension_storage_instance_key")
                    .table(ExtensionStorage::Table)
                    .col(ExtensionStorage::InstanceId)
                    .col(ExtensionStorage::Key)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // extension_conversation_origin: the conversations an extension
        // created through the host API (`conversations/create`), and which
        // instance did. A table of its own rather than a column on
        // `conversation`, whose rows every part of the app builds field by
        // field. One row per conversation, written once; cascades with it.
        manager
            .create_table(
                Table::create()
                    .table(ExtensionConversationOrigin::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(ExtensionConversationOrigin::ConversationId)
                            .integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(ExtensionConversationOrigin::InstanceId)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ExtensionConversationOrigin::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_extension_conversation_origin_conversation_id")
                            .from(
                                ExtensionConversationOrigin::Table,
                                ExtensionConversationOrigin::ConversationId,
                            )
                            .to(Conversation::Table, Conversation::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // "The conversations this instance created", for the extension's own
        // listing and for cleanup.
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_extension_conversation_origin_instance")
                    .table(ExtensionConversationOrigin::Table)
                    .col(ExtensionConversationOrigin::InstanceId)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(ExtensionConversationOrigin::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(ExtensionStorage::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(PromptRewrites::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum PromptRewrites {
    Table,
    Id,
    ConversationId,
    SendId,
    RewrittenTextSha256,
    OriginalText,
    OriginalBlocks,
    Extensions,
    CreatedAt,
}

#[derive(DeriveIden)]
enum ExtensionStorage {
    Table,
    Id,
    InstanceId,
    Key,
    Value,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum ExtensionConversationOrigin {
    Table,
    ConversationId,
    InstanceId,
    CreatedAt,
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

    use crate::db::entities::{extension_conversation_origin, extension_storage, prompt_rewrites};
    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_owned())
    }

    /// A migrated in-memory database with foreign keys on (as the app opens
    /// it) and one conversation, id 7, in folder 1. One connection only: each
    /// connection to `sqlite::memory:` is a database of its own.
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

    /// The three tables are there after the whole chain, round-trip through
    /// their entities, and are empty until something writes to them.
    #[tokio::test]
    async fn extensions_tables_round_trip_through_their_entities() {
        let conn = migrated_with_a_conversation().await;
        assert!(prompt_rewrites::Entity::find()
            .all(&conn)
            .await
            .expect("prompt_rewrites reads")
            .is_empty());
        assert!(extension_storage::Entity::find()
            .all(&conn)
            .await
            .expect("extension_storage reads")
            .is_empty());
        assert!(extension_conversation_origin::Entity::find()
            .all(&conn)
            .await
            .expect("extension_conversation_origin reads")
            .is_empty());

        let now = Utc::now();
        prompt_rewrites::ActiveModel {
            conversation_id: Set(7),
            send_id: Set("sr-1".into()),
            rewritten_text_sha256: Set("0".repeat(64)),
            original_text: Set("please".into()),
            original_blocks: Set(None),
            extensions: Set(r#"["acme.board"]"#.into()),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&conn)
        .await
        .expect("a rewrite");
        extension_storage::ActiveModel {
            instance_id: Set("dev:acme.board".into()),
            key: Set("cursor".into()),
            value: Set(r#"{"page":2}"#.into()),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(&conn)
        .await
        .expect("a stored value");
        extension_conversation_origin::ActiveModel {
            conversation_id: Set(7),
            instance_id: Set("acme.board".into()),
            created_at: Set(now),
        }
        .insert(&conn)
        .await
        .expect("an origin");

        let rewrite = prompt_rewrites::Entity::find()
            .filter(prompt_rewrites::Column::SendId.eq("sr-1"))
            .one(&conn)
            .await
            .expect("reads")
            .expect("the rewrite");
        assert_eq!(rewrite.conversation_id, 7);
        assert_eq!(rewrite.original_text, "please");
        let stored = extension_storage::Entity::find()
            .filter(extension_storage::Column::InstanceId.eq("dev:acme.board"))
            .one(&conn)
            .await
            .expect("reads")
            .expect("the value");
        assert_eq!(stored.value, r#"{"page":2}"#);
        let origin = extension_conversation_origin::Entity::find_by_id(7)
            .one(&conn)
            .await
            .expect("reads")
            .expect("the origin");
        assert_eq!(origin.instance_id, "acme.board");
    }

    /// A send id once per conversation, a key once per instance — the same
    /// key under another instance (the installed one and its development
    /// link) is a different value.
    #[tokio::test]
    async fn extensions_tables_keep_their_keys_unique() {
        let conn = migrated_with_a_conversation().await;
        let now = Utc::now();
        let rewrite = || prompt_rewrites::ActiveModel {
            conversation_id: Set(7),
            send_id: Set("sr-1".into()),
            rewritten_text_sha256: Set("0".repeat(64)),
            original_text: Set("please".into()),
            original_blocks: Set(None),
            extensions: Set(r#"["acme.board"]"#.into()),
            created_at: Set(now),
            ..Default::default()
        };
        rewrite().insert(&conn).await.expect("first");
        assert!(rewrite().insert(&conn).await.is_err(), "same send id twice");

        let value = |instance: &str| extension_storage::ActiveModel {
            instance_id: Set(instance.into()),
            key: Set("cursor".into()),
            value: Set("1".into()),
            updated_at: Set(now),
            ..Default::default()
        };
        value("acme.board").insert(&conn).await.expect("first");
        value("dev:acme.board")
            .insert(&conn)
            .await
            .expect("another instance's key");
        assert!(
            value("acme.board").insert(&conn).await.is_err(),
            "same key twice"
        );
    }

    /// Deleting a conversation row takes its rewrites and its origin with it.
    #[tokio::test]
    async fn extensions_rows_go_with_their_conversation() {
        let conn = migrated_with_a_conversation().await;
        let now = Utc::now();
        prompt_rewrites::ActiveModel {
            conversation_id: Set(7),
            send_id: Set("sr-1".into()),
            rewritten_text_sha256: Set("0".repeat(64)),
            original_text: Set("please".into()),
            original_blocks: Set(Some("[]".into())),
            extensions: Set(r#"["acme.board"]"#.into()),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&conn)
        .await
        .expect("a rewrite");
        extension_conversation_origin::ActiveModel {
            conversation_id: Set(7),
            instance_id: Set("acme.board".into()),
            created_at: Set(now),
        }
        .insert(&conn)
        .await
        .expect("an origin");

        conn.execute_raw(sql("DELETE FROM conversation WHERE id = 7"))
            .await
            .expect("deleted");
        assert!(prompt_rewrites::Entity::find()
            .all(&conn)
            .await
            .expect("reads")
            .is_empty());
        assert!(extension_conversation_origin::Entity::find()
            .all(&conn)
            .await
            .expect("reads")
            .is_empty());
    }

    /// Backups only know a database by its newest migration: this one has to
    /// come after every one already released.
    #[test]
    fn extensions_migration_comes_after_every_released_migration() {
        let migrations = <Migrator as MigratorTrait>::migrations();
        let names: Vec<String> = migrations.iter().map(|m| m.name().to_string()).collect();
        let this = names
            .iter()
            .position(|n| n == "m20261207_000001_extensions")
            .expect("registered");
        let released_last = names
            .iter()
            .position(|n| n == "m20261206_000001_personal_agent_turn_step")
            .expect("the last migration before it");
        assert!(this > released_last, "{names:?}");
    }
}
