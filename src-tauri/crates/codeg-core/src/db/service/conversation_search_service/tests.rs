use super::*;
use crate::db::service::{conversation_service, conversation_tag_service};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::models::conversation_search::{
    ConversationSearchHit, ConversationSearchQuery, ConversationSearchResults, MARK_CLOSE,
    MARK_OPEN,
};

async fn exec(db: &AppDatabase, statement: &str) {
    db.conn
        .execute_unprepared(statement)
        .await
        .expect(statement);
}

async fn number(db: &AppDatabase, query: &str) -> i64 {
    db.conn
        .query_one_raw(sql(query, []))
        .await
        .expect(query)
        .expect("a row")
        .try_get_by_index(0)
        .expect("a number")
}

async fn seed() -> (AppDatabase, i32) {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/tmp/search").await;
    (db, folder)
}

async fn conversation(db: &AppDatabase, folder: i32) -> i32 {
    seed_conversation(db, folder, AgentType::Codex).await
}

/// The user's message `body`, the item `<segment>:<body>`, in a turn of its
/// own at `at`.
fn said(segment: &str, body: &str, at: i64) -> NewMessage {
    NewMessage {
        item_id: format!("{segment}:{body}"),
        from_user: true,
        body: body.to_owned(),
        at: millis(at),
        turn_at: millis(at),
    }
}

fn all_said(segment: &str, messages: &[(&str, i64)]) -> Vec<NewMessage> {
    messages
        .iter()
        .map(|(body, at)| said(segment, body, *at))
        .collect()
}

fn answered(item_id: &str, body: &str, at: i64, turn_at: i64) -> NewMessage {
    NewMessage {
        item_id: item_id.to_owned(),
        from_user: false,
        body: body.to_owned(),
        at: millis(at),
        turn_at: millis(turn_at),
    }
}

async fn begin(db: &AppDatabase, id: i32) -> ReadTicket {
    begin_read(&db.conn, id)
        .await
        .expect("begin")
        .expect("a conversation that is searched")
}

async fn finish(db: &AppDatabase, ticket: &ReadTicket, messages: &[NewMessage]) -> Stored {
    let said = Said {
        messages: messages.to_vec(),
        ..Default::default()
    };
    store(&db.conn, ticket, &said).await.expect("store")
}

async fn read(db: &AppDatabase, id: i32, messages: &[NewMessage]) {
    let ticket = begin(db, id).await;
    assert_eq!(finish(db, &ticket, messages).await, Stored::Kept);
}

/// A row as the migration moved it.
async fn from_before(db: &AppDatabase, id: i32, part: &str, role: &str, body: &str, at: i64) {
    doc::Entity::insert(doc::ActiveModel {
        id: NotSet,
        conversation_id: Set(id),
        item_id: Set(format!("old:{part}")),
        role: Set(role.to_owned()),
        body: Set(body.to_owned()),
        at: Set(at),
    })
    .exec(&db.conn)
    .await
    .expect("insert");
}

async fn rows(db: &AppDatabase, id: i32) -> Vec<doc::Model> {
    doc::Entity::find()
        .filter(doc::Column::ConversationId.eq(id))
        .order_by_asc(doc::Column::Body)
        .all(&db.conn)
        .await
        .expect("rows")
}

async fn texts(db: &AppDatabase, id: i32) -> Vec<String> {
    rows(db, id).await.into_iter().map(|row| row.body).collect()
}

async fn items(db: &AppDatabase, id: i32) -> Vec<String> {
    rows(db, id)
        .await
        .into_iter()
        .map(|row| row.item_id)
        .collect()
}

async fn all_due(db: &AppDatabase) -> Vec<i32> {
    due(&db.conn, 100).await.expect("due")
}

/// The full-text index has what the rows say, no more and no less.
async fn index_is_sound(db: &AppDatabase) {
    exec(
        db,
        "INSERT INTO conversation_search_fts(conversation_search_fts, rank) \
         VALUES ('integrity-check', 1)",
    )
    .await;
}

// ── what a read keeps and drops ─────────────────────────────────────────────

#[tokio::test]
async fn what_a_read_lacks_goes_only_from_between_what_it_has() {
    let (db, folder) = seed().await;
    let [a, b, c, d] = [("A", 1), ("B", 2), ("C", 3), ("D", 4)];
    let all = vec!["A", "B", "C", "D"];
    let two_segments = [all_said("s0", &[a, b]), all_said("s1", &[c])].concat();
    for (name, before, now, left) in [
        (
            "rewound to the middle in a terminal",
            all_said("s0", &[a, b, c]),
            all_said("s0", &[a, d]),
            vec!["A", "D"],
        ),
        (
            "what came before is lost",
            all_said("s0", &[a, b, c]),
            all_said("s0", &[c, d]),
            all.clone(),
        ),
        (
            "the read was cut short",
            all_said("s0", &[a, b, c]),
            all_said("s0", &[a]),
            vec!["A", "B", "C"],
        ),
        (
            "a segment is lost",
            two_segments,
            all_said("s1", &[c, d]),
            all.clone(),
        ),
        (
            "nothing could be read",
            all_said("s0", &[a, b, c]),
            Vec::new(),
            vec!["A", "B", "C"],
        ),
        // The known limit: it can't be told from one that lost what came
        // before.
        (
            "cleared in a terminal",
            all_said("s0", &[a, b, c]),
            all_said("s0", &[d]),
            all.clone(),
        ),
    ] {
        let id = conversation(&db, folder).await;
        read(&db, id, &before).await;
        read(&db, id, &now).await;
        assert_eq!(texts(&db, id).await, left, "{name}");
    }
    index_is_sound(&db).await;
}

