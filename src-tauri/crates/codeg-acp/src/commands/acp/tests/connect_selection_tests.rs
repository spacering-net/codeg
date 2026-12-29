//! Connect selection tests.

use super::*;

use codeg_protocol::agent::{AgentInstanceId, PickReason};
use serde_json::{json, Value};

use crate::acp::connect_requests::Connected;
use crate::acp::current_connection::testing::add_move;
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::db::service::agent_instance_service::{self, InstancePatch};
use crate::db::service::conversation_service;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::models::ConversationSelection;
use crate::sources::testing as sources;

fn client() -> (Option<String>, BTreeMap<String, String>) {
    let mut v = BTreeMap::new();
    v.insert("model".to_string(), "default-model".to_string());
    v.insert("effort".to_string(), "high".to_string());
    (Some("default-mode".to_string()), v)
}

#[tokio::test]
async fn a_draft_is_told_the_folder_whose_path_it_opens_in() {
    let db = fresh_in_memory_db().await;
    let path = "/tmp/codeg-draft-folder";
    let folder = seed_folder(&db, path).await;
    assert_eq!(draft_folder_id(&db.conn, Some(path)).await, Some(folder));
    // Only an exact path: a subdirectory or another path is no folder.
    assert_eq!(
        draft_folder_id(&db.conn, Some("/tmp/codeg-draft-folder/sub")).await,
        None
    );
    assert_eq!(draft_folder_id(&db.conn, Some("")).await, None);
    assert_eq!(draft_folder_id(&db.conn, None).await, None);
    // A folder removed from the workspace is not one.
    crate::db::service::folder_service::soft_delete_folder(&db.conn, folder)
        .await
        .unwrap();
    assert_eq!(draft_folder_id(&db.conn, Some(path)).await, None);
}

#[tokio::test]
async fn a_stored_selection_is_replayed_alone() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-1179-connect").await;
    let conv = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
        .await
        .unwrap();
    let mut values = BTreeMap::new();
    values.insert("model".to_string(), "picked".to_string());
    conversation_service::set_selector_state(
        &db.conn,
        conv.id,
        &ConversationSelection {
            mode_id: None,
            composer_mode_id: Some("plan".into()),
            picked_mode: Some("build".into()),
            config_values: values.clone(),
            // What nobody chose isn't replayed.
            unchosen: BTreeMap::from([
                ("mode".to_string(), "auto".to_string()),
                ("effort".to_string(), "high".to_string()),
            ]),
        },
    )
    .await
    .unwrap();
    let manager = ConnectionManager::new();
    let (mode, vals) = client();
    let sel = resolve_connect_selection(
        &db.conn,
        &manager,
        &AgentInstanceId::default_for(AgentType::Codex),
        Some(conv.id),
        None,
        mode,
        vals,
    )
    .await;
    // Neither the default's mode nor its extra option leaks in.
    assert_eq!(sel.mode_id, None);
    assert_eq!(sel.config_values, values);
    assert_eq!(sel.row_id, Some(conv.id));
    // The row's folder rides along for `session.open.before`.
    assert_eq!(sel.folder_id, Some(folder));
    assert_eq!(sel.composer_mode_id.as_deref(), Some("plan"));
    // Only what was saved as the user's own pick is that.
    assert_eq!(sel.picked_mode.as_deref(), Some("build"));
}

