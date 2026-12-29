//! The phone UI's inbox: one row per top-level conversation that waits on the
//! owner, runs, or finished a turn nobody has seen (plan §7.2).
//!
//! "Waits" and "runs" come from the live sessions ([`SessionGlance`]) and are
//! never stored; "cancelled" and "done" come from the database's read state
//! (`turn_ended_at` / `read_through_at`). A delegation sub-session is never a
//! row of its own: while it waits, its parent is lifted into "needs you" with
//! the sub-session's request; while it runs, it counts on its parent.
//!
//! A conversation whose source stopped working (`sources::stops`) counts as a
//! session too, with or without a connection: it waits on the owner while it
//! asks what to do, and runs while it waits for the source or goes on. One
//! whose last turn left sub-agents at work runs until they have ended.

use std::collections::HashMap;

use sea_orm::DatabaseConnection;

use crate::acp::manager::{ConnectionManager, SessionGlance, SessionWait};
use crate::acp::types::ConnectionStatus;
use crate::app_error::AppCommandError;
use crate::db::entities::conversation::ConversationKind;
use crate::db::service::conversation_service;
use crate::db::service::conversation_stop_service::{self, StopState};
use crate::models::inbox::{
    InboxBlocking, InboxBucket, InboxCounts, InboxItem, InboxSummary, UnreadFinishedCounts,
};
use crate::models::DbConversationSummary;
use crate::sources::start;

/// How far back an unseen finished turn is still listed.
const FINISHED_WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// At most this many unseen finished turns are listed; the counts take in
/// all of them.
const FINISHED_LIMIT: u64 = 50;
/// How many sub-session levels are followed up to the top-level
/// conversation. Delegation is never nearly this deep; it only bounds a
/// corrupt chain.
const MAX_DELEGATION_LEVELS: usize = 16;

/// The whole inbox now. Shared by the `get_inbox_summary` command and the
/// `inbox://changed` aggregator, so the two never disagree.
#[codeg_macros::boxed_async]
pub async fn get_inbox_summary_core(
    manager: &ConnectionManager,
    db: &DatabaseConnection,
) -> Result<InboxSummary, AppCommandError> {
    let mut glances = manager.session_glances().await;
    add_stops(&mut glances, db).await?;
    let mut rows: HashMap<i32, DbConversationSummary> = HashMap::new();
    let live_ids: Vec<i32> = glances
        .iter()
        .filter(|g| !g.personal_agent)
        .filter_map(|g| g.conversation_id)
        .collect();
    for row in conversation_service::list_by_ids(db, &live_ids).await? {
        rows.insert(row.id, row);
    }
    // The ancestors of live sub-sessions, up to the top-level conversation a
    // sub-session shows on — one level per round, as deep as delegation goes.
    for _ in 0..MAX_DELEGATION_LEVELS {
        let parent_ids: Vec<i32> = rows
            .values()
            .filter(|r| r.kind == ConversationKind::Delegate)
            .filter_map(|r| r.parent_id)
            .filter(|id| !rows.contains_key(id))
            .collect();
        if parent_ids.is_empty() {
            break;
        }
        let parents = conversation_service::list_by_ids(db, &parent_ids).await?;
        if parents.is_empty() {
            break; // deleted: nothing more to find
        }
        for row in parents {
            rows.insert(row.id, row);
        }
    }
    let since = chrono::Utc::now().timestamp_millis() - FINISHED_WINDOW_MS;
    let finished = conversation_service::list_unread_finished(db, since, FINISHED_LIMIT).await?;
    let finished_total = conversation_service::count_unread_finished(db, since).await?;
    Ok(build_inbox(&glances, &rows, finished, finished_total))
}