#[tokio::test]
async fn a_rewind_in_codeg_takes_the_rest_and_refuses_a_read_from_before_it() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    read(&db, id, &all_said("s0", &[("A", 1), ("B", 2), ("C", 3)])).await;
    from_before(&db, id, "7", "user", "O", 2).await;
    let begun = begin(&db, id).await;
    forget_from(&db.conn, id, millis(2), &[], &[])
        .await
        .expect("forget");
    assert_eq!(texts(&db, id).await, ["A"]);
    let late = all_said("s0", &[("A", 1), ("B", 2)]);
    assert_eq!(finish(&db, &begun, &late).await, Stored::Refused);
    assert_eq!(texts(&db, id).await, ["A"]);

    // Of a conversation that was never read, too.
    let id = conversation(&db, folder).await;
    let begun = begin(&db, id).await;
    assert_eq!(begun.revision, 0);
    forget_from(&db.conn, id, millis(1), &[], &[])
        .await
        .expect("forget");
    let late = all_said("s0", &[("A", 1)]);
    assert_eq!(finish(&db, &begun, &late).await, Stored::Refused);
    assert!(texts(&db, id).await.is_empty());
    assert!(all_due(&db).await.contains(&id));
    index_is_sound(&db).await;
}

/// Codex writes a message down a moment before Codeg shows it.
#[tokio::test]
async fn what_a_rewind_cut_goes_though_the_agent_dates_it_earlier() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    read(&db, id, &all_said("s0", &[("A", 1), ("B", 2), ("C", 5)])).await;
    forget_from(&db.conn, id, millis(3), &["s0:B", "s0:C"], &[])
        .await
        .expect("forget");
    assert_eq!(texts(&db, id).await, ["A"]);
    index_is_sound(&db).await;
}

/// Pi goes on in a new session, and names what is left after it.
#[tokio::test]
async fn what_a_rewind_left_is_the_same_message_under_its_new_name() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    let session = |name: &str, said: &[(&str, i64)]| all_said(&format!("s0:pi:{name}"), said);
    let before = session("old", &[("A", 1), ("B", 2), ("C", 3)]);
    read(&db, id, &before).await;
    let kept = rows(&db, id).await[0].id;
    let after = session("new", &[("A", 1), ("B", 2), ("D", 9)]);
    let renamed: Vec<(&str, &str)> = before[..2]
        .iter()
        .zip(&after)
        .map(|(from, to)| (from.item_id.as_str(), to.item_id.as_str()))
        .collect();
    forget_from(&db.conn, id, millis(3), &[], &renamed)
        .await
        .expect("forget");
    assert_eq!(texts(&db, id).await, ["A", "B"]);
    read(&db, id, &after).await;
    assert_eq!(texts(&db, id).await, ["A", "B", "D"]);
    assert_eq!(rows(&db, id).await[0].id, kept);

    // Another process read the new session first.
    let id = conversation(&db, folder).await;
    read(&db, id, &before).await;
    read(&db, id, &after).await;
    assert_eq!(texts(&db, id).await, ["A", "A", "B", "D"]);
    forget_from(&db.conn, id, millis(3), &[], &renamed)
        .await
        .expect("forget");
    assert_eq!(texts(&db, id).await, ["A", "B"]);
    index_is_sound(&db).await;
}

/// A message that got no answer is sent again where the conversation goes on.
#[tokio::test]
async fn what_the_transcript_took_back_goes_though_nothing_comes_after_it() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    read(&db, id, &all_said("s0", &[("A", 1), ("B", 2)])).await;
    let mut messages = all_said("s0", &[("A", 1)]);
    messages.extend(all_said("s1", &[("B", 3)]));
    let said = Said {
        messages,
        taken_back: vec!["s0:B".to_owned()],
        in_part: false,
    };
    let ticket = begin(&db, id).await;
    store(&db.conn, &ticket, &said).await.expect("store");
    assert_eq!(items(&db, id).await, ["s0:A", "s1:B"]);
    index_is_sound(&db).await;
}

#[tokio::test]
async fn what_was_read_in_part_is_kept_and_tried_again() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    let said = Said {
        messages: all_said("s1", &[("B", 2)]),
        in_part: true,
        ..Default::default()
    };
    // Three times, as any that fails.
    for left in [vec![id], vec![id], Vec::new()] {
        let (ticket, late) = (begin(&db, id).await, begin(&db, id).await);
        assert_eq!(store(&db.conn, &ticket, &said).await.expect("store"), Stored::Kept);
        assert_eq!(store(&db.conn, &late, &said).await.expect("store"), Stored::Refused);
        assert_eq!(texts(&db, id).await, ["B"]);
        assert_eq!(all_due(&db).await, left);
    }
}

