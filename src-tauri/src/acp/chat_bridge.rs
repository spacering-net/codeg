//! The chat channels (bound Telegram forum topics and the like) as the ACP
//! layer and the board see them: a title written on a live conversation is
//! handed on through [`ChatChannelBridge`].
//!
//! Split out for the crate layering: `ConnectionManager` used to hold the
//! concrete `chat_channel::manager::ChatChannelManager`, which stays in the
//! root package. The chat channels implement this trait there, and startup
//! installs one with `ConnectionManager::install_chat_channel`. With none
//! installed (tests, or before bootstrap) the title syncs are skipped, exactly
//! as they were when no chat-channel manager had been installed.

use sea_orm::DatabaseConnection;

/// What the ACP and board layers ask of the chat channels.
#[async_trait::async_trait]
pub trait ChatChannelBridge: Send + Sync {
    /// Push the conversation's CURRENT title to its bound chat threads on a
    /// detached task, re-reading until the title last sent is still current.
    /// For live title writes that already upserted the sidebar: they must not
    /// sit on a provider's remote call (Telegram's 60 s `editForumTopic`).
    fn spawn_sync_conversation_title_until_current(
        &self,
        conn: DatabaseConnection,
        conversation_id: i32,
    );

    /// Re-read the conversation's persisted title and push it to its bound
    /// chat threads, inline. Best-effort: the channel layer logs a failure.
    async fn sync_conversation_title_to_channels(
        &self,
        conn: &DatabaseConnection,
        conversation_id: i32,
    );
}

/// A bridge for tests: records the conversation ids it is handed and syncs
/// nothing. Clones share the records, so a test keeps one and installs another.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct RecordingChatChannelBridge {
    /// Ids passed to `spawn_sync_conversation_title_until_current`, in order.
    pub(crate) spawned: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
    /// Ids passed to `sync_conversation_title_to_channels`, in order.
    pub(crate) synced: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
}

#[cfg(test)]
#[async_trait::async_trait]
impl ChatChannelBridge for RecordingChatChannelBridge {
    fn spawn_sync_conversation_title_until_current(
        &self,
        _conn: DatabaseConnection,
        conversation_id: i32,
    ) {
        self.spawned.lock().unwrap().push(conversation_id);
    }

    async fn sync_conversation_title_to_channels(
        &self,
        _conn: &DatabaseConnection,
        conversation_id: i32,
    ) {
        self.synced.lock().unwrap().push(conversation_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::manager::ConnectionManager;

    /// Nothing installed is the state before bootstrap and in tests: the
    /// manager reports no bridge, so the live-title paths skip the sync the
    /// way they did when no chat-channel manager was installed.
    #[test]
    fn no_bridge_until_one_is_installed() {
        let mgr = ConnectionManager::new();
        assert!(mgr.chat_channel().is_none());
        assert!(mgr.clone_ref().chat_channel().is_none());
    }

    /// The installed bridge is the one the manager hands out: calls through it
    /// reach the installed value, and a second install is a no-op.
    #[tokio::test]
    async fn calls_reach_the_installed_bridge() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let first = RecordingChatChannelBridge::default();
        let second = RecordingChatChannelBridge::default();
        mgr.install_chat_channel(first.clone());
        mgr.install_chat_channel(second.clone());

        let bridge = mgr.chat_channel().expect("installed");
        bridge.spawn_sync_conversation_title_until_current(db.conn.clone(), 7);
        bridge.sync_conversation_title_to_channels(&db.conn, 8).await;

        assert_eq!(*first.spawned.lock().unwrap(), vec![7]);
        assert_eq!(*first.synced.lock().unwrap(), vec![8]);
        assert!(second.spawned.lock().unwrap().is_empty());
        assert!(second.synced.lock().unwrap().is_empty());
    }
}