#[tokio::test]
async fn drafts_legacy_rows_and_other_agents_fall_back_as_specified() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-1179-connect-legacy").await;
    let conv = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
        .await
        .unwrap();
    let manager = ConnectionManager::new();
    let (mode, vals) = client();

    // Legacy ordinary row → the client's default, bound to the row.
    let sel = resolve_connect_selection(
        &db.conn,
        &manager,
        &AgentInstanceId::default_for(AgentType::Codex),
        Some(conv.id),
        None,
        mode.clone(),
        vals.clone(),
    )
    .await;
    assert_eq!(sel.mode_id, mode);
    assert_eq!(sel.picked_mode, mode, "a client's default is the user's own pick");
    assert_eq!(sel.config_values, vals);
    assert_eq!(sel.row_id, Some(conv.id));

    // Another agent / unknown row → treated as a draft.
    let sel = resolve_connect_selection(
        &db.conn,
        &manager,
        &AgentInstanceId::default_for(AgentType::ClaudeCode),
        Some(conv.id),
        None,
        mode.clone(),
        vals.clone(),
    )
    .await;
    assert_eq!(sel.row_id, None);
    assert_eq!(sel.config_values, vals);

    // A legacy task conversation whose task names another agent → nothing.
    let task = crate::db::service::work_task_service::create(
        &db.conn,
        crate::models::WorkTaskDraft {
            folder_id: folder,
            title: "t".into(),
            config: serde_json::json!({
                "display_text": "x",
                "prompt_blocks": [{ "type": "text", "text": "x" }],
                "agent_type": "claude_code",
            }),
        },
    )
    .await
    .unwrap();
    {
        use crate::db::entities::work_task;
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        work_task::Entity::update_many()
            .col_expr(work_task::Column::ConversationId, Expr::value(Some(conv.id)))
            .filter(work_task::Column::Id.eq(task.id))
            .exec(&db.conn)
            .await
            .unwrap();
    }
    let sel = resolve_connect_selection(
        &db.conn,
        &manager,
        &AgentInstanceId::default_for(AgentType::Codex),
        Some(conv.id),
        None,
        mode,
        vals,
    )
    .await;
    assert_eq!(sel.row_id, Some(conv.id));
    assert_eq!(sel.mode_id, None);
    assert!(sel.config_values.is_empty());
}

/// Gives conversation `id` the instance column `instance` and, with
/// `session`, the session it holds.
async fn mark_conversation(
    db: &AppDatabase,
    id: i32,
    instance: Option<&str>,
    session: Option<&str>,
) {
    use crate::db::entities::conversation;
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};
    let mut row: conversation::ActiveModel = conversation::Entity::find_by_id(id)
        .one(&db.conn)
        .await
        .unwrap()
        .unwrap()
        .into();
    row.agent_instance = Set(instance.map(str::to_owned));
    row.external_id = Set(session.map(str::to_owned));
    row.update(&db.conn).await.unwrap();
}

#[tokio::test]
async fn a_connect_runs_on_the_instance_its_conversation_recorded() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-instance").await;
    let conv = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
        .await
        .unwrap();
    mark_conversation(&db, conv.id, Some("codex@work"), Some("s-work")).await;
    let work: AgentInstanceId = "codex@work".parse().unwrap();
    let other: AgentInstanceId = "codex@other".parse().unwrap();

    // The row's instance, found by id, whether the client names it or not …
    for requested in [None, Some(work.clone())] {
        let by_id =
            resolve_connect_instance(&db.conn, AgentType::Codex, Some(conv.id), None, requested)
                .await
                .unwrap();
        assert_eq!(by_id, work);
    }
    // … or, resuming with no conversation id, by the session it holds.
    let by_session =
        resolve_connect_instance(&db.conn, AgentType::Codex, None, Some("s-work"), None)
            .await
            .unwrap();
    assert_eq!(by_session, work);
    // A pick of another account is refused, not followed.
    let refused =
        resolve_connect_instance(&db.conn, AgentType::Codex, Some(conv.id), None, Some(other))
            .await
            .unwrap_err();
    assert!(refused.to_string().contains("codex@work"), "{refused}");
    assert_eq!(
        instance_of_conversation(&db.conn, conv.id, AgentType::Codex)
            .await
            .unwrap(),
        work
    );
}

