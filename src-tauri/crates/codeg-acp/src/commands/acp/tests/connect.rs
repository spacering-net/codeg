//! Tests of the `connect` area.

use super::*;

/// "View original" reads the rewrite a send id names, exactly; an unknown
/// send id, or one of another conversation, is `None`.
#[tokio::test]
async fn admission_get_prompt_original_reads_the_original_by_send_id() {
    use crate::acp::prompt_admission::{record_prompt_rewrite, PromptRewriteRecord};
    use crate::db::test_helpers;
    let db = test_helpers::fresh_in_memory_db().await;
    let folder_id = test_helpers::seed_folder(&db, "/tmp/x2-original").await;
    let conversation_id =
        test_helpers::seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
    let other = test_helpers::seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
    record_prompt_rewrite(
        &db.conn,
        &PromptRewriteRecord {
            conversation_id,
            send_id: "sr-1".into(),
            rewritten_text_sha256: "0".repeat(64),
            original_text: "fix it".into(),
            original_blocks: None,
            extensions: vec![
                "acme.board".parse().expect("an instance id"),
                "dev:acme.jira".parse().expect("an instance id"),
            ],
            created_at: chrono::Utc::now(),
        },
    )
    .await
    .expect("recorded");

    let original = acp_get_prompt_original_core(&db, conversation_id, "sr-1")
        .await
        .expect("read");
    assert_eq!(
        original,
        Some(crate::acp::types::PromptOriginal {
            original: "fix it".into(),
            extensions: vec!["acme.board".into(), "dev:acme.jira".into()],
        })
    );
    let wire = serde_json::to_value(original.as_ref().unwrap()).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({"original": "fix it", "extensions": ["acme.board", "dev:acme.jira"]})
    );
    assert_eq!(
        acp_get_prompt_original_core(&db, conversation_id, "sr-2")
            .await
            .expect("read"),
        None
    );
    assert_eq!(
        acp_get_prompt_original_core(&db, other, "sr-1")
            .await
            .expect("read"),
        None
    );
}

#[test]
fn grok_config_permission_mode_maps_to_launch_flag() {
    // Legacy always-approve → real bypassPermissions, passed as the flag.
    assert_eq!(
        grok_config_permission_mode("[ui]\npermission_mode = \"always-approve\"\n").as_deref(),
        Some("bypassPermissions")
    );
    // A real granular mode passes through.
    assert_eq!(
        grok_config_permission_mode("[ui]\npermission_mode = \"dontAsk\"\n").as_deref(),
        Some("dontAsk")
    );
    // acceptEdits aborts an `agent stdio` launch since 1.0.104: no flag.
    assert!(grok_config_permission_mode("[ui]\npermission_mode = \"acceptEdits\"\n").is_none());
    // `default` (grok's own default) and legacy `ask` keep the flag off so
    // ACP permission requests reach codeg's UI.
    assert!(grok_config_permission_mode("[ui]\npermission_mode = \"default\"\n").is_none());
    assert!(grok_config_permission_mode("[ui]\npermission_mode = \"ask\"\n").is_none());
    // Unset / malformed / unknown ⇒ no flag (preserve the ability to prompt).
    assert!(grok_config_permission_mode("").is_none());
    assert!(grok_config_permission_mode("== not toml ==").is_none());
    assert!(grok_config_permission_mode("[ui]\npermission_mode = \"bogus\"\n").is_none());
}