/// Have `glances` say how the stopped conversations stand.
async fn add_stops(
    glances: &mut Vec<SessionGlance>,
    db: &DatabaseConnection,
) -> Result<(), AppCommandError> {
    for stop in conversation_stop_service::list(db).await? {
        let Some(instance) = conversation_stop_service::instance_of(&stop) else {
            continue;
        };
        let id = Some(stop.conversation_id);
        let index = glances.iter().position(|glance| glance.conversation_id == id);
        let index = index.unwrap_or_else(|| {
            glances.push(SessionGlance {
                connection_id: String::new(),
                conversation_id: id,
                folder_id: None,
                agent_type: instance.kind(),
                status: ConnectionStatus::Connected,
                personal_agent: false,
                wait: None,
                running: false,
                turn_started_at: Some(stop.created_at),
                last_activity_at: stop.updated_at,
                queued: 0,
                last_error: None,
            });
            glances.len() - 1
        });
        let glance = &mut glances[index];
        glance.running = true;
        if stop.state == StopState::Asking && glance.wait.is_none() {
            let name = start::name_of(db, &instance).await;
            glance.wait = Some(SessionWait {
                kind: "source",
                text: name.clone(),
                preview: name,
                since: stop.created_at,
            });
        }
    }
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_inbox_summary(
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, ConnectionManager>,
) -> Result<InboxSummary, AppCommandError> {
    get_inbox_summary_core(&manager, &db.conn).await
}

/// A row being built, with what it takes to pick the request it shows.
struct Draft {
    item: InboxItem,
    /// Every request waiting on this row: its own and its sub-sessions'.
    waits: u32,
}

fn listed(kind: &ConversationKind) -> bool {
    matches!(kind, ConversationKind::Regular | ConversationKind::Chat)
}

fn draft_for<'a>(
    drafts: &'a mut HashMap<i32, Draft>,
    row: &DbConversationSummary,
    bucket: InboxBucket,
) -> &'a mut Draft {
    let draft = drafts.entry(row.id).or_insert_with(|| Draft {
        item: InboxItem {
            conversation_id: row.id,
            folder_id: row.folder_id,
            agent_type: row.agent_type,
            kind: row.kind.clone(),
            title: row.title.clone(),
            bucket,
            blocking: None,
            running_since: None,
            pending_count: 0,
            child_count: 0,
            unread: row.unread(),
            last_error: None,
            turn_ended_at: row.turn_ended_at,
            updated_at: row.updated_at,
        },
        waits: 0,
    });
    draft.item.bucket = draft.item.bucket.min(bucket);
    draft
}

/// The conversation a sub-session (`row`, a delegate) shows on: its
/// nearest ancestor that is not a sub-session itself. `None` when the chain
/// breaks (an ancestor deleted) or runs past [`MAX_DELEGATION_LEVELS`].
fn top_level_of<'a>(
    row: &DbConversationSummary,
    rows: &'a HashMap<i32, DbConversationSummary>,
) -> Option<&'a DbConversationSummary> {
    let mut parent = rows.get(&row.parent_id?)?;
    for _ in 0..MAX_DELEGATION_LEVELS {
        if parent.kind != ConversationKind::Delegate {
            return Some(parent);
        }
        parent = rows.get(&parent.parent_id?)?;
    }
    None
}

/// Count `glance`'s request on `draft`, showing it when it has waited
/// longest.
fn add_wait(draft: &mut Draft, glance: &SessionGlance, child: Option<i32>) {
    let Some(wait) = &glance.wait else { return };
    draft.waits += 1 + glance.queued;
    let older = draft
        .item
        .blocking
        .as_ref()
        .is_none_or(|shown| wait.since < shown.since);
    if older {
        draft.item.blocking = Some(InboxBlocking {
            kind: wait.kind.to_string(),
            preview: wait.preview.clone(),
            since: wait.since,
            child_conversation_id: child,
        });
    }
}

/// Sort and count `drafts`: by bucket, then latest first within one.
/// `unlisted`: the unseen finished turns past the end of the list.
fn finish(drafts: HashMap<i32, Draft>, unlisted: UnreadFinishedCounts) -> InboxSummary {
    let mut items: Vec<InboxItem> = drafts
        .into_values()
        .map(|mut d| {
            d.item.pending_count = d.waits.saturating_sub(1);
            d.item
        })
        .collect();
    let key = |item: &InboxItem| -> i64 {
        match item.bucket {
            InboxBucket::NeedsYou => item
                .blocking
                .as_ref()
                .map_or(0, |b| b.since.timestamp_millis()),
            InboxBucket::Running => item
                .running_since
                .map_or(0, |t| t.timestamp_millis()),
            InboxBucket::Cancelled | InboxBucket::Done => item.turn_ended_at.unwrap_or(0),
        }
    };
    items.sort_by(|a, b| {
        a.bucket
            .cmp(&b.bucket)
            .then_with(|| key(b).cmp(&key(a)))
            .then_with(|| b.conversation_id.cmp(&a.conversation_id))
    });
    let counts = InboxCounts::of(&items, unlisted);
    InboxSummary { items, counts }
}

