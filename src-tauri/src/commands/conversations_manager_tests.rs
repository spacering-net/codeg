//! `acp::manager` tests that check their outcome through the conversation
//! commands (`list_all_conversations_core`, `move_conversations_core`,
//! `gc_orphan_chat_dirs_core_with_threshold`, …).
//!
//! Moved out of `acp::manager::tests` for the crate layering: the connection
//! manager goes to a lower crate than `commands::conversations`. They drive the
//! manager through the fixtures its own tests share (`acp::manager::test_support`,
//! opened to this package by codeg-acp's `test-utils`).

use std::path::PathBuf;
use std::time::Duration;

use crate::acp::manager::test_support::{insert_live_connection, manager_with_fake_fork};
use crate::acp::manager::ConnectionManager;
use crate::acp::types::PromptInputBlock;
use crate::db::entities::conversation::ConversationStatus;
use crate::db::service::conversation_service;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

#[tokio::test]
async fn send_prompt_linked_preserves_history_when_the_session_was_re_minted() {
    // codeg#500, end to end, in the exact shape the reporter described:
    // an existing completed conversation, then a new session started in the
    // same folder and pane.
    //
    // The connection was spawned with `session_id = None` (a reconnect that
    // lost the id, or an unclassified `session/load` failure that fell
    // through to `session/new`), so it holds S2 while the row the UI still
    // points at holds S1. Branch A adopts that row and persists the session
    // id onto it. Before the guard, S1 was left with no row at all — and
    // since the conversation list is built purely from DB rows, the user's
    // 49-minute conversation simply vanished from the sidebar.
    use crate::db::test_helpers;
    let db = test_helpers::fresh_in_memory_db().await;
    let folder_id = test_helpers::seed_folder(&db, "/tmp/reminted").await;
    let existing = conversation_service::create(
        &db.conn,
        folder_id,
        AgentType::Codex,
        Some("nouveauté de cette version".into()),
        None,
    )
    .await
    .unwrap();
    conversation_service::bind_external_id(&db.conn, existing.id, "S1", &[])
        .await
        .unwrap();
    conversation_service::update_status(
        &db.conn,
        existing.id,
        ConversationStatus::PendingReview,
    )
    .await
    .unwrap();

    let mgr = ConnectionManager::new();
    let conn_id = "conn-reminted";
    let _cmd_rx = insert_live_connection(
        &mgr,
        conn_id,
        AgentType::Codex,
        Some(PathBuf::from("/tmp/reminted")),
    )
    .await;
    // The connection came up on a session of its own — nobody told it about
    // S1, which is the whole problem.
    mgr.get_state(conn_id)
        .await
        .unwrap()
        .write()
        .await
        .external_id = Some("S2".into());

    mgr.send_prompt_linked(
        &db,
        conn_id,
        vec![PromptInputBlock::Text {
            text: "tu peux faire 2 couleur".into(),
        }],
        Some(folder_id),
        Some(existing.id),
        None,
    )
    .await
    .expect("the prompt itself must still go through");

    // The row the user has open follows the live session...
    let current = conversation_service::get_by_id(&db.conn, existing.id)
        .await
        .expect("current row");
    assert_eq!(current.external_id.as_deref(), Some("S2"));

    // ...and S1 is still indexed, under the title the user recognises, so
    // it remains visible and reopenable from the sidebar.
    let listed = crate::commands::conversations::list_all_conversations_core(
        &db.conn,
        &EventEmitter::Noop,
        &crate::chat_channel::manager::ChatChannelManager::new(),
        crate::commands::conversations::ListAllConversationsOptions::default(),
    )
    .await
    .expect("list");
    let preserved = listed
        .iter()
        .find(|c| c.external_id.as_deref() == Some("S1"))
        .expect("the previous session must remain in the conversation index");
    assert_eq!(
        preserved.title.as_deref(),
        Some("nouveauté de cette version")
    );
    assert_ne!(
        preserved.id, existing.id,
        "the preserved history lives on its own row"
    );
    assert_eq!(listed.len(), 2, "exactly two conversations, got {listed:?}");
}

#[tokio::test]
async fn send_prompt_linked_drops_the_row_it_minted_when_the_bind_is_refused() {
    // Branch B mints the row before the bind can be attempted. Since the
    // announce now happens AFTER the bind, a refused one leaves a row no
    // client was ever told about — invisible until the sidebar's next full
    // refetch surfaces it as an empty untitled conversation. Every retry
    // would add another.
    use crate::db::test_helpers;
    let db = test_helpers::fresh_in_memory_db().await;
    let folder_id = test_helpers::seed_folder(&db, "/tmp/conflict-b").await;

    let holder =
        conversation_service::create(&db.conn, folder_id, AgentType::Codex, None, None)
            .await
            .unwrap();
    conversation_service::bind_external_id(&db.conn, holder.id, "S_SHARED", &[])
        .await
        .unwrap();

    let mgr = ConnectionManager::new();
    let conn_id = "conn-conflict-b";
    let _cmd_rx = insert_live_connection(
        &mgr,
        conn_id,
        AgentType::Codex,
        Some(PathBuf::from("/tmp/conflict-b")),
    )
    .await;
    mgr.get_state(conn_id)
        .await
        .unwrap()
        .write()
        .await
        .external_id = Some("S_SHARED".into());

    for _ in 0..2 {
        mgr.send_prompt_linked(
            &db,
            conn_id,
            vec![PromptInputBlock::Text { text: "hi".into() }],
            Some(folder_id),
            // No conversation_id — Branch B.
            None,
            None,
        )
        .await
        .expect_err("must be refused");
    }

    let listed = crate::commands::conversations::list_all_conversations_core(
        &db.conn,
        &EventEmitter::Noop,
        &crate::chat_channel::manager::ChatChannelManager::new(),
        crate::commands::conversations::ListAllConversationsOptions::default(),
    )
    .await
    .expect("list");
    assert_eq!(
        listed.len(),
        1,
        "only the pre-existing holder may remain, got {listed:?}"
    );
    assert_eq!(listed[0].id, holder.id);
}