/// A custom agent's launch preset is read from the home its OWN env row
/// names, not codeg's: a second Grok home with its own config must not take
/// the built-in's permission mode.
#[test]
fn custom_launch_presets_read_the_home_the_agent_launches_with() {
    let tmp = tempfile::tempdir().unwrap();
    let grok_home = tmp.path().join("grok-b");
    fs::create_dir_all(&grok_home).unwrap();
    fs::write(
        grok_home.join("config.toml"),
        "[ui]\npermission_mode = \"dontAsk\"\n",
    )
    .unwrap();
    let env = BTreeMap::from([(
        "GROK_HOME".to_string(),
        grok_home.to_string_lossy().into_owned(),
    )]);
    assert_eq!(
        grok_launch_permission_mode_for_env(&env).as_deref(),
        Some("dontAsk")
    );

    // A home with no config yields no preset (the CLI's own default).
    let empty = tmp.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let bare = BTreeMap::from([(
        "GROK_HOME".to_string(),
        empty.to_string_lossy().into_owned(),
    )]);
    assert_eq!(grok_launch_permission_mode_for_env(&bare), None);
}

#[tokio::test]
async fn find_connection_for_conversation_core_returns_info_when_bound() {
    // A live connection bound to the conversation → discovery returns its
    // id plus the current event_seq (informational; the viewer cold-attaches
    // with a full snapshot, not a cursor replay).
    use crate::acp::manager::ConnectionManager;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;

    let mgr = ConnectionManager::new();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
        .await;
    {
        let state = mgr.get_state("c1").await.expect("state present");
        let mut s = state.write().await;
        s.conversation_id = Some(42);
        s.event_seq = 7;
    }

    let info = acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        42,
        None,
        AgentType::ClaudeCode,
        false,
    )
    .await
    .expect("ok")
    .expect("a live connection is bound to conversation 42");
    assert_eq!(info.connection_id.as_deref(), Some("c1"));
    assert_eq!(info.event_seq, 7);
}

#[tokio::test]
async fn find_connection_for_conversation_core_none_when_unbound() {
    // No live connection owns the conversation → None (the client spawns +
    // owns one instead of attaching as a viewer).
    use crate::acp::manager::ConnectionManager;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;

    let mgr = ConnectionManager::new();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
        .await;
    assert!(acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        999,
        None,
        AgentType::ClaudeCode,
        false
    )
    .await
    .expect("ok")
    .is_none());
}

#[tokio::test]
async fn find_connection_for_conversation_core_falls_back_to_session_id() {
    // A live connection exists with its external_id set but its
    // conversation_id NOT yet bound (the pre-first-prompt window). The
    // by-conversation lookup misses; the session_id fallback finds it, so a
    // second client opening the same historical conversation attaches as a
    // viewer instead of reusing-as-owner and later killing the connection.
    use crate::acp::manager::ConnectionManager;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;

    let mgr = ConnectionManager::new();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
        .await;
    {
        let state = mgr.get_state("c1").await.expect("state present");
        let mut s = state.write().await;
        s.external_id = Some("sess-abc".to_string());
        s.event_seq = 3;
        // conversation_id intentionally left None.
    }

    // by-conversation misses, no session fallback → None.
    assert!(
        acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            42,
            None,
            AgentType::ClaudeCode,
            false
        )
        .await
        .expect("ok")
        .is_none(),
        "without a session_id fallback an unbound connection is undiscoverable"
    );

    // session fallback finds the live owner (matching agent_type).
    let info = acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        42,
        Some("sess-abc"),
        AgentType::ClaudeCode,
        false,
    )
    .await
    .expect("ok")
    .expect("session_id fallback finds the unbound live connection");
    assert_eq!(info.connection_id.as_deref(), Some("c1"));
    assert_eq!(info.event_seq, 3);

    // a non-matching session id still misses.
    assert!(acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        42,
        Some("other"),
        AgentType::ClaudeCode,
        false
    )
    .await
    .expect("ok")
    .is_none());

    // the SAME session id but a DIFFERENT agent_type must NOT match
    // (external_id is unique only per agent) — otherwise a viewer could
    // attach to the wrong agent's connection.
    assert!(
        acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            42,
            Some("sess-abc"),
            AgentType::Codex,
            false
        )
        .await
        .expect("ok")
        .is_none(),
        "external_id fallback must be scoped by agent_type"
    );
}