/// A session copied to another account keeps its id: a connect that names
/// the account opens that account's conversation of it.
#[tokio::test]
async fn a_session_two_accounts_hold_is_the_named_ones() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-copies").await;
    let default = AgentInstanceId::default_for(AgentType::Codex);
    let work: AgentInstanceId = "codex@work".parse().unwrap();
    let manager = ConnectionManager::new();
    let mut rows = Vec::new();
    for column in [None, Some("codex@work")] {
        let conv = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .unwrap();
        mark_conversation(&db, conv.id, column, Some("s-both")).await;
        rows.push(conv.id);
    }
    for (instance, row) in [(&default, rows[0]), (&work, rows[1])] {
        let resolved = resolve_connect_instance(
            &db.conn,
            AgentType::Codex,
            None,
            Some("s-both"),
            Some(instance.clone()),
        )
        .await
        .unwrap();
        assert_eq!(resolved, *instance);
        let sel = resolve_connect_selection(
            &db.conn,
            &manager,
            instance,
            None,
            Some("s-both"),
            None,
            BTreeMap::new(),
        )
        .await;
        assert_eq!(sel.row_id, Some(row), "{instance}");
    }
    // An account with no conversation of it is refused, not started on it.
    let other: AgentInstanceId = "codex@other".parse().unwrap();
    assert!(resolve_connect_instance(
        &db.conn,
        AgentType::Codex,
        None,
        Some("s-both"),
        Some(other),
    )
    .await
    .is_err());
}