#[tokio::test]
async fn text_from_before_the_migration_is_replaced_only_by_the_message_it_is() {
    let (db, folder) = seed().await;

    // The same words much later are another message.
    let id = conversation(&db, folder).await;
    from_before(&db, id, "0", "user", "go", 1).await;
    read(&db, id, &all_said("s1", &[("go", 9)])).await;
    assert_eq!(items(&db, id).await.len(), 2);

    // One answer in its turn is that answer, whatever it says now; the row
    // keeps its id.
    let id = conversation(&db, folder).await;
    from_before(&db, id, "0", "agent", "x y", 1).await;
    let before = rows(&db, id).await[0].id;
    read(&db, id, &[answered("s0:a", "x", 5, 1)]).await;
    let now = rows(&db, id).await;
    assert_eq!(now.len(), 1);
    assert_eq!(
        (now[0].id, now[0].item_id.as_str(), now[0].body.as_str()),
        (before, "s0:a", "x")
    );
    assert_eq!(now[0].at, 5);

    // Of several in a turn, the one with the same words, however they are
    // spaced; the other stays.
    let id = conversation(&db, folder).await;
    from_before(&db, id, "0", "agent", "first", 1).await;
    from_before(&db, id, "1", "agent", "second one", 1).await;
    read(&db, id, &[answered("s0:b", "second\n\none", 3, 1)]).await;
    assert_eq!(items(&db, id).await, ["old:0", "s0:b"]);

    // What was said on the way to a reply isn't kept any more; what is older
    // or newer than all that was read stays.
    let id = conversation(&db, folder).await;
    for (part, at) in [("0", 1), ("1", 3), ("2", 9)] {
        from_before(&db, id, part, "agent", "a note", at).await;
    }
    let turn = [
        all_said("s0", &[("go", 2)]).remove(0),
        answered("s0:a", "done", 4, 4),
    ];
    read(&db, id, &turn).await;
    assert_eq!(items(&db, id).await, ["old:0", "old:2", "s0:a", "s0:go"]);

    // Between two segments neither was read.
    let id = conversation(&db, folder).await;
    from_before(&db, id, "0", "agent", "a note", 3).await;
    let mut segments = all_said("s0", &[("a", 1), ("b", 2)]);
    segments.extend(all_said("s1", &[("c", 4), ("d", 5)]));
    read(&db, id, &segments).await;
    assert!(items(&db, id).await.contains(&"old:0".to_owned()));

    // No times: by the words, and by nothing else.
    let id = conversation(&db, folder).await;
    from_before(&db, id, "0", "user", "p", 0).await;
    from_before(&db, id, "1", "user", "q", 0).await;
    read(&db, id, &all_said("s0", &[("q", 0), ("p", 0)])).await;
    assert_eq!(items(&db, id).await, ["s0:p", "s0:q"]);
    let id = conversation(&db, folder).await;
    from_before(&db, id, "0", "user", "p", 0).await;
    read(&db, id, &all_said("s0", &[("q", 0)])).await;
    assert_eq!(items(&db, id).await, ["old:0", "s0:q"]);

    // Read already, the message is there once.
    let id = conversation(&db, folder).await;
    read(&db, id, &all_said("s0", &[("p", 1)])).await;
    from_before(&db, id, "0", "user", "p", 1).await;
    read(&db, id, &all_said("s0", &[("p", 1)])).await;
    assert_eq!(items(&db, id).await, ["s0:p"]);
    index_is_sound(&db).await;
}

#[tokio::test]
async fn what_has_not_changed_is_not_written_again() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    let mut messages = all_said("s0", &[("the first", 1), ("the second", 2)]);
    read(&db, id, &messages).await;
    let ids: Vec<i64> = rows(&db, id).await.iter().map(|row| row.id).collect();

    let before = number(&db, "SELECT total_changes()").await;
    read(&db, id, &messages).await;
    let after = number(&db, "SELECT total_changes()").await;
    assert_eq!(after - before, 1, "only that it was read");

    messages[1].body = "the second, edited".to_owned();
    read(&db, id, &messages).await;
    assert_eq!(texts(&db, id).await, ["the first", "the second, edited"]);
    let now: Vec<i64> = rows(&db, id).await.iter().map(|row| row.id).collect();
    assert_eq!(now, ids);
    index_is_sound(&db).await;
}

#[tokio::test]
async fn an_item_named_twice_is_kept_once_and_long_conversations_whole() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    let mut messages: Vec<NewMessage> = (0..450)
        .map(|n| answered(&format!("s0:{n}"), &format!("answer {n}"), n, n))
        .collect();
    messages.push(messages[0].clone());
    read(&db, id, &messages).await;
    assert_eq!(rows(&db, id).await.len(), 450);
    // All but the ends went from the transcript.
    let ends = [messages[0].clone(), messages[449].clone()];
    read(&db, id, &ends).await;
    assert_eq!(texts(&db, id).await, ["answer 0", "answer 449"]);
}

#[tokio::test]
async fn a_read_is_refused_when_what_it_read_from_changed() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    let message = all_said("s0", &[("A", 1)]);

    // Another process was first.
    let begun = begin(&db, id).await;
    read(&db, id, &message).await;
    assert_eq!(finish(&db, &begun, &message).await, Stored::Refused);
    // It is on another session.
    let begun = begin(&db, id).await;
    exec(&db, "UPDATE conversation SET external_id = 'another'").await;
    assert_eq!(finish(&db, &begun, &message).await, Stored::Refused);
    // It went on: what was read is kept, and it is read again.
    let begun = begin(&db, id).await;
    exec(
        &db,
        "UPDATE conversation SET updated_at = '2026-12-02T00:00:00+00:00'",
    )
    .await;
    assert_eq!(finish(&db, &begun, &message).await, Stored::Kept);
    assert_eq!(all_due(&db).await, [id]);
    // It is due to be read again.
    let begun = begin(&db, id).await;
    mark_stale(&db.conn, Some(id)).await.expect("mark");
    assert_eq!(finish(&db, &begun, &message).await, Stored::Refused);
    let begun = begin(&db, id).await;
    let first = conversation(&db, folder).await;
    let its_first = begin(&db, first).await;
    mark_stale(&db.conn, None).await.expect("mark");
    assert_eq!(finish(&db, &begun, &message).await, Stored::Refused);
    assert_eq!(finish(&db, &its_first, &message).await, Stored::Refused);
    // It was deleted.
    let begun = begin(&db, id).await;
    conversation_service::soft_delete(&db.conn, id)
        .await
        .expect("delete");
    assert_eq!(finish(&db, &begun, &message).await, Stored::Refused);
    assert_eq!(begin_read(&db.conn, id).await.expect("begin"), None);
}

// ── a session that changes rows ─────────────────────────────────────────────

async fn moved(db: &AppDatabase, id: i32, seq: i32, method: &str, status: MoveStatus) {
    conversation_instance_move::ActiveModel {
        conversation_id: Set(id),
        seq: Set(seq),
        from_instance: Set("codex".to_owned()),
        to_instance: Set("codex@work".to_owned()),
        from_external_id: Set(None),
        to_external_id: Set(None),
        from_store: Set(None),
        to_store: Set(None),
        method: Set(method.to_owned()),
        reason: Set("manual".to_owned()),
        actor: Set("interactive".to_owned()),
        status: Set(status),
        anchor_item: Set(None),
        failure_code: Set(None),
        window_id: Set(None),
        resets_at: Set(None),
        created_at: Set(Utc::now()),
        committed_at: Set(None),
        rolled_back_at: Set(None),
        ..Default::default()
    }
    .insert(&db.conn)
    .await
    .expect("a move");
}