#[tokio::test]
async fn find_connection_for_conversation_core_none_when_terminal_status() {
    // A connection bound to the conversation but already in a terminal
    // status (teardown wrote it before the map entry was removed) is NOT a
    // live attach target → None, so the viewer reads persisted detail
    // instead of attaching to a dying stream.
    use crate::acp::manager::ConnectionManager;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;

    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    for terminal in [ConnectionStatus::Disconnected, ConnectionStatus::Error] {
        let mgr = ConnectionManager::new();
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        {
            let state = mgr.get_state("c1").await.expect("state present");
            let mut s = state.write().await;
            s.conversation_id = Some(42);
            s.status = terminal.clone();
        }
        assert!(
            acp_find_connection_for_conversation_core(
                &mgr,
                &db.conn,
                42,
                None,
                AgentType::ClaudeCode,
                false
            )
            .await
            .expect("ok")
            .is_none(),
            "terminal status {terminal:?} must not be returned as a live connection"
        );
    }
}

/// One session id live on two accounts of one agent, in one directory (a
/// shared history): a viewer of the conversation attaches only to the
/// connection on the account its row runs on — by conversation and by
/// session id alike.
#[tokio::test]
async fn find_connection_for_conversation_core_holds_to_the_conversations_account() {
    use crate::acp::manager::ConnectionManager;
    use crate::db::entities::conversation;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;
    use codeg_protocol::agent::AgentInstanceId;
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let folder = crate::db::test_helpers::seed_folder(&db, "/tmp/codeg-viewer-account").await;
    let conversation_id =
        crate::db::test_helpers::seed_conversation(&db, folder, AgentType::Codex).await;
    let mut row: conversation::ActiveModel = conversation::Entity::find_by_id(conversation_id)
        .one(&db.conn)
        .await
        .unwrap()
        .unwrap()
        .into();
    row.agent_instance = Set(Some("codex@work".to_owned()));
    row.external_id = Set(Some("shared-session".to_owned()));
    row.update(&db.conn).await.unwrap();

    let mgr = ConnectionManager::new();
    let dir = std::path::PathBuf::from("/tmp/codeg-viewer-account");
    for id in ["on-default", "on-work"] {
        mgr.insert_test_connection(id, AgentType::Codex, Some(dir.clone()), EventEmitter::Noop)
            .await;
        let state = mgr.get_state(id).await.expect("state present");
        state.write().await.external_id = Some("shared-session".to_owned());
    }
    mgr.connections
        .lock()
        .await
        .get_mut("on-work")
        .expect("inserted")
        .instance = "codex@work".parse::<AgentInstanceId>().unwrap();

    for _ in 0..4 {
        let by_session = acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            conversation_id,
            Some("shared-session"),
            AgentType::Codex,
            false,
        )
        .await
        .expect("ok")
        .expect("the conversation's own connection");
        assert_eq!(by_session.connection_id.as_deref(), Some("on-work"));
    }

    // Bound to the conversation: still only its own account's connection.
    for id in ["on-default", "on-work"] {
        let state = mgr.get_state(id).await.expect("state present");
        state.write().await.conversation_id = Some(conversation_id);
    }
    let by_conversation = acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        conversation_id,
        None,
        AgentType::Codex,
        false,
    )
    .await
    .expect("ok")
    .expect("the conversation's own connection");
    assert_eq!(by_conversation.connection_id.as_deref(), Some("on-work"));

    // Only the default account's connection is live: none is the viewer's.
    mgr.connections.lock().await.remove("on-work");
    assert!(acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        conversation_id,
        Some("shared-session"),
        AgentType::Codex,
        false,
    )
    .await
    .expect("ok")
    .is_none());
}

