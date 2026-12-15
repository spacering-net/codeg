//! Background indexer for Cmd+K conversation full-text search.
//!
//! Runs in both the desktop app and `codeg-server`:
//! - Waits briefly after startup, then backfills unindexed/stale conversations
//!   in small batches (newest first).
//! - Periodically scans for conversations whose `updated_at` advanced past the
//!   settle window (skipping turns still actively streaming).
//! - Supports immediate opportunistic syncing when a conversation is opened and
//!   explicit full rebuilds from Settings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use tokio::sync::Notify;

use crate::commands::conversation_ops::get_folder_conversation_core;
use crate::db::service::conversation_search_service::{
    self, extract_searchable_turns, ConversationSearchIndexStatus,
};
use crate::models::MessageTurn;

const STARTUP_DELAY: Duration = Duration::from_secs(6);
const POLL_INTERVAL: Duration = Duration::from_secs(60);
const SETTLE_SECONDS: i64 = 20;
const BATCH_SIZE: u64 = 20;
const BATCH_PAUSE: Duration = Duration::from_millis(150);

#[derive(Clone)]
pub struct ConversationSearchIndexer {
    db: DatabaseConnection,
    is_indexing: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl ConversationSearchIndexer {
    pub fn new(db: DatabaseConnection) -> Self {
        Self {
            db,
            is_indexing: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn is_indexing(&self) -> bool {
        self.is_indexing.load(Ordering::Relaxed)
    }

    /// Spawn the background backfill + incremental sync loop.
    pub fn spawn(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(STARTUP_DELAY) => {}
                _ = this.wake.notified() => {}
            }
            loop {
                this.run_pass().await;
                tokio::select! {
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                    _ = this.wake.notified() => {}
                }
            }
        });
    }

    /// Clear all indexed turns and immediately wake the worker to rebuild.
    #[codeg_macros::boxed_async]
    pub async fn rebuild(&self) -> Result<ConversationSearchIndexStatus, crate::db::error::DbError> {
        conversation_search_service::clear_all(&self.db).await?;
        self.is_indexing.store(true, Ordering::Relaxed);
        self.wake.notify_one();
        conversation_search_service::index_status(&self.db, true).await
    }

    /// Opportunistically index already-parsed turns (e.g. when a conversation is
    /// opened) without blocking the caller.
    pub fn sync_parsed_turns_async(
        db: DatabaseConnection,
        conversation_id: i32,
        source_updated_at: DateTime<Utc>,
        turns: Vec<MessageTurn>,
    ) {
        tokio::spawn(async move {
            let (searchable, hash) = extract_searchable_turns(&turns);
            if let Err(err) = conversation_search_service::upsert_conversation_turns(
                &db,
                conversation_id,
                source_updated_at,
                searchable,
                hash,
            )
            .await
            {
                tracing::debug!(
                    target: "codeg_lib::conversation_search_indexer",
                    conversation_id,
                    error = %err,
                    "opportunistic conversation search sync failed"
                );
            }
        });
    }

    async fn run_pass(&self) {
        if let Err(err) = conversation_search_service::prune_stale_rows(&self.db).await {
            tracing::debug!(
                target: "codeg_lib::conversation_search_indexer",
                error = %err,
                "failed to prune stale conversation search rows"
            );
        }

        loop {
            let settle_before = Utc::now() - chrono::Duration::seconds(SETTLE_SECONDS);
            let batch = match conversation_search_service::list_stale_conversations(
                &self.db,
                settle_before,
                BATCH_SIZE,
            )
            .await
            {
                Ok(rows) => rows,
                Err(err) => {
                    tracing::warn!(
                        target: "codeg_lib::conversation_search_indexer",
                        error = %err,
                        "failed to list stale conversations for search indexing"
                    );
                    break;
                }
            };

            if batch.is_empty() {
                break;
            }

            self.is_indexing.store(true, Ordering::Relaxed);
            for (conv_id, updated_at) in batch {
                self.index_one(conv_id, updated_at).await;
            }
            tokio::time::sleep(BATCH_PAUSE).await;
        }

        self.is_indexing.store(false, Ordering::Relaxed);
    }

    async fn index_one(&self, conversation_id: i32, source_updated_at: DateTime<Utc>) {
        match get_folder_conversation_core(&self.db, conversation_id).await {
            Ok((detail, _)) => {
                let (turns, hash) = extract_searchable_turns(&detail.turns);
                if let Err(err) = conversation_search_service::upsert_conversation_turns(
                    &self.db,
                    conversation_id,
                    source_updated_at,
                    turns,
                    hash,
                )
                .await
                {
                    tracing::debug!(
                        target: "codeg_lib::conversation_search_indexer",
                        conversation_id,
                        error = %err,
                        "failed to upsert conversation search turns"
                    );
                }
            }
            Err(err) => {
                // Record an empty watermark so unreadable transcripts don't
                // spin forever; they will be retried when `updated_at` bumps.
                tracing::debug!(
                    target: "codeg_lib::conversation_search_indexer",
                    conversation_id,
                    error = %err,
                    "skipping unreadable conversation during search indexing"
                );
                let _ = conversation_search_service::upsert_conversation_turns(
                    &self.db,
                    conversation_id,
                    source_updated_at,
                    Vec::new(),
                    "unreadable".to_string(),
                )
                .await;
            }
        }
    }
}