async fn move_over(db: &AppDatabase, from: i32, to: i32) {
    let txn = begin_write(&db.conn).await.expect("begin");
    move_text(&txn, from, to).await.expect("move");
    txn.commit().await.expect("commit");
}

#[tokio::test]
async fn a_session_takes_the_text_of_its_segment_along() {
    let (db, folder) = seed().await;
    let from = conversation(&db, folder).await;
    let to = conversation(&db, folder).await;
    moved(&db, from, 1, "fresh_with_handoff", MoveStatus::Committed).await;
    moved(&db, from, 2, "fresh_with_handoff", MoveStatus::RolledBack).await;
    let both = [all_said("s0", &[("A", 1)]), all_said("s1", &[("B", 2)])].concat();
    read(&db, from, &both).await;
    from_before(&db, from, "0", "user", "O", 1).await;
    let begun = [begin(&db, from).await, begin(&db, to).await];

    move_over(&db, from, to).await;
    assert_eq!(items(&db, from).await, ["s0:A", "old:0"]);
    assert_eq!(items(&db, to).await, ["s0:B"]);
    // Whatever was being read of either is from before.
    for ticket in &begun {
        assert_eq!(finish(&db, ticket, &both).await, Stored::Refused);
    }
    let mut due = all_due(&db).await;
    due.sort_unstable();
    assert_eq!(due, [from, to]);
    // The next read of it finds its rows.
    read(&db, to, &all_said("s0", &[("B", 2), ("C", 3)])).await;
    assert_eq!(items(&db, to).await, ["s0:B", "s0:C"]);
    index_is_sound(&db).await;
}

#[tokio::test]
async fn text_that_moves_never_replaces_what_is_there() {
    let (db, folder) = seed().await;
    let from = conversation(&db, folder).await;
    let to = conversation(&db, folder).await;
    moved(&db, to, 1, "transplant", MoveStatus::Committed).await;
    moved(&db, to, 2, "fresh_with_history", MoveStatus::Committed).await;
    read(&db, from, &all_said("s0", &[("A", 1), ("B", 2)])).await;
    from_before(&db, from, "0", "user", "from here", 1).await;
    from_before(&db, from, "1", "user", "from here, too", 1).await;
    let there = answered("s2:A", "A, as it is there", 1, 1);
    read(&db, to, &[there]).await;
    from_before(&db, to, "0", "user", "from there", 1).await;

    move_over(&db, from, to).await;
    assert_eq!(
        texts(&db, to).await,
        ["A, as it is there", "B", "from here, too", "from there"]
    );
    assert_eq!(
        items(&db, to).await,
        ["s2:A", "s2:B", "old:1", "old:0"],
        "under the label of its own segment"
    );
    assert_eq!(texts(&db, from).await, ["from here"]);
    index_is_sound(&db).await;
}

// ── how far it is ───────────────────────────────────────────────────────────

#[tokio::test]
async fn what_changed_since_it_was_read_is_due_the_newest_first() {
    let (db, folder) = seed().await;
    let mut ids = Vec::new();
    for day in 1..=3 {
        let id = conversation(&db, folder).await;
        touch(&db, id, &format!("2026-12-0{day}T10:00:00.5+00:00")).await;
        ids.push(id);
    }
    let [a, b, c] = [ids[0], ids[1], ids[2]];
    for (kind, deleted) in [
        ("delegate", "NULL"),
        ("loop", "NULL"),
        ("personal", "NULL"),
        ("check", "NULL"),
        ("regular", "'2026-12-01T00:00:00Z'"),
    ] {
        let id = conversation(&db, folder).await;
        exec(
            &db,
            &format!(
                "UPDATE conversation SET kind = '{kind}', deleted_at = {deleted} WHERE id = {id}"
            ),
        )
        .await;
        assert_eq!(begin_read(&db.conn, id).await.expect("begin"), None);
    }
    let progress = |done: u32| ConversationSearchStatus {
        enabled: true,
        // A few that are due are nothing to speak of.
        building: false,
        done,
        total: 3,
    };
    assert_eq!(all_due(&db).await, [c, b, a]);
    assert_eq!(due(&db.conn, 2).await.expect("due"), [c, b]);
    assert_eq!(status(&db.conn).await.expect("status"), progress(0));

    for id in [a, b, c] {
        read(&db, id, &all_said("s0", &[("A", 1)])).await;
    }
    assert!(all_due(&db).await.is_empty());
    assert_eq!(status(&db.conn).await.expect("status"), progress(3));

    touch(&db, a, "2026-11-01T10:00:00+00:00").await;
    exec(
        &db,
        &format!("UPDATE conversation SET external_id = 'x' WHERE id = {b}"),
    )
    .await;
    exec(
        &db,
        &format!(
            "UPDATE conversation_search_state SET reader_version = {} WHERE conversation_id = {c}",
            READER_VERSION - 1
        ),
    )
    .await;
    assert_eq!(all_due(&db).await, [c, b, a]);
    assert_eq!(status(&db.conn).await.expect("status"), progress(0));

    // A time another version wrote in its own way is the same time still.
    touch(&db, a, "2026-11-01 10:00:00").await;
    for id in [a, b, c] {
        read(&db, id, &all_said("s0", &[("A", 1)])).await;
    }
    assert!(all_due(&db).await.is_empty());

    mark_stale(&db.conn, Some(b)).await.expect("mark");
    assert_eq!(all_due(&db).await, [b]);
    mark_stale(&db.conn, None).await.expect("mark");
    assert_eq!(all_due(&db).await, [c, b, a]);
    for id in [a, b, c] {
        assert_eq!(texts(&db, id).await, ["A"]);
    }
}

async fn touch(db: &AppDatabase, id: i32, at: &str) {
    exec(
        db,
        &format!("UPDATE conversation SET updated_at = '{at}' WHERE id = {id}"),
    )
    .await;
}