/// A conversation that went from Claude Code to Codex while a client was away:
/// the client looks it up as it remembers it.
#[tokio::test]
async fn a_conversation_is_found_by_what_it_runs_on_not_by_what_a_client_remembers() {
    use crate::acp::current_connection::testing::{add_move, set_agent};
    use crate::acp::ConversationConnectionInfo;
    use crate::db::entities::conversation_instance_move::MoveStatus;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use codeg_protocol::agent::AgentInstanceId;

    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-find-followed").await;
    let id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
    set_agent(&db.conn, id, AgentType::ClaudeCode, Some("s-claude")).await;
    let mgr = ConnectionManager::new();
    let find = |follow| {
        acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            id,
            Some("s-claude"),
            AgentType::ClaudeCode,
            follow,
        )
    };
    let on = |connection_id: Option<&str>, agent_type| {
        Some(ConversationConnectionInfo {
            connection_id: connection_id.map(str::to_owned),
            event_seq: 0,
            agent_type,
            agent_instance: AgentInstanceId::default_for(agent_type),
        })
    };
    // Nothing is live: one that follows is told what it goes on with.
    assert_eq!(find(false).await.unwrap(), None);
    assert_eq!(find(true).await.unwrap(), on(None, AgentType::ClaudeCode));

    // Codex is open and has yet to take the message; then it has.
    let sides = ["claude_code", "codex"];
    add_move(&db.conn, id, 1, sides, MoveStatus::Pending).await;
    mgr.insert_test_connection("c-codex", AgentType::Codex, None, EventEmitter::Noop)
        .await;
    mgr.bind_selection_conversation("c-codex", id, None)
        .await
        .unwrap();
    assert_eq!(find(false).await.unwrap(), None);
    let live = on(Some("c-codex"), AgentType::Codex);
    assert_eq!(find(true).await.unwrap(), live);
    set_agent(&db.conn, id, AgentType::Codex, Some("s-codex")).await;
    assert_eq!(find(false).await.unwrap(), None);
    assert_eq!(find(true).await.unwrap(), live);

    // Not bound to the conversation: found by the session its row holds.
    mgr.connections.lock().await.clear();
    mgr.insert_test_connection("c-held", AgentType::Codex, None, EventEmitter::Noop)
        .await;
    let state = mgr.get_state("c-held").await.unwrap();
    state.write().await.external_id = Some("s-codex".to_owned());
    let held = on(Some("c-held"), AgentType::Codex);
    assert_eq!(find(true).await.unwrap(), held);
    assert_eq!(find(false).await.unwrap(), None);

    // One that remembers it rightly needs no `follow`.
    let rightly = acp_find_connection_for_conversation_core(
        &mgr,
        &db.conn,
        id,
        Some("s-codex"),
        AgentType::Codex,
        false,
    )
    .await
    .unwrap();
    assert_eq!(rightly, held);
}

/// An options probe runs on the source the caller names, never on another
/// kind's; without one on what a session there would start on.
#[tokio::test]
async fn an_options_probe_runs_where_a_session_would() {
    use crate::sources::testing;

    let id = |raw: &str| -> codeg_protocol::agent::AgentInstanceId { raw.parse().unwrap() };
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let dir = tempfile::tempdir().unwrap();
    let probed = |instance, new_session| {
        probed_instance(&db, dir.path(), AgentType::Codex, instance, None, new_session)
    };
    assert_eq!(probed(Some(id("codex@x")), true).await.unwrap(), id("codex@x"));
    assert!(probed(Some(id("pi@x")), true).await.is_err());
    let none = probed(None, false).await.unwrap_err().to_string();
    assert!(none.contains("has no connection yet"), "{none}");

    let work = testing::add(&db, AgentType::Codex, "work").await;
    let spare = testing::add(&db, AgentType::Codex, "spare").await;
    assert_eq!(probed(None, true).await.unwrap(), work);
    testing::turn_off(&db, &work).await;
    assert_eq!(probed(None, true).await.unwrap(), spare);
    // Used up is no reason not to say what it offers.
    testing::take_down(&db, dir.path(), &spare).await;
    assert_eq!(probed(None, false).await.unwrap(), spare);
}