#[tokio::test]
async fn a_conversation_that_recorded_no_instance_runs_on_the_default_one() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-no-instance").await;
    let default = AgentInstanceId::default_for(AgentType::Codex);
    let work: AgentInstanceId = "codex@work".parse().unwrap();

    // A row from before instances (NULL) that holds a session ran on the
    // default account: the client cannot move it.
    let legacy = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
        .await
        .unwrap();
    mark_conversation(&db, legacy.id, None, Some("s-legacy")).await;
    let resumed = resolve_connect_instance(
        &db.conn,
        AgentType::Codex,
        Some(legacy.id),
        Some("s-legacy"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(resumed, default);
    assert!(resolve_connect_instance(
        &db.conn,
        AgentType::Codex,
        Some(legacy.id),
        Some("s-legacy"),
        Some(work.clone()),
    )
    .await
    .is_err());
    assert_eq!(
        instance_of_conversation(&db.conn, legacy.id, AgentType::Codex)
            .await
            .unwrap(),
        default
    );
    assert_eq!(
        instance_of_conversation(&db.conn, 9_999, AgentType::Codex)
            .await
            .unwrap(),
        default
    );

    // A draft starts on the client's pick.
    let draft =
        resolve_connect_instance(&db.conn, AgentType::Codex, None, None, Some(work.clone()))
            .await
            .unwrap();
    assert_eq!(draft, work);
    let unpicked = resolve_connect_instance(&db.conn, AgentType::Codex, None, None, None)
        .await
        .unwrap();
    assert_eq!(unpicked, default);

    // A pick of another agent's account is refused.
    let claude: AgentInstanceId = "claude_code@work".parse().unwrap();
    assert!(
        resolve_connect_instance(&db.conn, AgentType::Codex, None, None, Some(claude))
            .await
            .is_err()
    );
}

/// A connect opens a conversation only on the account its creator wrote
/// with it: a row written on an added account refuses the default one and
/// takes its own; a row written without one (the default account) refuses
/// an added one, even before it ever held a session. Nothing is written.
#[tokio::test]
async fn a_connect_is_held_to_the_account_the_row_was_created_with() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-created-on").await;
    let work: AgentInstanceId = "codex@work".parse().unwrap();
    let default = AgentInstanceId::default_for(AgentType::Codex);
    let connect = |id: i32, requested: AgentInstanceId| {
        resolve_connect_instance(&db.conn, AgentType::Codex, Some(id), None, Some(requested))
    };

    let on_work = conversation_service::create_on_instance(
        &db.conn,
        folder,
        AgentType::Codex,
        Some(&work),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(connect(on_work.id, default.clone()).await.is_err());
    assert_eq!(connect(on_work.id, work.clone()).await.unwrap(), work);

    let plain = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
        .await
        .unwrap();
    assert!(connect(plain.id, work.clone()).await.is_err());
    assert_eq!(connect(plain.id, default.clone()).await.unwrap(), default);
    assert_eq!(
        instance_of_conversation(&db.conn, plain.id, AgentType::Codex)
            .await
            .unwrap(),
        default
    );
}

// ── Where a person's connect opens a conversation ───────────────────────

const CLAUDE: AgentType = AgentType::ClaudeCode;

/// A person opens `conversation_id`, or a new conversation, on `requested`
/// when they picked one.
async fn opens(
    db: &AppDatabase,
    conversation_id: Option<i32>,
    requested: Option<&AgentInstanceId>,
) -> Result<ConnectOn, AcpError> {
    let data_dir = tempfile::tempdir().unwrap();
    resolve_connect(
        &ConnectionManager::new(),
        db,
        data_dir.path(),
        &EventEmitter::Noop,
        CLAUDE,
        conversation_id,
        None,
        requested.cloned(),
        None,
        "main",
    )
    .await
}

fn begins(instance: &AgentInstanceId, reason: PickReason) -> ConnectOn {
    ConnectOn::New {
        instance: instance.clone(),
        reason: Some(reason),
    }
}

/// What a client is told of a connect with nothing to open on.
fn refused(opened: Result<ConnectOn, AcpError>) -> (Value, Value) {
    match opened {
        Err(AcpError::NoSource(refused)) => {
            let refused = *refused;
            let params = refused.params.map(|params| *params);
            (json!(refused.code), params.unwrap_or_default())
        }
        opened => panic!("{opened:?}"),
    }
}

/// Whether the user is known to have picked `on`.
async fn was_chosen(db: &AppDatabase, on: &AgentInstanceId) -> bool {
    let row = agent_instance_service::get_row(&db.conn, on).await.unwrap();
    row.expect("its row").last_chosen_at.is_some()
}

#[tokio::test]
async fn a_new_conversation_opens_where_the_rules_say_or_where_it_was_picked() {
    let db = fresh_in_memory_db().await;
    let work = sources::add(&db, CLAUDE, "work").await;
    let opened = opens(&db, None, None).await.unwrap();
    assert_eq!(opened, begins(&work, PickReason::Only));

    let spare = sources::add(&db, CLAUDE, "spare").await;
    let opened = opens(&db, None, None).await.unwrap();
    let ConnectOn::New { reason, .. } = &opened else {
        panic!("{opened:?}");
    };
    assert!(matches!(reason, Some(PickReason::Rule { .. })), "{reason:?}");
    assert!(!was_chosen(&db, &work).await);

    let opened = opens(&db, None, Some(&spare)).await.unwrap();
    assert_eq!(opened, begins(&spare, PickReason::ByHand));
    assert!(was_chosen(&db, &spare).await);
}

#[tokio::test]
async fn a_new_conversation_with_nothing_to_open_on_says_what_is_the_matter() {
    let db = fresh_in_memory_db().await;
    let (code, params) = refused(opens(&db, None, None).await);
    assert_eq!(code, json!("no_source"));
    assert!(!params["why"].is_null(), "{params}");

    let work = sources::add(&db, CLAUDE, "work").await;
    let by_hand_only = InstancePatch {
        auto_use: Some(false),
        ..InstancePatch::default()
    };
    agent_instance_service::update(&db.conn, &work, by_hand_only)
        .await
        .unwrap();
    let asks = (json!("source_ask"), json!({ "candidates": [work] }));
    assert_eq!(refused(opens(&db, None, None).await), asks);

    // The one picked isn't replaced by another.
    sources::add(&db, CLAUDE, "spare").await;
    sources::turn_off(&db, &work).await;
    let gone = json!({ "instance": work, "because": "turned_off" });
    let opened = opens(&db, None, Some(&work)).await;
    assert_eq!(refused(opened), (json!("source_gone"), gone));

    let codex = AgentInstanceId::default_for(AgentType::Codex);
    let opened = opens(&db, None, Some(&codex)).await;
    assert!(
        matches!(&opened, Err(error) if !matches!(error, AcpError::NoSource(_))),
        "{opened:?}"
    );
}

#[tokio::test]
async fn a_conversation_that_has_not_begun_is_picked_for_until_it_does() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-not-begun").await;
    let id = seed_conversation(&db, folder, CLAUDE).await;
    let work = sources::add(&db, CLAUDE, "work").await;
    let recorded = || async {
        let row = conversation_service::get_by_id(&db.conn, id).await.unwrap();
        let remembered = conversation_source_service::get(&db.conn, id).await.unwrap();
        let remembered = remembered.expect("its row");
        (
            row.agent_instance,
            conversation_source_service::reason_of(&remembered),
            conversation_source_service::next_of(&remembered),
        )
    };
    let opened = opens(&db, Some(id), None).await.unwrap();
    assert_eq!(opened, begins(&work, PickReason::Only));
    let on = (Some(work.clone()), Some(PickReason::Only), None);
    assert_eq!(recorded().await, on);

    // What was picked before is no longer there.
    let spare = sources::add(&db, CLAUDE, "spare").await;
    sources::turn_off(&db, &work).await;
    let opened = opens(&db, Some(id), None).await.unwrap();
    assert_eq!(opened, begins(&spare, PickReason::Only));

    // The user picks one in it.
    let other = sources::add(&db, CLAUDE, "other").await;
    let next = NextSource::new(other.clone(), None);
    conversation_source_service::set_next(&db.conn, id, Some(&next))
        .await
        .unwrap();
    for _ in 0..2 {
        let opened = opens(&db, Some(id), None).await.unwrap();
        assert_eq!(opened, begins(&other, PickReason::ByHand));
        let on = (Some(other.clone()), Some(PickReason::ByHand), None);
        assert_eq!(recorded().await, on);
    }
    assert!(was_chosen(&db, &other).await);
    sources::turn_off(&db, &other).await;
    let (code, _) = refused(opens(&db, Some(id), None).await);
    assert_eq!(code, json!("source_gone"));
}