#[tokio::test]
async fn three_failures_in_a_row_leave_it_until_it_changes() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    read(&db, id, &all_said("s0", &[("A", 1)])).await;
    for day in 2..=3 {
        touch(&db, id, &format!("2026-12-0{day}T00:00:00+00:00")).await;
        for left in [vec![id], vec![id], Vec::new()] {
            let begun = begin(&db, id).await;
            read_failed(&db.conn, &begun).await.expect("failed");
            assert_eq!(all_due(&db).await, left);
        }
    }
    assert_eq!(texts(&db, id).await, ["A"]);

    // One that got through starts the count again, and another's failure
    // doesn't stand in its way.
    mark_stale(&db.conn, Some(id)).await.expect("mark");
    let [mine, others] = [begin(&db, id).await, begin(&db, id).await];
    read_failed(&db.conn, &others).await.expect("failed");
    assert_eq!(finish(&db, &mine, &[]).await, Stored::Kept);
    // A failure from before it says nothing any more.
    for _ in 0..3 {
        read_failed(&db.conn, &others).await.expect("failed");
    }
    let state = state::Entity::find_by_id(id)
        .one(&db.conn)
        .await
        .expect("state")
        .expect("a row");
    assert_eq!(state.failures, 0);
}

#[tokio::test]
async fn it_is_on_until_turned_off_and_no_read_outlives_a_switch() {
    let (db, folder) = seed().await;
    let id = conversation(&db, folder).await;
    let messages = all_said("s0", &[("the needle", 1), ("the hay", 2)]);
    assert!(enabled(&db.conn).await.expect("enabled"));
    // Turned on as it is on already: nothing happened.
    let begun = begin(&db, id).await;
    set_enabled(&db.conn, true).await.expect("on");
    assert_eq!(finish(&db, &begun, &messages).await, Stored::Kept);

    let begun = begin(&db, id).await;
    set_enabled(&db.conn, false).await.expect("off");
    assert!(!enabled(&db.conn).await.expect("enabled"));
    assert!(texts(&db, id).await.is_empty());
    assert_eq!(
        number(&db, "SELECT COUNT(*) FROM conversation_search_state").await,
        0
    );
    assert_eq!(begin_read(&db.conn, id).await.expect("begin"), None);
    assert!(all_due(&db).await.is_empty());
    let off = ConversationSearchStatus {
        enabled: false,
        building: false,
        done: 0,
        total: 1,
    };
    assert_eq!(status(&db.conn).await.expect("status"), off);
    assert_eq!(finish(&db, &begun, &messages).await, Stored::Refused);

    // On again, that read is still from before; the next one counts.
    set_enabled(&db.conn, true).await.expect("on");
    assert_eq!(finish(&db, &begun, &messages).await, Stored::Refused);
    assert_eq!(all_due(&db).await, [id]);
    assert_eq!(status(&db.conn).await.expect("status").done, 0);
    assert!(find(&db, "needle").await.is_empty());
    read(&db, id, &messages).await;
    assert_eq!(find(&db, "needle").await, [id]);
    // The index follows the rows as before.
    forget_from(&db.conn, id, millis(1), &[], &[])
        .await
        .expect("forget");
    assert!(find(&db, "needle").await.is_empty());
    index_is_sound(&db).await;
}

#[tokio::test]
async fn only_deleted_conversations_are_pruned() {
    let (db, folder) = seed().await;
    let kept = conversation(&db, folder).await;
    let gone = conversation(&db, folder).await;
    for id in [kept, gone] {
        read(&db, id, &all_said("s0", &[("A", 1), ("B", 2)])).await;
    }
    assert_eq!(prune(&db.conn).await.expect("prune"), 0);
    conversation_service::soft_delete(&db.conn, gone)
        .await
        .expect("delete");
    assert_eq!(prune(&db.conn).await.expect("prune"), 2);
    assert_eq!(texts(&db, kept).await, ["A", "B"]);
    assert!(texts(&db, gone).await.is_empty());
    assert_eq!(
        number(&db, "SELECT COUNT(*) FROM conversation_search_state").await,
        1
    );
    optimize(&db.conn).await.expect("optimize");
    index_is_sound(&db).await;
}

// ── the search ──────────────────────────────────────────────────────────────

async fn results(db: &AppDatabase, query: ConversationSearchQuery) -> ConversationSearchResults {
    search(&db.conn, &query).await.expect("search")
}

async fn hits(db: &AppDatabase, query: &str) -> Vec<ConversationSearchHit> {
    let query = ConversationSearchQuery {
        query: query.to_owned(),
        ..Default::default()
    };
    results(db, query).await.hits
}

async fn find(db: &AppDatabase, query: &str) -> Vec<i32> {
    hits(db, query)
        .await
        .iter()
        .map(|hit| hit.conversation.id)
        .collect()
}

/// A conversation named `title` where the user said `bodies`.
async fn talk(db: &AppDatabase, folder: i32, title: &str, bodies: &[&str]) -> i32 {
    let title = Some(title.to_owned());
    let row = conversation_service::create(&db.conn, folder, AgentType::Codex, title, None)
        .await
        .expect("create");
    let messages: Vec<NewMessage> = bodies
        .iter()
        .zip(1..)
        .map(|(body, at)| said("s0", body, at))
        .collect();
    read(db, row.id, &messages).await;
    row.id
}

#[test]
fn a_query_is_split_at_white_space_and_quotes_keep_a_phrase() {
    assert_eq!(
        terms("  打包脚本\u{3000}PowerShell\n了 "),
        ["打包脚本", "PowerShell", "了"]
    );
    assert_eq!(terms("\"exit code\" \"\" 101"), ["exit code", "101"]);
    // Still being typed.
    assert_eq!(terms("say \"exit co"), ["say", "exit co"]);
    // In a word it is one of its characters.
    assert_eq!(terms("a\"b c"), ["a\"b", "c"]);
    assert_eq!(terms("Loader loader LOADER"), ["Loader"]);
    assert_eq!(terms("a\0b"), ["a", "b"]);
    assert!(terms(" \" ").is_empty());
    assert_eq!(terms(&"字".repeat(300)), ["字".repeat(200)]);
}