/// The sibling holds the pre-fork history, which was recorded where the
/// original remembers: a chat moved into a project, forked, and then the
/// moved row deleted must still leave the sibling's history (and the chat's
/// scratch dir, which the GC keeps for any row remembering it) intact.
#[tokio::test]
async fn fork_session_sibling_remembers_where_the_history_was_recorded() {
    use crate::db::test_helpers;
    let db = test_helpers::fresh_in_memory_db().await;
    let data_dir = tempfile::tempdir().expect("tempdir");
    let project = test_helpers::seed_folder(&db, "/tmp/fork-origin-project").await;
    let chat = crate::commands::conversations::create_chat_conversation_core(
        &db.conn,
        data_dir.path(),
        AgentType::ClaudeCode,
        None,
        None,
    )
    .await
    .unwrap();
    conversation_service::bind_external_id(&db.conn, chat.conversation_id, "session-S1", &[])
        .await
        .unwrap();
    crate::commands::conversations::move_conversations_core(
        &EventEmitter::Noop,
        &db.conn,
        &ConnectionManager::new(),
        vec![chat.conversation_id],
        project,
    )
    .await
    .unwrap();

    let (mgr, join) = manager_with_fake_fork(
        "c-fork-origin",
        chat.conversation_id,
        "session-S2",
        "session-S1",
    )
    .await;
    let result = mgr
        .fork_session(&db, "c-fork-origin", None, None, None)
        .await
        .expect("fork_session should succeed");
    let _ = join.await;

    let sibling = conversation_service::get_by_id(&db.conn, result.sibling_conversation_id)
        .await
        .unwrap();
    assert_eq!(
        sibling.origin_cwd.as_deref(),
        Some(chat.folder.path.as_str())
    );
    assert_eq!(sibling.folder_id, project);

    conversation_service::soft_delete(&db.conn, chat.conversation_id)
        .await
        .unwrap();
    let removed = crate::commands::conversations::gc_orphan_chat_dirs_core_with_threshold(
        &db.conn,
        data_dir.path(),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert_eq!(removed, 0);
    assert!(std::path::Path::new(&chat.folder.path).is_dir());
}

#[tokio::test]
async fn fork_session_adopts_a_sibling_the_lifecycle_subscriber_already_made() {
    // Fork's reply reaches us BEFORE `handle_fork_or_exit` emits
    // `SessionStarted{S2}`, so this persistence and the lifecycle worker
    // (which retries with backoff) run concurrently. If the lifecycle side
    // lands first, its guarded `bind_external_id` has already preserved S1
    // on a row of its own.
    //
    // Inserting a second S1 row then is not a cosmetic duplicate:
    // `(external_id, agent_type)` is UNIQUE, so the INSERT fails and rolls
    // back the entire fork — the user's fork just breaks. Adopt the
    // existing row instead, and return ITS id, because the caller puts that
    // id straight into the fork result and the sidebar upsert.
    use crate::db::test_helpers;
    let db = test_helpers::fresh_in_memory_db().await;
    let folder_id = test_helpers::seed_folder(&db, "/tmp/fork-raced").await;

    let pre = conversation_service::create(
        &db.conn,
        folder_id,
        AgentType::ClaudeCode,
        Some("Topic".into()),
        None,
    )
    .await
    .unwrap();
    conversation_service::bind_external_id(&db.conn, pre.id, "session-S1", &[])
        .await
        .unwrap();
    // Lifecycle got there first: S2 landed on the row and S1 was preserved.
    let preserved_id = conversation_service::bind_external_id(&db.conn, pre.id, "session-S2", &[])
        .await
        .unwrap()
        .expect("the lifecycle bind preserves S1");

    let (mgr, join) =
        manager_with_fake_fork("c-raced", pre.id, "session-S2", "session-S1").await;
    let result = mgr
        .fork_session(&db, "c-raced", None, None, None)
        .await
        .expect("fork must survive the lifecycle subscriber winning the race");
    let _ = join.await;

    assert_eq!(
        result.sibling_conversation_id, preserved_id,
        "fork must report the row that actually holds S1"
    );
    let listed = crate::commands::conversations::list_all_conversations_core(
        &db.conn,
        &EventEmitter::Noop,
        &crate::chat_channel::manager::ChatChannelManager::new(),
        crate::commands::conversations::ListAllConversationsOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        listed.len(),
        2,
        "exactly two rows regardless of who won the race, got {listed:?}"
    );
    assert_eq!(
        listed
            .iter()
            .filter(|c| c.external_id.as_deref() == Some("session-S1"))
            .count(),
        1
    );
}