#[tokio::test]
async fn a_conversation_that_has_begun_opens_on_its_own_source() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-begun").await;
    let id = seed_conversation(&db, folder, CLAUDE).await;
    let work = sources::add(&db, CLAUDE, "work").await;
    let spare = sources::add(&db, CLAUDE, "spare").await;
    mark_conversation(&db, id, Some(&spare.to_string()), Some("s-1")).await;
    let on = ConnectOn::New {
        instance: spare.clone(),
        reason: None,
    };
    assert_eq!(opens(&db, Some(id), None).await.unwrap(), on);
    assert_eq!(opens(&db, Some(id), Some(&spare)).await.unwrap(), on);
    assert!(opens(&db, Some(id), Some(&work)).await.is_err());
}

// ── What a connect goes by ──────────────────────────────────────────────

/// What a client asks for that takes the conversation to be Claude Code's.
fn as_claude(session_id: &str) -> ConnectWish {
    let (mode_id, config_values) = client();
    ConnectWish {
        agent_type: CLAUDE,
        session_id: Some(session_id.to_owned()),
        agent_instance: Some("claude_code@work".parse().unwrap()),
        mode_id,
        config_values,
    }
}

#[tokio::test]
async fn a_connect_with_the_wrong_agent_is_led_to_the_right_one_or_refused() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-followed").await;
    let id = seed_conversation(&db, folder, AgentType::Codex).await;
    mark_conversation(&db, id, Some("codex@work"), Some("s-codex")).await;
    let manager = ConnectionManager::new();
    let by = |id, follow| connect_by(&manager, &db.conn, id, follow, as_claude("s-claude"));

    let refused = by(Some(id), false).await.unwrap_err().to_string();
    let kinds = format!("runs on {} now, not on {CLAUDE}", AgentType::Codex);
    assert!(refused.contains(&kinds), "{refused}");
    // Nothing the client says of Claude Code reaches Codex.
    let codex = ConnectWish {
        agent_type: AgentType::Codex,
        session_id: Some("s-codex".to_owned()),
        agent_instance: None,
        mode_id: None,
        config_values: BTreeMap::new(),
    };
    assert_eq!(by(Some(id), true).await.unwrap(), ConnectBy::Wish(codex));

    let work: AgentInstanceId = "codex@work".parse().unwrap();
    let _commands = manager
        .insert_test_connection_on("c-codex", work.clone(), None, EventEmitter::Noop)
        .await;
    manager
        .bind_selection_conversation("c-codex", id, None)
        .await
        .unwrap();
    let open = Connected::new("c-codex".to_owned(), false, work);
    assert_eq!(by(Some(id), true).await.unwrap(), ConnectBy::Open(open));
    assert!(by(Some(id), false).await.is_err());

    // A draft is what the client says.
    let draft = ConnectBy::Wish(as_claude("s-claude"));
    for unknown in [None, Some(-3), Some(9_999)] {
        for follow in [false, true] {
            assert_eq!(by(unknown, follow).await.unwrap(), draft);
        }
    }
}