#[tokio::test]
async fn words_of_any_script_and_length_are_found() {
    let (db, folder) = seed().await;
    let long = format!("alpha {} omega", "填充的文字 ".repeat(4000));
    let mixed = talk(&db, folder, "一", &["为什么把打包脚本改成 PowerShell 了"]).await;
    let signs = talk(&db, folder, "二", &["done_ok 100% \"quoted name\" C:\\dir"]).await;
    let long = talk(&db, folder, "三", &[long.as_str()]).await;
    let quote = talk(&db, folder, "四", &["he said\"hi\"loud"]).await;
    let apart = talk(
        &db,
        folder,
        "五",
        &["abcd bcde", "ÄRGER 👩\u{200d}👩\u{200d}👧 here"],
    )
    .await;
    let cases: &[(&str, &[i32])] = &[
        ("打包脚本", &[mixed]),
        ("包脚", &[mixed]),
        ("脚", &[mixed]),
        ("打包 powershell", &[mixed]),
        ("SHELL 了", &[mixed]),
        ("Po", &[mixed]),
        ("打包 windows", &[]),
        // Both ends of one message, and never two messages.
        ("alpha omega", &[long]),
        ("omega 的文", &[long]),
        ("abcd here", &[]),
        ("alpha abcd", &[]),
        // The signs `LIKE` gives a meaning are only signs.
        ("100%", &[signs]),
        ("0%", &[signs]),
        ("%", &[]),
        ("done_ok", &[signs]),
        ("e_o", &[signs]),
        ("_k", &[]),
        ("%k", &[]),
        ("d%_ok", &[]),
        ("c:\\D", &[signs]),
        // A phrase is one word.
        ("\"quoted name\"", &[signs]),
        ("name quoted", &[signs]),
        ("\"name quoted\"", &[]),
        ("\"quoted na", &[signs]),
        ("said\"hi\"loud", &[quote]),
        ("d\"", &[quote]),
        // All its runs of three are there, the word isn't.
        ("abcde", &[]),
        // Only ASCII letters are the same in either case.
        ("ärger", &[]),
        ("Ärger", &[apart]),
        ("👩\u{200d}👧", &[apart]),
        // One letter is in nearly every message.
        ("a", &[]),
        ("", &[]),
    ];
    for (query, expected) in cases {
        assert_eq!(find(&db, query).await, *expected, "{query}");
    }
}

#[tokio::test]
async fn titles_come_first_then_whose_words_they_are_the_newest_first() {
    let (db, folder) = seed().await;
    let agent = |body: &str, at: i64| answered(&format!("s0:{at}"), body, at, at);
    let mut ids = Vec::new();
    for (title, messages) in [
        ("prompt", vec![said("s0", "needle for a task", 900)]),
        ("agent", vec![agent("a needle", 800)]),
        ("older", vec![said("s0", "needle", 1), agent("needle", 700)]),
        (
            "newer",
            vec![said("s0", "the needle", 2), said("s0", "x", 3)],
        ),
        (
            "both",
            vec![said("s0", "needle for a task", 5), agent("a Needle", 6)],
        ),
        ("a needle in the title", vec![agent("found the needle", 4)]),
        ("needle, only the title", Vec::new()),
    ] {
        let id = talk(&db, folder, title, &[]).await;
        read(&db, id, &messages).await;
        ids.push(id);
    }
    let [prompt, agent, older, newer, both, titled, only] = ids[..] else {
        panic!("seven conversations");
    };
    touch(&db, titled, "2026-12-01T00:00:00+00:00").await;
    touch(&db, only, "2026-12-02T00:00:00+00:00").await;
    exec(&db, "PRAGMA foreign_keys = OFF").await;
    for id in [prompt, both] {
        exec(
            &db,
            &format!(
                "INSERT INTO automation_run (automation_id, status, \"trigger\", conversation_id, \
                 created_at) VALUES (1, 'succeeded', 'manual', {id}, '2026-12-01T00:00:00Z')"
            ),
        )
        .await;
    }

    let hits = hits(&db, "needle").await;
    let found: Vec<i32> = hits.iter().map(|hit| hit.conversation.id).collect();
    assert_eq!(found, [only, titled, newer, older, agent, both, prompt]);
    let of = |id: i32| {
        hits.iter()
            .find(|hit| hit.conversation.id == id)
            .expect("a hit")
    };
    let best = |id: i32| of(id).best.as_ref().expect("a message");
    assert!(of(only).title_matched && of(only).best.is_none());
    assert_eq!(of(only).matches, 0);
    assert!(of(titled).title_matched && !of(newer).title_matched);
    assert_eq!(best(titled).excerpt, "found the \u{2}needle\u{3}");
    assert_eq!(
        (best(older).role, of(older).matches),
        (SearchRole::Owner, 2)
    );
    assert_eq!(best(older).at, millis(1));
    assert_eq!((best(both).role, of(both).matches), (SearchRole::Agent, 2));
    assert_eq!(best(both).excerpt, "a \u{2}Needle\u{3}");
    assert_eq!(best(prompt).role, SearchRole::Prompt);

    // What a match names is that message, in that conversation only.
    let named = message(&db.conn, newer, best(newer).match_id)
        .await
        .expect("message");
    assert_eq!(named, Some(said("s0", "the needle", 2)));
    let elsewhere = message(&db.conn, older, best(newer).match_id)
        .await
        .expect("message");
    assert_eq!(elsewhere, None);
}