/// The inbox from the live sessions, the rows they (and their parents) are
/// on, and the unseen finished turns: the latest of them (`finished`) and
/// how many there are in all (`finished_total`, which the list may stop
/// short of). Pure, for the tests.
pub fn build_inbox(
    glances: &[SessionGlance],
    rows: &HashMap<i32, DbConversationSummary>,
    finished: Vec<DbConversationSummary>,
    finished_total: UnreadFinishedCounts,
) -> InboxSummary {
    let mut drafts: HashMap<i32, Draft> = HashMap::new();
    let mut idle_errors: HashMap<i32, String> = HashMap::new();

    for glance in glances {
        if glance.personal_agent {
            continue;
        }
        let Some(row) = glance.conversation_id.and_then(|id| rows.get(&id)) else {
            continue;
        };
        if row.kind == ConversationKind::Delegate {
            let Some(parent) = top_level_of(row, rows) else {
                continue;
            };
            if !listed(&parent.kind) || !(glance.wait.is_some() || glance.running) {
                continue;
            }
            let bucket = if glance.wait.is_some() {
                InboxBucket::NeedsYou
            } else {
                InboxBucket::Running
            };
            let draft = draft_for(&mut drafts, parent, bucket);
            draft.item.child_count += 1;
            add_wait(draft, glance, Some(row.id));
            continue;
        }
        if !listed(&row.kind) {
            continue;
        }
        if glance.wait.is_some() {
            let draft = draft_for(&mut drafts, row, InboxBucket::NeedsYou);
            add_wait(draft, glance, None);
        } else if glance.running {
            let draft = draft_for(&mut drafts, row, InboxBucket::Running);
            draft.item.running_since = glance.turn_started_at;
        } else if row.waits_for_background_work() {
            draft_for(&mut drafts, row, InboxBucket::Running);
        } else if let Some(err) = &glance.last_error {
            // Idle: the database decides whether it is listed; the connection
            // only knows why the turn failed. (While a turn runs or waits,
            // this is the previous turn's, and says nothing about it.)
            idle_errors.insert(row.id, err.clone());
        }
    }

    // What the list leaves out is counted on top of the rows built here.
    let mut unlisted = finished_total;
    for row in finished {
        let bucket = match row.status.as_str() {
            "cancelled" => InboxBucket::Cancelled,
            _ => InboxBucket::Done,
        };
        let total = match bucket {
            InboxBucket::Cancelled => &mut unlisted.cancelled,
            _ => &mut unlisted.done,
        };
        *total = total.saturating_sub(1);
        if row.waits_for_background_work() {
            continue; // runs, as its session says above
        }
        let draft = draft_for(&mut drafts, &row, bucket);
        draft.item.unread = true;
        if draft.item.last_error.is_none() {
            draft.item.last_error = idle_errors.remove(&row.id);
        }
    }

    finish(drafts, unlisted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::manager::SessionWait;
    use crate::acp::types::ConnectionStatus;
    use crate::models::AgentType;
    use chrono::{TimeZone, Utc};

    fn at(secs: i64) -> chrono::DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + secs, 0).unwrap()
    }

    fn row(id: i32, kind: ConversationKind, parent: Option<i32>) -> DbConversationSummary {
        DbConversationSummary {
            id,
            folder_id: 1,
            title: Some(format!("c{id}")),
            title_locked: false,
            agent_type: AgentType::Codex,
            status: "in_progress".into(),
            kind,
            model: None,
            git_branch: None,
            external_id: None,
            message_count: 1,
            child_count: 0,
            created_at: at(0),
            updated_at: at(0),
            pinned_at: None,
            turn_ended_at: None,
            read_through_at: None,
            cut_off_at: None,
            turn_failed: false,
            background_work: Vec::new(),
            parent_id: parent,
            parent_tool_use_id: None,
            delegation_call_id: None,
            origin_cwd: None,
            assistant_id: None,
            assistant_name: None,
            bot_uid: None,
            source: None,
            agent_instance: None,
            tag_ids: vec![],
        }
    }

    fn finished(id: i32, status: &str, ended: i64) -> DbConversationSummary {
        DbConversationSummary {
            status: status.into(),
            turn_ended_at: Some(ended),
            ..row(id, ConversationKind::Regular, None)
        }
    }

    fn glance(conversation_id: i32) -> SessionGlance {
        SessionGlance {
            connection_id: format!("conn-{conversation_id}"),
            conversation_id: Some(conversation_id),
            folder_id: Some(1),
            agent_type: AgentType::Codex,
            status: ConnectionStatus::Connected,
            personal_agent: false,
            wait: None,
            running: false,
            turn_started_at: None,
            last_activity_at: at(0),
            queued: 0,
            last_error: None,
        }
    }

    fn waiting(conversation_id: i32, since: i64, queued: u32) -> SessionGlance {
        SessionGlance {
            wait: Some(SessionWait {
                kind: "permission",
                text: "Run".into(),
                preview: format!("cmd-{conversation_id}"),
                since: at(since),
            }),
            running: true,
            queued,
            ..glance(conversation_id)
        }
    }

    fn running(conversation_id: i32, since: i64) -> SessionGlance {
        SessionGlance {
            running: true,
            turn_started_at: Some(at(since)),
            ..glance(conversation_id)
        }
    }

    /// [`build_inbox`] with every unseen finished turn listed.
    fn inbox(
        glances: &[SessionGlance],
        rows: &HashMap<i32, DbConversationSummary>,
        finished: Vec<DbConversationSummary>,
    ) -> InboxSummary {
        let mut total = UnreadFinishedCounts::default();
        for row in &finished {
            match row.status.as_str() {
                "cancelled" => total.cancelled += 1,
                _ => total.done += 1,
            }
        }
        build_inbox(glances, rows, finished, total)
    }

    fn rows(list: Vec<DbConversationSummary>) -> HashMap<i32, DbConversationSummary> {
        list.into_iter().map(|r| (r.id, r)).collect()
    }

    fn ids(summary: &InboxSummary) -> Vec<(i32, InboxBucket)> {
        summary
            .items
            .iter()
            .map(|i| (i.conversation_id, i.bucket))
            .collect()
    }

    /// A stopped conversation waits on the owner or runs, whether its
    /// connection is still there or not.
    #[tokio::test]
    async fn a_stop_asks_or_runs_with_and_without_a_connection() {
        use codeg_protocol::agent::OutReason;

        use crate::db::service::conversation_stop_service::NewStop;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/inbox-stops").await;
        let work = crate::sources::testing::add(&db, AgentType::Codex, "work").await;
        let mut ids = Vec::new();
        for state in [
            StopState::Asking,
            StopState::Waiting,
            StopState::Asking,
            StopState::Taken,
        ] {
            let id = seed_conversation(&db, folder, AgentType::Codex).await;
            let stop = NewStop {
                conversation_id: id,
                attempt_id: "turn/1".to_owned(),
                instance: work.clone(),
                reason: OutReason::UsageLimit,
                until: None,
                state,
                failure: None,
                input: None,
                evidence: None,
                owner: None,
                unattended: false,
            };
            conversation_stop_service::put(&db.conn, stop).await.unwrap();
            ids.push(id);
        }
        // The first two are connected, and one that never stopped.
        let mut glances = vec![running(ids[0], 5), running(ids[1], 5), running(99, 5)];
        add_stops(&mut glances, &db.conn).await.unwrap();

        assert_eq!(glances.len(), 5);
        for (id, asks) in ids.iter().zip([true, false, true, false]) {
            let glance = glances
                .iter()
                .find(|glance| glance.conversation_id == Some(*id))
                .expect("listed");
            assert!(glance.running);
            assert!(glance.turn_started_at.is_some());
            let wait = glance.wait.as_ref().map(|wait| (wait.kind, wait.preview.as_str()));
            assert_eq!(wait, asks.then_some(("source", "work")), "{id}");
        }
    }

    #[test]
    fn buckets_by_priority_latest_first() {
        let live = rows(vec![
            row(1, ConversationKind::Regular, None),
            row(2, ConversationKind::Chat, None),
            row(3, ConversationKind::Regular, None),
            row(4, ConversationKind::Regular, None),
        ]);
        let summary = inbox(
            &[waiting(1, 10, 0), running(2, 5), running(3, 7), glance(4)],
            &live,
            vec![
                finished(5, "pending_review", 100),
                finished(6, "cancelled", 90),
                finished(7, "pending_review", 300),
                // Running now, its last turn unseen: shown as running.
                finished(3, "pending_review", 50),
            ],
        );
        use InboxBucket::*;
        assert_eq!(
            ids(&summary),
            vec![
                (1, NeedsYou),
                (3, Running),
                (2, Running),
                (6, Cancelled),
                (7, Done),
                (5, Done)
            ]
        );
        let item = &summary.items[0];
        let blocking = item.blocking.as_ref().expect("blocking");
        assert_eq!(
            (blocking.kind.as_str(), blocking.preview.as_str()),
            ("permission", "cmd-1")
        );
        assert_eq!(summary.items[1].running_since, Some(at(7)));
        assert_eq!(
            summary.counts,
            InboxCounts {
                needs_you: 1,
                running: 2,
                cancelled: 1,
                done: 2,
                badge: 2,
            }
        );
    }

    /// One whose turn left a sub-agent at work isn't done yet; one that left
    /// a command running is.
    #[test]
    fn what_waits_for_a_sub_agent_still_runs() {
        use crate::models::BackgroundWork;
        use codeg_protocol::agent::BackgroundTaskKind;
        let left = |id, kind| DbConversationSummary {
            background_work: vec![BackgroundWork::new(kind, "left behind")],
            ..finished(id, "pending_review", 100)
        };
        let agent = left(1, BackgroundTaskKind::Agent);
        let command = left(2, BackgroundTaskKind::Shell);
        let summary = inbox(
            &[glance(1), glance(2)],
            &rows(vec![agent.clone(), command.clone()]),
            vec![agent, command],
        );
        assert_eq!(
            ids(&summary),
            vec![(1, InboxBucket::Running), (2, InboxBucket::Done)]
        );
        assert_eq!(summary.counts.done, 1);
    }

    #[test]
    fn a_waiting_sub_session_lifts_its_parent_and_a_running_one_counts_on_it() {
        let live = rows(vec![
            row(1, ConversationKind::Regular, None),
            row(11, ConversationKind::Delegate, Some(1)),
            row(12, ConversationKind::Delegate, Some(1)),
            row(2, ConversationKind::Regular, None),
            row(21, ConversationKind::Delegate, Some(2)),
        ]);
        let summary = inbox(
            &[
                running(1, 0),
                waiting(11, 30, 2),
                running(12, 5),
                // A parent idle while its sub-session runs.
                running(21, 3),
            ],
            &live,
            vec![],
        );
        assert_eq!(
            ids(&summary),
            vec![(1, InboxBucket::NeedsYou), (2, InboxBucket::Running)]
        );
        let parent = &summary.items[0];
        assert_eq!(parent.child_count, 2);
        // Two queued behind the one shown.
        assert_eq!(parent.pending_count, 2);
        assert_eq!(
            parent.blocking.as_ref().and_then(|b| b.child_conversation_id),
            Some(11)
        );
        assert_eq!(summary.items[1].child_count, 1);
    }

    #[test]
    fn a_nested_sub_session_shows_on_the_top_level_conversation() {
        let live = rows(vec![
            row(1, ConversationKind::Regular, None),
            row(11, ConversationKind::Delegate, Some(1)),
            row(111, ConversationKind::Delegate, Some(11)),
            // Its parent is gone: nothing to show it on.
            row(222, ConversationKind::Delegate, Some(22)),
        ]);
        let summary = inbox(
            &[running(11, 0), waiting(111, 5, 0), waiting(222, 1, 0)],
            &live,
            vec![],
        );
        assert_eq!(ids(&summary), vec![(1, InboxBucket::NeedsYou)]);
        let item = &summary.items[0];
        assert_eq!(item.child_count, 2);
        assert_eq!(
            item.blocking.as_ref().and_then(|b| b.child_conversation_id),
            Some(111)
        );
    }

    #[test]
    fn shows_the_longest_waiting_request_and_counts_the_rest() {
        let live = rows(vec![
            row(1, ConversationKind::Regular, None),
            row(11, ConversationKind::Delegate, Some(1)),
        ]);
        let summary = inbox(&[waiting(1, 20, 1), waiting(11, 10, 0)], &live, vec![]);
        let item = &summary.items[0];
        assert_eq!(item.blocking.as_ref().map(|b| b.since), Some(at(10)));
        // Own (1 + 1 queued) and the sub-session's, less the one shown.
        assert_eq!(item.pending_count, 2);
    }

    #[test]
    fn leaves_out_what_the_inbox_does_not_list() {
        let live = rows(vec![
            row(1, ConversationKind::Personal, None),
            row(2, ConversationKind::Ask, Some(9)),
            row(3, ConversationKind::Check, Some(9)),
            row(4, ConversationKind::Loop, None),
            row(5, ConversationKind::Regular, None),
            row(9, ConversationKind::Regular, None),
        ]);
        let mut assistant = waiting(5, 0, 0);
        assistant.personal_agent = true;
        let summary = inbox(
            &[
                waiting(1, 0, 0),
                waiting(2, 0, 0),
                waiting(3, 0, 0),
                waiting(4, 0, 0),
                assistant,
                // A sub-session whose parent row is unknown.
                SessionGlance {
                    conversation_id: Some(77),
                    ..waiting(77, 0, 0)
                },
            ],
            &live,
            vec![],
        );
        assert!(summary.items.is_empty(), "{:?}", ids(&summary));
        assert_eq!(summary.counts, InboxCounts::default());
    }

    #[test]
    fn counts_the_unseen_finished_turns_past_the_list() {
        let listed: Vec<DbConversationSummary> = (1..=FINISHED_LIMIT as i32)
            .map(|id| {
                let status = if id % 5 == 0 { "cancelled" } else { "pending_review" };
                finished(id, status, 1_000 + i64::from(id))
            })
            .collect();
        // Listed, and running now: counted as running, not as done.
        let live = rows(vec![row(1, ConversationKind::Regular, None)]);
        let summary = build_inbox(
            &[running(1, 0)],
            &live,
            listed,
            UnreadFinishedCounts {
                cancelled: 30,
                done: 90,
            },
        );
        assert_eq!(summary.items.len(), FINISHED_LIMIT as usize);
        // Listed: 10 cancelled, 40 done (one of them running).
        assert_eq!(
            summary.counts,
            InboxCounts {
                needs_you: 0,
                running: 1,
                cancelled: 30,
                done: 89,
                badge: 30,
            }
        );
    }

    #[test]
    fn a_failed_turn_says_why_while_its_connection_remembers() {
        let live = rows(vec![
            row(1, ConversationKind::Regular, None),
            row(2, ConversationKind::Regular, None),
        ]);
        let summary = inbox(
            &[
                SessionGlance {
                    last_error: Some("quota".into()),
                    ..glance(1)
                },
                // A turn running now: the error is the previous turn's.
                SessionGlance {
                    last_error: Some("old".into()),
                    ..running(2, 0)
                },
            ],
            &live,
            vec![finished(1, "cancelled", 10)],
        );
        assert_eq!(summary.items[0].conversation_id, 2);
        assert_eq!(summary.items[0].last_error, None);
        assert_eq!(summary.items[1].last_error.as_deref(), Some("quota"));
        assert!(summary.items[1].unread);
        // An idle connection's error alone lists nothing.
        let summary = inbox(
            &[SessionGlance {
                last_error: Some("quota".into()),
                ..glance(1)
            }],
            &live,
            vec![],
        );
        assert!(summary.items.is_empty());
    }
}