/// The conversation is on its way to Codex, which has yet to take a message. A
/// client that doesn't follow it but knows that is led to the open connection.
#[tokio::test]
async fn a_connect_with_the_agent_a_conversation_goes_to_gets_its_connection() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-on-its-way").await;
    let id = seed_conversation(&db, folder, CLAUDE).await;
    let manager = ConnectionManager::new();
    let sides = ["claude_code", "codex@work"];
    add_move(&db.conn, id, 1, sides, MoveStatus::Pending).await;
    let work: AgentInstanceId = "codex@work".parse().unwrap();
    let _commands = manager
        .insert_test_connection_on("c-codex", work.clone(), None, EventEmitter::Noop)
        .await;
    manager
        .bind_selection_conversation("c-codex", id, None)
        .await
        .unwrap();
    let as_codex = |instance: Option<&str>| {
        let asked = ConnectWish {
            agent_type: AgentType::Codex,
            agent_instance: instance.map(|id| id.parse().unwrap()),
            ..as_claude("s-claude")
        };
        connect_by(&manager, &db.conn, Some(id), false, asked)
    };

    let open = ConnectBy::Open(Connected::new("c-codex".to_owned(), false, work));
    assert_eq!(as_codex(None).await.unwrap(), open);
    assert_eq!(as_codex(Some("codex@work")).await.unwrap(), open);
    assert!(as_codex(Some("codex@spare")).await.is_err());
}

#[tokio::test]
async fn a_connect_that_follows_opens_the_session_and_the_source_of_the_row() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/codeg-connect-followed-same").await;
    let id = seed_conversation(&db, folder, CLAUDE).await;
    let manager = ConnectionManager::new();
    let by = |follow| connect_by(&manager, &db.conn, Some(id), follow, as_claude("s-old"));

    // It hasn't begun: the client's pick holds.
    let asked = ConnectBy::Wish(as_claude("s-old"));
    assert_eq!(by(true).await.unwrap(), asked);

    mark_conversation(&db, id, Some("claude_code@spare"), Some("s-now")).await;
    assert_eq!(by(false).await.unwrap(), asked);
    let followed = ConnectWish {
        agent_instance: None,
        ..as_claude("s-now")
    };
    assert_eq!(by(true).await.unwrap(), ConnectBy::Wish(followed));
}