#[tokio::test]
async fn a_rename_a_move_and_a_deletion_count_at_once() {
    let (db, folder) = seed().await;
    let other = seed_folder(&db, "/tmp/other").await;
    let id = talk(&db, folder, "Loader fails", &["why does it fail"]).await;
    let within = |folder_ids: Vec<i32>, agent_types: Vec<AgentType>| ConversationSearchQuery {
        query: "loader".to_owned(),
        folder_ids: Some(folder_ids),
        agent_types: Some(agent_types),
        limit: None,
    };
    let found = |results: ConversationSearchResults| results.hits.len();
    assert_eq!(find(&db, "loader").await, [id]);
    assert_eq!(find(&db, "l").await, [id], "one letter, in titles only");
    // None chosen is all of them.
    assert_eq!(found(results(&db, within(vec![], vec![])).await), 1);
    let here = within(vec![folder], vec![AgentType::Codex, AgentType::Pi]);
    assert_eq!(found(results(&db, here).await), 1);
    let not_its_agent = within(vec![folder], vec![AgentType::Pi]);
    assert_eq!(found(results(&db, not_its_agent).await), 0);

    conversation_service::update_title(&db.conn, id, "Something else".to_owned())
        .await
        .expect("rename");
    assert!(find(&db, "loader").await.is_empty());
    assert_eq!(find(&db, "something").await, [id]);

    let why = |folder_ids| ConversationSearchQuery {
        query: "why fail".to_owned(),
        folder_ids: Some(folder_ids),
        ..Default::default()
    };
    assert_eq!(found(results(&db, why(vec![other])).await), 0);
    exec(&db, &format!("UPDATE conversation SET folder_id = {other}")).await;
    assert_eq!(found(results(&db, why(vec![other])).await), 1);
    assert_eq!(found(results(&db, why(vec![folder])).await), 0);

    let gone = "UPDATE folder SET deleted_at = '2026-12-01T00:00:00Z' WHERE id = ";
    exec(&db, &format!("{gone}{other}")).await;
    assert!(find(&db, "why").await.is_empty());
    assert!(find(&db, "something").await.is_empty());
    assert_eq!(found(results(&db, why(vec![other])).await), 0);
    exec(&db, "UPDATE folder SET deleted_at = NULL").await;
    assert_eq!(find(&db, "why").await, [id]);

    conversation_service::soft_delete(&db.conn, id)
        .await
        .expect("delete");
    assert!(find(&db, "why").await.is_empty());
    assert!(find(&db, "something").await.is_empty());
}

#[tokio::test]
async fn an_ask_is_found_while_the_conversation_it_was_asked_on_is_there() {
    let (db, folder) = seed().await;
    let parent = talk(&db, folder, "parent", &["the plan"]).await;
    let ask = talk(&db, folder, "aside", &["what does this mean"]).await;
    let child = talk(&db, folder, "sub-agent", &["what did it do"]).await;
    let of_parent = |kind: &str, id: i32| {
        format!("UPDATE conversation SET kind = '{kind}', parent_id = {parent} WHERE id = {id}")
    };
    exec(&db, &of_parent("ask", ask)).await;
    exec(&db, &of_parent("delegate", child)).await;
    assert_eq!(find(&db, "what").await, [ask]);
    assert_eq!(find(&db, "aside").await, [ask]);
    assert!(find(&db, "sub-agent").await.is_empty());

    exec(
        &db,
        &format!("UPDATE conversation SET deleted_at = '2026-12-01T00:00:00Z' WHERE id = {parent}"),
    )
    .await;
    assert!(find(&db, "what").await.is_empty());
    assert!(find(&db, "aside").await.is_empty());
}

#[tokio::test]
async fn a_hit_is_as_whole_as_a_row_of_the_list() {
    let (db, folder) = seed().await;
    let id = talk(&db, folder, "Loader", &["fails"]).await;
    let child = conversation(&db, folder).await;
    exec(
        &db,
        &format!("UPDATE conversation SET kind = 'delegate', parent_id = {id} WHERE id = {child}"),
    )
    .await;
    let tag = conversation_tag_service::create_tag(&db.conn, None, "urgent", "#cf222e")
        .await
        .expect("tag");
    conversation_tag_service::update_conversation_tags(&db.conn, id, &[tag.id], &[])
        .await
        .expect("tag it");

    let listed = conversation_service::list_all(&db.conn, None, None, None, None, None, false)
        .await
        .expect("list");
    let hit = hits(&db, "loader").await.remove(0).conversation;
    assert_eq!(
        (hit.child_count, hit.tag_ids.as_slice()),
        (1, &[tag.id][..])
    );
    assert_eq!(
        serde_json::to_value(&hit).expect("json"),
        serde_json::to_value(&listed[0]).expect("json")
    );
}

#[tokio::test]
async fn candidates_are_the_messages_themselves_the_newest_first() {
    let (db, folder) = seed().await;
    let other = seed_folder(&db, "/tmp/other").await;
    let a = talk(
        &db,
        folder,
        "first",
        &["needle one", "nothing", "needle three"],
    )
    .await;
    let b = talk(&db, other, "second", &["x", "needle two"]).await;
    let needle = terms("needle");
    let of = |found: Vec<FoundMessage>| -> Vec<(i32, String)> {
        found
            .into_iter()
            .map(|message| (message.conversation_id, message.body))
            .collect()
    };
    let all = Filter::default();
    let found = candidates(&db.conn, &all, &needle, 10).await.expect("find");
    let first = &found[0];
    assert_eq!(
        (first.item_id.as_str(), first.title.as_deref(), first.at),
        ("s0:needle three", Some("first"), millis(3))
    );
    assert_eq!(
        (first.role, first.by_codeg, first.bot, first.folder_id),
        (SearchRole::Owner, false, None, folder)
    );
    assert_eq!(first.agent_type, "codex");
    let one = (a, "needle one".to_owned());
    let two = (b, "needle two".to_owned());
    let three = (a, "needle three".to_owned());
    assert_eq!(of(found), [three.clone(), two.clone(), one]);

    let found = candidates(&db.conn, &all, &needle, 1).await.expect("find");
    assert_eq!(of(found), std::slice::from_ref(&three));
    let recent = Filter {
        since: Some(millis(2)),
        ..Default::default()
    };
    let found = candidates(&db.conn, &recent, &needle, 10).await;
    assert_eq!(of(found.expect("find")), [three, two.clone()]);
    let there = Filter {
        folder_ids: Some(vec![other]),
        agent_types: Some(vec!["codex".to_owned()]),
        since: None,
    };
    let found = candidates(&db.conn, &there, &needle, 10).await;
    assert_eq!(of(found.expect("find")), [two]);
    for nothing in ["", "n"] {
        let found = candidates(&db.conn, &all, &terms(nothing), 10).await;
        assert!(found.expect("find").is_empty());
    }
}

#[tokio::test]
async fn a_large_library_gives_its_best_fifty() {
    let (db, folder) = seed().await;
    exec(
        &db,
        &format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000) \
             INSERT INTO conversation (id, folder_id, title, agent_type, status, kind, \
             message_count, created_at, updated_at) \
             SELECT i, {folder}, '会话 ' || i, 'codex', 'completed', 'regular', 0, \
             '2026-12-01T00:00:00+00:00', '2026-12-01T00:00:00+00:00' FROM n"
        ),
    )
    .await;
    // Three messages each; the needle is in all three of every hundredth.
    exec(
        &db,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 30000) \
         INSERT INTO conversation_search_doc (conversation_id, item_id, role, body, at) \
         SELECT (i - 1) % 10000 + 1, 's0:' || i, CASE i % 2 WHEN 0 THEN 'agent' ELSE 'user' END, \
         CASE i % 100 WHEN 0 THEN 'the needle 在这里 ' ELSE 'plain words 普通文字 ' END || i, i \
         FROM n",
    )
    .await;
    let expected: Vec<i32> = (51..=100).rev().map(|n| n * 100).collect();
    for query in ["needle", "在这", "needle 这"] {
        let query = ConversationSearchQuery {
            query: query.to_owned(),
            ..Default::default()
        };
        let results = results(&db, query).await;
        let found: Vec<i32> = results.hits.iter().map(|h| h.conversation.id).collect();
        assert_eq!(found, expected);
        assert!(results.more);
        assert!(results.hits.iter().all(|hit| hit.matches == 3));
        let best = results.hits[0].best.as_ref().expect("a message");
        assert_eq!(best.at, millis(30_000));
    }
    assert_eq!(find(&db, "会话 9999").await, [9999]);
    assert_eq!(find(&db, "普通").await.len(), 50);
    let few = ConversationSearchQuery {
        query: "needle".to_owned(),
        limit: Some(3),
        ..Default::default()
    };
    let results = results(&db, few).await;
    assert_eq!((results.hits.len(), results.more), (3, true));
    let progress = ConversationSearchStatus {
        enabled: true,
        building: true,
        done: 0,
        total: 10_000,
    };
    assert_eq!(results.status, progress);
    assert_eq!(due(&db.conn, 2).await.expect("due"), [10_000, 9_999]);
}

// ── the excerpt ─────────────────────────────────────────────────────────────

fn part(body: &str, query: &str) -> String {
    excerpt(body, &terms(query))
}

#[test]
fn an_excerpt_is_one_line_with_the_match_in_its_middle() {
    assert_eq!(part("Fix the Loader", "loader"), "Fix the \u{2}Loader\u{3}");
    assert_eq!(
        part("a\u{2}b\n\n  loader\t\u{3}fails ", "loader fails"),
        "ab \u{2}loader\u{3} \u{2}fails\u{3}"
    );
    assert_eq!(part("one\n\ntwo", "\"one two\""), "\u{2}one two\u{3}");

    let (before, after) = ("前".repeat(500), "后".repeat(500));
    assert_eq!(
        part(&format!("{before}命中{after}"), "命中"),
        format!("…{}\u{2}命中\u{3}{}…", "前".repeat(79), "后".repeat(79))
    );
    assert_eq!(
        part(&format!("命中{after}"), "命中"),
        format!("\u{2}命中\u{3}{}…", "后".repeat(158))
    );
    assert_eq!(
        part(&format!("{before}命中"), "命中"),
        format!("…{}\u{2}命中\u{3}", "前".repeat(158))
    );
    // Without the words: how it begins.
    assert_eq!(part(&before, "命中"), format!("{}…", "前".repeat(160)));
    assert_eq!(part("", "命中"), "");
    // A phrase longer than that is shown whole.
    let phrase = "字".repeat(190);
    assert_eq!(
        part(&format!("{before}{phrase}{after}"), &phrase),
        format!("…\u{2}{phrase}\u{3}…")
    );
}

#[test]
fn an_excerpt_shows_the_most_words_and_marks_them_all() {
    let far = "filler ".repeat(100);
    let shown = part(&format!("cargo {far}run cargo test now"), "cargo test");
    assert!(shown.starts_with('…'), "{shown}");
    assert!(
        shown.ends_with("run \u{2}cargo\u{3} \u{2}test\u{3} now"),
        "{shown}"
    );
    // Too far apart, the first of them.
    let shown = part(&format!("alpha {far}omega"), "omega alpha");
    assert!(shown.starts_with("\u{2}alpha\u{3} filler"), "{shown}");
    assert!(!shown.contains("omega"), "{shown}");
    // Words in one another are one match.
    assert_eq!(part("a foobar", "foo foobar bar"), "a \u{2}foobar\u{3}");
    assert_eq!(part("aaa", "aa"), "\u{2}aaa\u{3}");
}

#[test]
fn an_excerpt_never_cuts_a_character_apart() {
    // Folding these in full would change their length.
    assert_eq!(part("İİ ẞ LOADER ß", "loader"), "İİ ẞ \u{2}LOADER\u{3} ß");
    for one in [
        "👨\u{200d}👩\u{200d}👧",
        "👍\u{1f3fd}",
        "e\u{301}\u{323}",
        "❤\u{fe0f}",
        "🇨🇳",
    ] {
        for pad in 0..6 {
            let body = format!(
                "{}{}loader{}",
                one.repeat(200),
                "x".repeat(pad),
                one.repeat(200)
            );
            let shown = part(&body, "loader");
            let inside = shown.trim_start_matches('…').trim_end_matches('…');
            assert!(inside.starts_with(one), "{shown}");
            assert!(inside.ends_with(one), "{shown}");
            let marks = |mark: char| shown.matches(mark).count();
            assert_eq!((marks(MARK_OPEN), marks(MARK_CLOSE)), (1, 1));
        }
    }
}
