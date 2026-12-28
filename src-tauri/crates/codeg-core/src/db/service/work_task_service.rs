//! Work-task CRUD + state machine. Mode-agnostic: every fn takes a plain
//! `&DatabaseConnection` so Tauri commands, Axum handlers, and the task engine
//! share one code path.
//!
//! Invariants enforced here:
//! - Every status transition is a conditional UPDATE (CAS) on the expected
//!   status — and, for engine-driven transitions, the current `run_seq` — so a
//!   canceled/stale generation's late events are zero-side-effect no-ops.
//! - Every transition writes its `work_task_event` row in the SAME transaction
//!   (and the CAS UPDATE is the transaction's first statement, so SQLite takes
//!   the write lock up front — see the busy-snapshot pitfall).
//! - `done` is written only by `merge_landed` (a landed merge) and
//!   `complete_without_merge` (a reviewed task with nothing to land), and never
//!   rolls back; a failed worktree cleanup surfaces as `cleanup_state='failed'`
//!   on the done row.
//! - `deferred_at` (the user's "handle later") only ever sits on a `review` /
//!   `failed` row: [`set_deferred`] is its one writer, and every transition
//!   into or out of those two statuses clears it, so a task that runs again
//!   always comes back to "needs you" rather than to the pile it left.

use chrono::Utc;
use sea_orm::ExprTrait;
use sea_orm::sea_query::{Expr, Query};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, EntityTrait, IntoActiveModel, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, TransactionTrait,
};

use crate::db::entities::work_task::WorkTaskStatus;
use crate::db::entities::{
    conversation_instance_move, conversation_stop, folder, work_task, work_task_event,
    work_task_settings, work_task_source_key, work_task_template,
};
use crate::db::error::DbError;
use crate::db::service::conversation_stop_service::{self, StopState};
use crate::models::{
    AgentPick, WorkTaskConfig, WorkTaskDraft, WorkTaskEventInfo, WorkTaskExtOrigin,
    WorkTaskFolderSettings, WorkTaskInfo, WorkTaskLimitWait, WorkTaskMergeState,
    WorkTaskQueuedMerge,
};

// `WorkTaskPreflight` is referenced via `crate::models::` in its fns to keep
// this import list stable.

pub fn status_str(s: WorkTaskStatus) -> &'static str {
    match s {
        WorkTaskStatus::Todo => "todo",
        WorkTaskStatus::Queued => "queued",
        WorkTaskStatus::Preparing => "preparing",
        WorkTaskStatus::Running => "running",
        WorkTaskStatus::AwaitingInput => "awaiting_input",
        WorkTaskStatus::Review => "review",
        WorkTaskStatus::Merging => "merging",
        WorkTaskStatus::Done => "done",
        WorkTaskStatus::Failed => "failed",
        WorkTaskStatus::Canceled => "canceled",
    }
}

/// Decode the parked merge intent of a row. Tolerant on purpose: the column
/// once held a different (long-dead) shape, and an undecodable value means
/// "nothing queued" rather than an error the board would have to render.
pub fn queued_merge(pending_merge: Option<&str>) -> Option<WorkTaskQueuedMerge> {
    pending_merge.and_then(|s| serde_json::from_str::<WorkTaskQueuedMerge>(s).ok())
}

/// `failure_reason` of a to-do task whose planned start is not the user's: it
/// could not start before, as every connection it may use was used up.
pub const WAITS_FOR_LIMIT: &str = "waits_for_limit";

fn to_info(m: work_task::Model) -> WorkTaskInfo {
    let postponed = m.status == WorkTaskStatus::Todo
        && m.failure_reason.as_deref() == Some(WAITS_FOR_LIMIT);
    WorkTaskInfo {
        id: m.id,
        folder_id: m.folder_id,
        title: m.title,
        config: serde_json::from_str(&m.config).unwrap_or(serde_json::Value::Null),
        status: m.status,
        failure_reason: m.failure_reason.filter(|_| !postponed),
        last_error: m.last_error,
        run_seq: m.run_seq,
        sort_order: m.sort_order,
        worktree_folder_id: m.worktree_folder_id,
        worktree_missing: false, // stamped by the command layer (needs disk + folder rows)
        agent_type: None,        // stamped by the command layer (needs folder settings)
        agent_instance: None,    // stamped with it
        conversation_id: m.conversation_id,
        connection_id: m.connection_id,
        base_branch: m.base_branch,
        base_sha: m.base_sha,
        work_branch: m.work_branch,
        cleanup_state: m.cleanup_state,
        verdict: m.verdict,
        result_summary: m.result_summary,
        files_changed: m.files_changed,
        additions: m.additions,
        deletions: m.deletions,
        merge_commit: m.merge_commit,
        completion_kind: m.completion_kind,
        preflight: m
            .preflight
            .as_deref()
            .and_then(|p| serde_json::from_str(p).ok()),
        merge_queued: queued_merge(m.pending_merge.as_deref()),
        archived_at: m.archived_at,
        scheduled_at: m.scheduled_at,
        deferred_at: m.deferred_at,
        source_kind: m.source_kind,
        source_key: m.source_key,
        source_meta: m
            .source_meta
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        delivery: m
            .delivery
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        personal_agent_dispatch_id: m.personal_agent_dispatch_id,
        writeback_drafts: m
            .writeback_drafts
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        ext_instance: m.ext_instance,
        ext_source: m
            .ext_source
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        latest_progress: None,
        compacting: false,
        background_wait: None,
        limit_wait: postponed.then_some(WorkTaskLimitWait {
            until: m.scheduled_at,
        }),
        conversation_selection: None,
        created_at: m.created_at,
        updated_at: m.updated_at,
        started_at: m.started_at,
        settled_at: m.settled_at,
        finished_at: m.finished_at,
    }
}

fn event_to_info(m: work_task_event::Model) -> WorkTaskEventInfo {
    WorkTaskEventInfo {
        id: m.id,
        task_id: m.task_id,
        kind: m.kind,
        actor: m.actor,
        payload: m
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str(p).ok()),
        created_at: m.created_at,
    }
}

/// Append a timeline event. Callers inside a transition pass the open `txn` so
/// the event commits atomically with the state change.
pub async fn record_event<C: ConnectionTrait>(
    conn: &C,
    task_id: i32,
    kind: &str,
    actor: &str,
    payload: Option<serde_json::Value>,
) -> Result<(), DbError> {
    let active = work_task_event::ActiveModel {
        id: NotSet,
        task_id: Set(task_id),
        kind: Set(kind.to_string()),
        actor: Set(actor.to_string()),
        payload: Set(payload.map(|p| p.to_string())),
        created_at: Set(Utc::now()),
    };
    active.insert(conn).await?;
    Ok(())
}

/// Who started the merge that landed generation `run_seq`: `"user"` or
/// `"auto"`, as its `merge_attempt` recorded — `None` when no attempt is
/// known to be that run's (an older record names no run: the task's latest
/// attempt stands for it, a later run's never does).
pub async fn merge_actor(
    conn: &DatabaseConnection,
    task_id: i32,
    run_seq: i32,
) -> Result<Option<String>, DbError> {
    let Some(e) = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(task_id))
        .filter(work_task_event::Column::Kind.eq("merge_attempt"))
        .order_by_desc(work_task_event::Column::Id)
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    let run = e
        .payload
        .as_deref()
        .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok())
        .and_then(|p| p.get("run_seq").and_then(serde_json::Value::as_i64));
    if run.is_some_and(|r| r != i64::from(run_seq)) {
        return Ok(None);
    }
    Ok(matches!(e.actor.as_str(), "user" | "auto").then_some(e.actor))
}

/// The payload of generation `run_seq`'s `background_wait` when no
/// `background_wait_end` followed it: the engine was holding that run open for
/// its agent's background work when the process went away. `None` when the
/// generation never waited, or its wait was closed.
pub async fn open_background_wait(
    conn: &DatabaseConnection,
    task_id: i32,
    run_seq: i32,
) -> Result<Option<serde_json::Value>, DbError> {
    let events = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(task_id))
        .filter(work_task_event::Column::Kind.is_in(["background_wait", "background_wait_end"]))
        .order_by_desc(work_task_event::Column::Id)
        .all(conn)
        .await?;
    for e in events {
        let Some(payload) = e
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok())
        else {
            continue;
        };
        if payload.get("run_seq").and_then(serde_json::Value::as_i64) != Some(run_seq as i64) {
            continue;
        }
        return Ok((e.kind == "background_wait").then_some(payload));
    }
    Ok(None)
}

async fn status_changed_event<C: ConnectionTrait>(
    conn: &C,
    task_id: i32,
    actor: &str,
    from: Option<WorkTaskStatus>,
    to: WorkTaskStatus,
    extra: Option<serde_json::Value>,
) -> Result<(), DbError> {
    let mut payload = serde_json::json!({ "to": status_str(to) });
    if let Some(from) = from {
        payload["from"] = serde_json::Value::String(status_str(from).to_string());
    }
    if let Some(serde_json::Value::Object(extra)) = extra {
        for (k, v) in extra {
            payload[k] = v;
        }
    }
    record_event(conn, task_id, "status_changed", actor, Some(payload)).await
}

// ── queries ─────────────────────────────────────────────────────────────────

/// Active tasks (optionally per folder), joined on the live folder so tasks of
/// a removed folder are invisible and unschedulable. Board order: sort_order.
pub async fn list(
    conn: &DatabaseConnection,
    folder_id: Option<i32>,
) -> Result<Vec<WorkTaskInfo>, DbError> {
    list_where(conn, folder_id, None).await
}

/// The rows of [`list`] among `ids`: a task [`list`] would leave out (deleted,
/// or its folder is) is absent here too. What a client reads after a change
/// that names its task, instead of the whole board.
pub async fn list_by_ids(
    conn: &DatabaseConnection,
    folder_id: Option<i32>,
    ids: &[i32],
) -> Result<Vec<WorkTaskInfo>, DbError> {
    list_where(conn, folder_id, Some(ids)).await
}

async fn list_where(
    conn: &DatabaseConnection,
    folder_id: Option<i32>,
    ids: Option<&[i32]>,
) -> Result<Vec<WorkTaskInfo>, DbError> {
    let mut q = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null());
    if let Some(fid) = folder_id {
        q = q.filter(work_task::Column::FolderId.eq(fid));
    }
    if let Some(ids) = ids {
        q = q.filter(work_task::Column::Id.is_in(ids.iter().copied()));
    }
    let rows = q
        .order_by_asc(work_task::Column::SortOrder)
        .order_by_asc(work_task::Column::Id)
        .all(conn)
        .await?;
    let mut infos: Vec<WorkTaskInfo> = rows.into_iter().map(to_info).collect();
    annotate_live(conn, &mut infos).await?;
    Ok(infos)
}

/// One page of [`list`], in its order (`sort_order`, then id): the tasks
/// after `after` (a `(sort_order, id)` key, exclusive), at most `limit`,
/// archived ones only with `include_archived`. The extension gateway's
/// `tasks/list` pages with this, so the cursor, the archive filter and the
/// `LIMIT` are in the query and only the page's live tasks are looked up in
/// the event log.
pub async fn list_page(
    conn: &DatabaseConnection,
    folder_id: Option<i32>,
    include_archived: bool,
    after: Option<(i32, i32)>,
    limit: u64,
) -> Result<Vec<WorkTaskInfo>, DbError> {
    let mut q = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null());
    if let Some(fid) = folder_id {
        q = q.filter(work_task::Column::FolderId.eq(fid));
    }
    if !include_archived {
        q = q.filter(work_task::Column::ArchivedAt.is_null());
    }
    if let Some((sort_order, id)) = after {
        q = q.filter(
            Condition::any()
                .add(work_task::Column::SortOrder.gt(sort_order))
                .add(
                    Condition::all()
                        .add(work_task::Column::SortOrder.eq(sort_order))
                        .add(work_task::Column::Id.gt(id)),
                ),
        );
    }
    let rows = q
        .order_by_asc(work_task::Column::SortOrder)
        .order_by_asc(work_task::Column::Id)
        .limit(limit)
        .all(conn)
        .await?;
    let mut infos: Vec<WorkTaskInfo> = rows.into_iter().map(to_info).collect();
    annotate_live(conn, &mut infos).await?;
    Ok(infos)
}

/// Stamps the live tasks among `infos` with what their cards say they are
/// doing (`latest_progress`, `compacting`, `background_wait`).
async fn annotate_live(
    conn: &DatabaseConnection,
    infos: &mut [WorkTaskInfo],
) -> Result<(), DbError> {
    // What a live card says it is doing: the generation's latest
    // `agent_progress` milestone, and whether it is currently parked on a
    // pre-prompt context compaction. Both come from the same sweep.
    //
    // `preparing` is in the set because a round that resumes a session spends
    // that status on a real agent turn — the compaction, which on a full
    // context window runs for minutes with nothing else to show for it.
    let live_ids: Vec<i32> = infos
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                WorkTaskStatus::Preparing
                    | WorkTaskStatus::Running
                    | WorkTaskStatus::AwaitingInput
                    | WorkTaskStatus::Merging
            )
        })
        .map(|t| t.id)
        .collect();
    if !live_ids.is_empty() {
        let events = work_task_event::Entity::find()
            .filter(work_task_event::Column::TaskId.is_in(live_ids))
            .filter(work_task_event::Column::Kind.is_in([
                "agent_progress",
                "context_compact",
                "background_wait",
                "background_wait_end",
            ]))
            .order_by_asc(work_task_event::Column::Id)
            .all(conn)
            .await?;
        // Both readings are GENERATION-SCOPED, on the `run_seq` each event
        // carries. A retry, a follow-up and a merge each bump `run_seq`, and
        // without this the card kept showing the PREVIOUS round's last
        // milestone — a merge in flight narrating the work round it is landing.
        // An event from before this was stamped carries no `run_seq` and counts
        // for no generation; only currently-live tasks lose anything by that,
        // and only until their next milestone.
        let mut latest: std::collections::HashMap<i32, String> = std::collections::HashMap::new();
        let mut compacting: std::collections::HashMap<i32, bool> =
            std::collections::HashMap::new();
        let mut waiting: std::collections::HashMap<
            i32,
            Option<crate::models::WorkTaskBackgroundWait>,
        > = std::collections::HashMap::new();
        let by_id: std::collections::HashMap<i32, i32> =
            infos.iter().map(|t| (t.id, t.run_seq)).collect();
        for e in events {
            let payload = e
                .payload
                .as_deref()
                .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok());
            let Some(payload) = payload else { continue };
            let of_this_run = payload
                .get("run_seq")
                .and_then(serde_json::Value::as_i64)
                .zip(by_id.get(&e.task_id))
                .is_some_and(|(seq, run_seq)| seq == *run_seq as i64);
            if !of_this_run {
                continue;
            }
            match e.kind.as_str() {
                "agent_progress" => {
                    if let Some(m) = payload.get("message").and_then(|m| m.as_str()) {
                        latest.insert(e.task_id, m.to_string()); // ascending id — last wins
                    }
                }
                // A compaction announces itself when the turn goes out and
                // again when it lands, so the LAST word on this generation is
                // the answer: `started` with nothing after it is a turn still
                // running.
                //
                // Two ways to be left holding a `started` that is over, both
                // deliberately unguarded. A launch killed mid-compaction leaves
                // one, but its row leaves this set before anything reads it
                // (requeued, failed, or bounced back to review). And the events
                // are best-effort writes, so a lost outcome insert strands the
                // flag for the rest of that generation. Neither is worth a
                // guard: the cost is one italic line claiming work that has
                // finished, on a card whose status is still telling the truth.
                "context_compact" => {
                    let started =
                        payload.get("status").and_then(|s| s.as_str()) == Some("started");
                    compacting.insert(e.task_id, started);
                }
                // The engine opens a wait when the turn ends with work still
                // running and closes it when it settles the run, so the last
                // of the pair on this generation is the answer — as with the
                // compaction above, and with the same tolerance for a lost
                // closing write: the row's status still tells the truth.
                "background_wait" => {
                    let tasks = payload
                        .get("tasks")
                        .and_then(|t| t.as_array())
                        .map(|tasks| {
                            tasks
                                .iter()
                                .filter_map(|t| t.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    waiting.insert(
                        e.task_id,
                        Some(crate::models::WorkTaskBackgroundWait {
                            since: e.created_at,
                            tasks,
                        }),
                    );
                }
                "background_wait_end" => {
                    waiting.insert(e.task_id, None);
                }
                _ => {}
            }
        }
        for t in infos.iter_mut() {
            if let Some(m) = latest.get(&t.id) {
                t.latest_progress = Some(m.clone());
            }
            t.compacting = compacting.get(&t.id).copied().unwrap_or(false);
            t.background_wait = waiting.get(&t.id).cloned().flatten();
        }
    }
    Ok(())
}

pub async fn get(conn: &DatabaseConnection, id: i32) -> Result<WorkTaskInfo, DbError> {
    Ok(to_info(get_model(conn, id).await?))
}

/// Raw row (includes internal fields like `connection_id` / `merge_state`) for
/// the engine. Errors on missing or soft-deleted rows.
pub async fn get_model(conn: &DatabaseConnection, id: i32) -> Result<work_task::Model, DbError> {
    let row = work_task::Entity::find_by_id(id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("work task {id}")))?;
    if row.deleted_at.is_some() {
        return Err(DbError::NotFound(format!("work task {id}")));
    }
    Ok(row)
}

pub async fn list_events(
    conn: &DatabaseConnection,
    task_id: i32,
    limit: u64,
) -> Result<Vec<WorkTaskEventInfo>, DbError> {
    let rows = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(task_id))
        .order_by_asc(work_task_event::Column::CreatedAt)
        .order_by_asc(work_task_event::Column::Id)
        .limit(limit)
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(event_to_info).collect())
}

/// The task's most recent events of the given kinds, newest first.
///
/// Two departures from `list_events`, both required by anything reasoning about
/// the latest state rather than rendering a timeline:
/// - **newest first.** `list_events` orders ASCENDING before applying its
///   limit, so past `limit` events it returns the task's OLDEST rows and stops
///   seeing recent ones entirely.
/// - **by id, not timestamp.** The log is append-only with an autoincrement
///   key, so id IS insertion order; `created_at` comes from the wall clock,
///   which can tie within a transaction and can step backwards under an NTP
///   correction.
///
/// `kinds` narrows the query rather than the result: filtering after the fact
/// would let a burst of one kind (an agent reporting progress, say) push the
/// rows the caller cares about past the limit.
pub async fn recent_events_of_kinds(
    conn: &DatabaseConnection,
    task_id: i32,
    kinds: &[&str],
    limit: u64,
) -> Result<Vec<WorkTaskEventInfo>, DbError> {
    let rows = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(task_id))
        .filter(work_task_event::Column::Kind.is_in(kinds.iter().copied()))
        .order_by_desc(work_task_event::Column::Id)
        .limit(limit)
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(event_to_info).collect())
}

/// Raw rows in the given statuses. Deliberately does NOT join the folder: the
/// reconcile sweep must also converge tasks whose folder was removed mid-run.
pub async fn list_by_status(
    conn: &DatabaseConnection,
    statuses: &[WorkTaskStatus],
) -> Result<Vec<work_task::Model>, DbError> {
    let rows = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::Status.is_in(statuses.iter().copied()))
        .all(conn)
        .await?;
    Ok(rows)
}

/// Ids of all todo tasks of a folder, in board order (for "start all").
///
/// Tasks with a planned start are left out: "process all" is a bulk shortcut,
/// and silently discarding a time the user picked for one particular task would
/// start an agent earlier than they asked. That task's own start button (or a
/// drag onto the In-progress column) still overrides the plan explicitly.
pub async fn list_todo_ids(
    conn: &DatabaseConnection,
    folder_id: i32,
) -> Result<Vec<i32>, DbError> {
    let rows = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::FolderId.eq(folder_id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
        .filter(work_task::Column::ScheduledAt.is_null())
        .order_by_asc(work_task::Column::SortOrder)
        .order_by_asc(work_task::Column::Id)
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(|m| m.id).collect())
}

/// Next queued task of a folder in board order (the engine's launch pump picks
/// from here while under the folder's pump lock). Joined on the live folder.
pub async fn next_queued(
    conn: &DatabaseConnection,
    folder_id: i32,
    exclude: &[i32],
) -> Result<Option<work_task::Model>, DbError> {
    let mut q = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::FolderId.eq(folder_id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Queued))
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null());
    if !exclude.is_empty() {
        q = q.filter(work_task::Column::Id.is_not_in(exclude.iter().copied()));
    }
    Ok(q.order_by_asc(work_task::Column::SortOrder)
        .order_by_asc(work_task::Column::Id)
        .one(conn)
        .await?)
}

/// Distinct folder ids that currently have pending (todo or queued) tasks over
/// live folders — drives the reconcile tick's pump sweep. Todo is included so
/// auto_process folders get their scheduler pass even when nothing is queued;
/// the pump itself checks the folder's auto flag.
pub async fn folders_with_pending(conn: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
    let rows = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(
            work_task::Column::Status.is_in([WorkTaskStatus::Todo, WorkTaskStatus::Queued]),
        )
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null())
        .all(conn)
        .await?;
    let mut ids: Vec<i32> = rows.into_iter().map(|m| m.folder_id).collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Folders that currently hold todo tasks — the "start all" fan-out set when
/// no folder is selected.
pub async fn folders_with_todos(conn: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
    let rows = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null())
        .all(conn)
        .await?;
    let mut ids: Vec<i32> = rows.into_iter().map(|m| m.folder_id).collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Launched-and-active count per folder (running + awaiting_input + merging).
/// `queued` is deliberately excluded — it is the waiting room the pump drains.
pub async fn active_launched_count(
    conn: &DatabaseConnection,
    folder_id: i32,
) -> Result<u64, DbError> {
    slots_taken(
        conn,
        folder_id,
        [
            WorkTaskStatus::Running,
            WorkTaskStatus::AwaitingInput,
            WorkTaskStatus::Merging,
        ],
    )
    .await
}

/// How many of a folder's tasks in `statuses` take one of its slots. One whose
/// conversation waits until its connection can be used again takes none
/// meanwhile, as others may run on another connection; it has its slot back
/// when it goes on, whether one is free or not.
async fn slots_taken<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
    statuses: impl IntoIterator<Item = WorkTaskStatus>,
) -> Result<u64, DbError> {
    let waiting = Query::select()
        .column(conversation_stop::Column::ConversationId)
        .from(conversation_stop::Entity)
        .and_where(conversation_stop::Column::State.eq(StopState::Waiting))
        .and_where(conversation_stop::Column::Until.gt(Utc::now()))
        .to_owned();
    let count = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::FolderId.eq(folder_id))
        .filter(work_task::Column::Status.is_in(statuses))
        .filter(
            Condition::any()
                .add(work_task::Column::ConversationId.is_null())
                .add(work_task::Column::ConversationId.not_in_subquery(waiting)),
        )
        .count(conn)
        .await?;
    Ok(count)
}

/// Tasks needing the user ("等你处理"): awaiting_input + review + failed, over
/// live folders — minus the ones the user set aside, archived or deferred to
/// handle later. Drives the sidebar badge.
pub async fn attention_count(conn: &DatabaseConnection) -> Result<u64, DbError> {
    let count = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::Status.is_in([
            WorkTaskStatus::AwaitingInput,
            WorkTaskStatus::Review,
            WorkTaskStatus::Failed,
        ]))
        .filter(work_task::Column::ArchivedAt.is_null())
        .filter(work_task::Column::DeferredAt.is_null())
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null())
        .count(conn)
        .await?;
    Ok(count)
}

// ── agent config ────────────────────────────────────────────────────────────

/// A task's agent + mode + config option values. The agent — here, in a
/// config's `agent_type` and in the task settings' `default_agent_type` — is
/// the text form of an [`AgentPick`]: the bare kind by the rules, `kind@slug`
/// or `kind@own` on that source.
pub type AgentTuple = (
    Option<String>,
    Option<String>,
    std::collections::BTreeMap<String, String>,
);

/// Layered agent config: the task's own explicit tuple wins wholesale (kept
/// verbatim); else the folder's task settings agent with its mode/options;
/// else the folder's default agent WITH the task settings' mode/options.
pub fn layer_agent_config(
    cfg: &WorkTaskConfig,
    settings: &WorkTaskFolderSettings,
    folder_default_agent: Option<String>,
) -> AgentTuple {
    if let Some(agent) = cfg.agent_type.clone() {
        return (Some(agent), cfg.mode_id.clone(), cfg.config_values.clone());
    }
    if let Some(agent) = settings.default_agent_type.clone() {
        return (
            Some(agent),
            settings.mode_id.clone(),
            settings.config_values.clone(),
        );
    }
    (
        folder_default_agent,
        settings.mode_id.clone(),
        settings.config_values.clone(),
    )
}

/// The tuple a task runs with: verbatim when it is frozen (its own, possibly
/// "no agent"), else resolved from the folder's task settings exactly like
/// [`layer_agent_config`]. Shared by the engine, the create paths and the
/// legacy backfill.
pub async fn resolve_agent_config<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
    cfg: &WorkTaskConfig,
) -> Result<AgentTuple, DbError> {
    if cfg.agent_config_frozen {
        return Ok((
            cfg.agent_type.clone(),
            cfg.mode_id.clone(),
            cfg.config_values.clone(),
        ));
    }
    let settings = settings_get_effective(conn, folder_id).await?;
    let folder_default = folder::Entity::find_by_id(folder_id)
        .one(conn)
        .await?
        .and_then(|f| f.default_agent_type);
    Ok(layer_agent_config(cfg, &settings, folder_default))
}

/// The agent a pick names, without its source.
pub fn agent_pick_kind(pick: &str) -> &str {
    pick.split_once('@').map_or(pick, |(kind, _)| kind)
}

/// Whether a rerun of a task on `task_agent` goes on in its `conversation`: it
/// runs on that agent, or was moved from it to the one it runs on now. When it
/// never ran on that agent, the agent was changed in the task, and the next
/// run begins a new conversation.
pub async fn run_goes_on_in<C: ConnectionTrait>(
    conn: &C,
    task_agent: &str,
    conversation: &crate::db::entities::conversation::Model,
) -> Result<bool, DbError> {
    if conversation.agent_type == task_agent {
        return Ok(true);
    }
    let moves = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation.id))
        .filter(
            conversation_instance_move::Column::Status
                .eq(conversation_instance_move::MoveStatus::Committed),
        )
        .all(conn)
        .await?;
    Ok(moves
        .iter()
        .any(|row| agent_pick_kind(&row.from_instance) == task_agent))
}

/// Refuse a pick whose source part is no source id. One that is removed is let
/// go by the save (`agent_instance_service::let_go_in_pick`), and whether one
/// can be used is for the launch to say.
fn check_agent_pick(pick: Option<&str>) -> Result<(), DbError> {
    match pick.filter(|pick| pick.contains('@')) {
        Some(pick) => pick
            .parse::<AgentPick>()
            .map(drop)
            .map_err(|e| DbError::Validation(format!("{pick:?} names no connection: {e}"))),
        None => Ok(()),
    }
}

/// Freeze a config that is not frozen yet: replace its selector tuple with
/// the resolved one and stamp the marker. An explicit tuple is kept verbatim;
/// nothing resolvable still freezes with no agent, so a later folder-settings
/// change never configures the task silently. The label snapshot follows the
/// source of the tuple.
pub async fn freeze_agent_config<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
    cfg: &mut WorkTaskConfig,
) -> Result<(), DbError> {
    if cfg.agent_config_frozen {
        return Ok(());
    }
    if cfg.agent_type.is_none() {
        let settings = settings_get_effective(conn, folder_id).await?;
        let (agent, mode, values) = resolve_agent_config(conn, folder_id, cfg).await?;
        cfg.label_snapshot = if settings.default_agent_type.is_some() {
            settings.label_snapshot.clone()
        } else {
            None
        };
        cfg.agent_type = agent;
        cfg.mode_id = mode;
        cfg.config_values = values;
    }
    cfg.agent_config_frozen = true;
    Ok(())
}

/// Overwrite a config JSON's selector tuple and marker with `chosen`'s,
/// leaving every other key (including ones this build does not know) as is.
fn write_selector_tuple(config: &mut serde_json::Value, chosen: &WorkTaskConfig) {
    let Some(obj) = config.as_object_mut() else {
        return;
    };
    let tuple = serde_json::json!({
        "agent_type": chosen.agent_type,
        "mode_id": chosen.mode_id,
        "config_values": chosen.config_values,
        "label_snapshot": chosen.label_snapshot,
    });
    for (k, v) in tuple.as_object().into_iter().flatten() {
        obj.insert(k.clone(), v.clone());
    }
    if chosen.agent_config_frozen {
        obj.insert("agent_config_frozen".into(), serde_json::Value::Bool(true));
    } else {
        obj.remove("agent_config_frozen");
    }
}

/// A draft's config with its selector tuple frozen (see
/// [`freeze_agent_config`]): what every create path stores.
pub async fn frozen_draft_config<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
    config: &serde_json::Value,
) -> Result<serde_json::Value, DbError> {
    let mut cfg = parse_config(config);
    if cfg.agent_config_frozen {
        return Ok(config.clone());
    }
    freeze_agent_config(conn, folder_id, &mut cfg).await?;
    let mut out = config.clone();
    write_selector_tuple(&mut out, &cfg);
    Ok(out)
}

/// A launch's config: a frozen one as stored; a legacy one resolved now and
/// written back frozen, guarded on the row still holding the config text,
/// status and generation the launch read. `Ok(None)` = that write lost to a
/// concurrent cancel / edit: abandon the launch. Nothing resolvable leaves
/// the legacy config as is (today's "no agent configured" failure follows).
pub async fn backfill_frozen_config(
    conn: &DatabaseConnection,
    task: &work_task::Model,
) -> Result<Option<WorkTaskConfig>, DbError> {
    let cfg: WorkTaskConfig = serde_json::from_str(&task.config).unwrap_or_default();
    if cfg.agent_config_frozen {
        return Ok(Some(cfg));
    }
    let original: serde_json::Value =
        serde_json::from_str(&task.config).unwrap_or(serde_json::Value::Null);
    let frozen_json = frozen_draft_config(conn, task.folder_id, &original).await?;
    let frozen = parse_config(&frozen_json);
    if frozen.agent_type.is_none() {
        return Ok(Some(cfg));
    }
    let stored = replace_config(conn, task, &frozen_json).await?;
    Ok(stored.then_some(frozen))
}

/// Store `config` as the one of `task`, unless the row no longer holds the
/// config text, status and generation `task` was read with (`false`).
async fn replace_config(
    conn: &DatabaseConnection,
    task: &work_task::Model,
    config: &serde_json::Value,
) -> Result<bool, DbError> {
    let text = serde_json::to_string(config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::Config, Expr::value(text))
        .filter(work_task::Column::Id.eq(task.id))
        .filter(work_task::Column::Config.eq(task.config.clone()))
        .filter(work_task::Column::Status.eq(task.status))
        .filter(work_task::Column::RunSeq.eq(task.run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// Run `run_seq` of a task goes on in a new conversation, on the agent its
/// last one was moved to. No move ties the new one to the agent the task names
/// ([`run_goes_on_in`]), so the task names `agent` from here on, without the
/// mode and options picked for the other. `false`: edited, or a later run's.
pub async fn keep_run_agent(
    conn: &DatabaseConnection,
    task_id: i32,
    run_seq: i32,
    agent: &str,
) -> Result<bool, DbError> {
    let task = get_model(conn, task_id).await?;
    if task.run_seq != run_seq {
        return Ok(false);
    }
    let mut config: serde_json::Value = serde_json::from_str(&task.config)
        .map_err(|e| DbError::Validation(format!("config not readable: {e}")))?;
    let on_agent = WorkTaskConfig {
        agent_type: Some(agent.to_string()),
        agent_config_frozen: true,
        ..Default::default()
    };
    write_selector_tuple(&mut config, &on_agent);
    replace_config(conn, &task, &config).await
}

/// The selector part of a task config, for "did the client change it?"
fn selector_tuple(cfg: &WorkTaskConfig) -> AgentTuple {
    (
        cfg.agent_type.clone(),
        cfg.mode_id.clone(),
        cfg.config_values.clone(),
    )
}

// ── CRUD ────────────────────────────────────────────────────────────────────

fn parse_config(config: &serde_json::Value) -> WorkTaskConfig {
    serde_json::from_value(config.clone()).unwrap_or_default()
}

fn validate_draft(draft: &WorkTaskDraft) -> Result<(), DbError> {
    if draft.title.trim().is_empty() {
        return Err(DbError::Validation("title is required".into()));
    }
    let cfg = parse_config(&draft.config);
    if cfg.display_text.trim().is_empty() && cfg.prompt_blocks.is_empty() {
        return Err(DbError::Validation("prompt is required".into()));
    }
    check_agent_pick(cfg.agent_type.as_deref())
}

pub async fn create(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
) -> Result<WorkTaskInfo, DbError> {
    match create_inner(conn, draft, None, None).await? {
        Made::Task(t) => Ok(*t),
        // Not a dispatch's: nothing to hook up, nothing to refuse it.
        Made::Bind(_) => Err(DbError::Validation("no dispatch to hook the task up to".into())),
    }
}

/// Create a task on behalf of a personal-agent dispatch. The ONLY path that
/// writes `personal_agent_dispatch_id`, in the same insert as the row itself,
/// so the task is the dispatch's from its first moment. It lands as the
/// board's settings say, like any other task.
/// What creating a personal agent's dispatch's task came to.
#[derive(Debug)]
pub enum CreateForDispatch {
    Created(Box<WorkTaskInfo>),
    /// The dispatch was stopped first: no task.
    Stopped,
    /// An earlier start of the dispatch made its task already: no other.
    Already(i32),
}

/// A task for a personal agent's dispatch, hooked up to it in the same
/// transaction ([`crate::db::service::personal_agent_service::bind_work_task_in`]).
pub async fn create_for_personal_agent(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
    dispatch_id: i32,
) -> Result<CreateForDispatch, DbError> {
    match create_inner(conn, draft, Some(dispatch_id), None).await? {
        Made::Task(t) => Ok(CreateForDispatch::Created(t)),
        Made::Bind(crate::db::service::personal_agent_service::Bind::Already(t)) => {
            Ok(CreateForDispatch::Already(t))
        }
        Made::Bind(_) => Ok(CreateForDispatch::Stopped),
    }
}

/// Create a task on behalf of an extension (`tasks/create`). The ONLY path
/// that writes `ext_instance` / `ext_source`, in the same insert as the row
/// itself: the gateway names the calling instance, so an extension can
/// neither claim another's tasks nor create one unmarked. A config with a
/// `branch_hint` gets its `branch_suffix` drawn here, once — whatever the
/// caller put there is replaced.
pub async fn create_for_extension(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
    origin: &WorkTaskExtOrigin,
) -> Result<WorkTaskInfo, DbError> {
    let mut draft = draft;
    if let Some(obj) = draft.config.as_object_mut() {
        let hinted = obj
            .get("branch_hint")
            .and_then(|h| h.as_str())
            .is_some_and(|h| !h.trim().is_empty());
        if hinted {
            obj.insert(
                "branch_suffix".to_string(),
                serde_json::Value::String(branch_suffix()),
            );
        } else {
            obj.remove("branch_suffix");
        }
    }
    match create_inner(conn, draft, None, Some(origin)).await? {
        Made::Task(t) => Ok(*t),
        Made::Bind(_) => Err(DbError::Validation("no dispatch to hook the task up to".into())),
    }
}

/// Length of [`WorkTaskConfig::branch_suffix`].
pub const BRANCH_SUFFIX_LEN: usize = 6;

/// [`BRANCH_SUFFIX_LEN`] random characters from `[a-z0-9]` (36⁶ ≈ 2.2
/// billion): unique enough that two installations handling one issue do not
/// push the same branch.
pub fn branch_suffix() -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    uuid::Uuid::new_v4()
        .as_bytes()
        .iter()
        .take(BRANCH_SUFFIX_LEN)
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect()
}

/// What `create_inner` made: the task, or — a dispatch's — why not.
enum Made {
    Task(Box<WorkTaskInfo>),
    Bind(crate::db::service::personal_agent_service::Bind),
}

async fn create_inner(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
    dispatch_id: Option<i32>,
    ext: Option<&WorkTaskExtOrigin>,
) -> Result<Made, DbError> {
    // A dispatched task was written by the personal agent, an extension's by
    // the extension, not typed by the user; the timeline says so.
    let actor = if dispatch_id.is_some() {
        "agent"
    } else if ext.is_some() {
        "extension"
    } else {
        "user"
    };
    validate_draft(&draft)?;
    // The target folder must exist, be live, and be a project root (a task
    // bound to a worktree folder would nest worktrees at launch).
    let folder = folder::Entity::find_by_id(draft.folder_id)
        .one(conn)
        .await?
        .filter(|f| f.deleted_at.is_none())
        .ok_or_else(|| DbError::NotFound(format!("folder {}", draft.folder_id)))?;
    if folder.parent_id.is_some() {
        return Err(DbError::Validation(
            "tasks must target a project folder, not a worktree".into(),
        ));
    }
    // Fixed at creation: the task runs with this tuple, never with whatever
    // the folder's task settings say at a later launch.
    let mut draft = draft;
    draft.config = frozen_draft_config(conn, draft.folder_id, &draft.config).await?;
    let config_str = serde_json::to_string(&draft.config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;
    let now = Utc::now();
    let max_order = work_task::Entity::find()
        .filter(work_task::Column::FolderId.eq(draft.folder_id))
        .order_by_desc(work_task::Column::SortOrder)
        .one(conn)
        .await?
        .map(|m| m.sort_order)
        .unwrap_or(0);

    let txn = conn.begin().await?;
    let row = insert_todo_row(
        &txn,
        &draft,
        config_str,
        max_order,
        now,
        None,
        dispatch_id,
        ext,
    )
    .await?;
    let payload = match (dispatch_id, ext) {
        (Some(id), _) => Some(serde_json::json!({ "personal_agent_dispatch": id })),
        (None, Some(ext)) => Some(serde_json::json!({ "extension": ext.instance })),
        (None, None) => None,
    };
    record_event(&txn, row.id, "created", actor, payload).await?;
    if let Some(d) = dispatch_id {
        let bind = crate::db::service::personal_agent_service::bind_work_task_in(&txn, d, row.id).await?;
        if bind != crate::db::service::personal_agent_service::Bind::Bound {
            txn.rollback().await?;
            return Ok(Made::Bind(bind));
        }
    }
    txn.commit().await?;
    Ok(Made::Task(Box::new(to_info(row))))
}

/// A task a personal-agent dispatch makes on a pull request (7.4): the
/// pull request is its source, so it works on that branch and its delivery
/// pushes back to it, exactly as a forge-triggered pull-request task does.
/// Refused — the active task returned — when another active task already
/// works on the same pull request: two of them pushing to one branch would
/// undo each other.
pub async fn create_on_pull_for_personal_agent(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
    source: crate::models::WorkTaskSource,
    dispatch_id: i32,
) -> Result<ForgeCreateOutcome, DbError> {
    validate_draft(&draft)?;
    let folder = folder::Entity::find_by_id(draft.folder_id)
        .one(conn)
        .await?
        .filter(|f| f.deleted_at.is_none())
        .ok_or_else(|| DbError::NotFound(format!("folder {}", draft.folder_id)))?;
    if folder.parent_id.is_some() {
        return Err(DbError::Validation(
            "tasks must target a project folder, not a worktree".into(),
        ));
    }
    // Fixed at creation, as every create path does.
    let mut draft = draft;
    draft.config = frozen_draft_config(conn, draft.folder_id, &draft.config).await?;
    let config_str = serde_json::to_string(&draft.config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;
    let now = Utc::now();
    let max_order = work_task::Entity::find()
        .filter(work_task::Column::FolderId.eq(draft.folder_id))
        .order_by_desc(work_task::Column::SortOrder)
        .one(conn)
        .await?
        .map(|m| m.sort_order)
        .unwrap_or(0);
    let txn = conn.begin().await?;
    // FIRST statement: the write (see `create_from_forge_by`).
    let row = insert_todo_row(
        &txn,
        &draft,
        config_str,
        max_order,
        now,
        Some(&source),
        Some(dispatch_id),
        None,
    )
    .await?;
    if let Some(existing) = other_active_with_same_source(&txn, row.id, &source.key).await? {
        txn.rollback().await?;
        return Ok(ForgeCreateOutcome::Duplicate(vec![SourceConflict {
            key: source.key.clone(),
            existing: to_info(existing),
        }]));
    }
    record_event(
        &txn,
        row.id,
        "created",
        "agent",
        Some(serde_json::json!({ "personal_agent_dispatch": dispatch_id })),
    )
    .await?;
    record_event(
        &txn,
        row.id,
        "forge_linked",
        "agent",
        Some(serde_json::json!({ "source_key": source.key, "kind": source.kind })),
    )
    .await?;
    match crate::db::service::personal_agent_service::bind_work_task_in(&txn, dispatch_id, row.id).await? {
        crate::db::service::personal_agent_service::Bind::Bound => {}
        crate::db::service::personal_agent_service::Bind::Stopped => {
            txn.rollback().await?;
            return Ok(ForgeCreateOutcome::DispatchStopped);
        }
        crate::db::service::personal_agent_service::Bind::Already(t) => {
            txn.rollback().await?;
            return Ok(ForgeCreateOutcome::DispatchAlready(t));
        }
    }
    txn.commit().await?;
    Ok(ForgeCreateOutcome::Created(Box::new(to_info(row))))
}

/// Outcome of a forge-triggered create: either the new task, or the ACTIVE
/// tasks that already handle its items (dedup hit, not an error — the UI
/// offers "view it" / "create anyway").
#[derive(Debug)]
pub enum ForgeCreateOutcome {
    /// Boxed: the row dwarfs the conflict list beside it.
    Created(Box<WorkTaskInfo>),
    /// Every item of the new task that a live task already handles, in the
    /// new task's own order, each with the newest such task. Never empty; a
    /// task triggered from one item has exactly one entry.
    Duplicate(Vec<SourceConflict>),
    /// A personal agent's dispatch's task: the dispatch was stopped first.
    DispatchStopped,
    /// A personal agent's dispatch's task: an earlier start made it.
    DispatchAlready(i32),
}

/// One item of a task being created that ANOTHER live task already handles.
#[derive(Debug)]
pub struct SourceConflict {
    /// The item's canonical source key.
    pub key: String,
    pub existing: WorkTaskInfo,
}

/// Create a forge-triggered task. This is the ONLY path that writes the
/// source columns — the public `create` (DTO-driven) cannot mint provenance,
/// so a forged client draft can never bypass the trigger command's repo
/// validation and untrusted-data envelope.
///
/// Concurrency shape (the repo's write-first idiom, same reason as
/// `auto_claim_next`): the INSERT is the transaction's FIRST statement, so the
/// SQLite write lock is taken up front and a concurrent trigger simply waits —
/// a dedup SELECT before the first write would make this a deferred
/// read-then-write transaction, and under WAL the loser of that upgrade gets
/// `database is locked` instead of the promised `Duplicate` answer. The dedup
/// check then runs AFTER the insert, inside the same lock, and rolls the fresh
/// row back on a hit. `max_order` is read outside the transaction exactly like
/// `create` does — a stale value only affects board ordering, never
/// correctness.
pub async fn create_from_forge(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
    source: crate::models::WorkTaskSource,
    force: bool,
) -> Result<ForgeCreateOutcome, DbError> {
    create_from_forge_by(conn, draft, source, force, None).await
}

/// [`create_from_forge`], saying who asked: `auto_trigger = None` is a person
/// (the trigger dialog), `Some(trigger)` is the repository panel's
/// auto-processing and what woke it (`schedule` / `webhook` / `manual`). The
/// timeline's `created` event carries it — actor `auto` and the trigger in its
/// payload — so a task nobody clicked can say where it came from.
pub async fn create_from_forge_by(
    conn: &DatabaseConnection,
    draft: WorkTaskDraft,
    source: crate::models::WorkTaskSource,
    force: bool,
    auto_trigger: Option<&str>,
) -> Result<ForgeCreateOutcome, DbError> {
    validate_draft(&draft)?;
    let folder = folder::Entity::find_by_id(draft.folder_id)
        .one(conn)
        .await?
        .filter(|f| f.deleted_at.is_none())
        .ok_or_else(|| DbError::NotFound(format!("folder {}", draft.folder_id)))?;
    if folder.parent_id.is_some() {
        return Err(DbError::Validation(
            "tasks must target a project folder, not a worktree".into(),
        ));
    }
    // Frozen at creation, read OUTSIDE the insert-first dedup transaction.
    let mut draft = draft;
    draft.config = frozen_draft_config(conn, draft.folder_id, &draft.config).await?;
    let config_str = serde_json::to_string(&draft.config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;
    let now = Utc::now();
    let max_order = work_task::Entity::find()
        .filter(work_task::Column::FolderId.eq(draft.folder_id))
        .order_by_desc(work_task::Column::SortOrder)
        .one(conn)
        .await?
        .map(|m| m.sort_order)
        .unwrap_or(0);

    let txn = conn.begin().await?;
    // FIRST statement: the write. See the doc comment — this is load-bearing.
    let row =
        insert_todo_row(&txn, &draft, config_str, max_order, now, Some(&source), None, None)
            .await?;
    if !force {
        let keys: Vec<String> = source.keys().cloned().collect();
        let conflicts = other_active_for_keys(&txn, row.id, &keys).await?;
        if !conflicts.is_empty() {
            txn.rollback().await?;
            return Ok(ForgeCreateOutcome::Duplicate(
                conflicts
                    .into_iter()
                    .map(|(key, existing)| SourceConflict {
                        key,
                        existing: to_info(existing),
                    })
                    .collect(),
            ));
        }
    }
    let (actor, created_payload) = match auto_trigger {
        None => ("user", None),
        Some(trigger) => ("auto", Some(serde_json::json!({ "auto": trigger }))),
    };
    record_event(&txn, row.id, "created", actor, created_payload).await?;
    // `source_key` is the lead item, as it always was; a task made from
    // several items names all of them besides.
    let mut linked = serde_json::json!({ "source_key": source.key, "kind": source.kind });
    if !source.extra_keys.is_empty() {
        linked["source_keys"] = serde_json::json!(source.keys().collect::<Vec<_>>());
    }
    record_event(&txn, row.id, "forge_linked", actor, Some(linked)).await?;
    txn.commit().await?;
    Ok(ForgeCreateOutcome::Created(Box::new(to_info(row))))
}

/// Which of `keys` have EVER had a task — any status, archived and deleted
/// rows included.
///
/// The question auto-processing asks before it mints anything, and it is
/// deliberately wider than the create dedup (live tasks only): an item whose
/// automatic task was finished, canceled or deleted has been dealt with, and
/// picking it up again on the next scan would undo the user's own decision
/// every few minutes. Starting another task by hand stays possible — that path
/// never asks this.
pub async fn source_keys_ever_tasked(
    conn: &DatabaseConnection,
    keys: &[String],
) -> Result<std::collections::HashSet<String>, DbError> {
    let mut found = std::collections::HashSet::new();
    // Chunked so a scan of a busy repository cannot outgrow SQLite's
    // bound-parameter limit in one `IN (…)`. Straight off the item rows, which
    // outlive their task's soft delete — every item of a task made from
    // several issues counts, not only the one its row names.
    for chunk in keys.chunks(KEY_CHUNK) {
        let rows: Vec<String> = work_task_source_key::Entity::find()
            .select_only()
            .column(work_task_source_key::Column::SourceKey)
            .filter(work_task_source_key::Column::SourceKey.is_in(chunk.iter().cloned()))
            .into_tuple()
            .all(conn)
            .await?;
        found.extend(rows);
    }
    Ok(found)
}

/// How many keys one `IN (…)` carries — far below SQLite's bound-parameter
/// limit, whatever a caller hands in.
const KEY_CHUNK: usize = 500;

/// Every non-terminal status — the single definition of "active" shared by
/// the create dedup and the resurrection guards, so the two can never drift.
pub const ACTIVE_STATUSES: [WorkTaskStatus; 7] = [
    WorkTaskStatus::Todo,
    WorkTaskStatus::Queued,
    WorkTaskStatus::Preparing,
    WorkTaskStatus::Running,
    WorkTaskStatus::AwaitingInput,
    WorkTaskStatus::Review,
    WorkTaskStatus::Merging,
];

/// The wire-detectable error of a blocked resurrection: the frontend matches
/// on the `duplicate_active_source` marker to offer "re-open anyway".
fn duplicate_active_source_error(other: &work_task::Model) -> DbError {
    DbError::Validation(format!(
        "duplicate_active_source: task #{} ({}) is already active for this work item",
        other.id, other.title
    ))
}

/// Does ANOTHER active task handle this work item? The newest one if so.
pub async fn other_active_with_same_source<C: ConnectionTrait>(
    conn: &C,
    task_id: i32,
    source_key: &str,
) -> Result<Option<work_task::Model>, DbError> {
    Ok(other_active_for_keys(conn, task_id, &[source_key.to_string()])
        .await?
        .into_iter()
        .next()
        .map(|(_, task)| task))
}

/// For each of `keys` that ANOTHER active task (not `task_id`, not deleted)
/// handles, that key with the newest such task — in the order `keys` came
/// in, which for a task's own items is its own order.
///
/// The dedup of a create and the resurrection guards of a retry or requeue
/// both ask this, inside their writing transaction. Read from the item rows,
/// so an item a combined task handles is guarded like the one its row names.
pub async fn other_active_for_keys<C: ConnectionTrait>(
    conn: &C,
    task_id: i32,
    keys: &[String],
) -> Result<Vec<(String, work_task::Model)>, DbError> {
    let mut newest: std::collections::HashMap<String, work_task::Model> =
        std::collections::HashMap::new();
    for chunk in keys.chunks(KEY_CHUNK) {
        let rows = work_task_source_key::Entity::find()
            .filter(work_task_source_key::Column::SourceKey.is_in(chunk.iter().cloned()))
            .filter(work_task_source_key::Column::TaskId.ne(task_id))
            .find_also_related(work_task::Entity)
            .filter(work_task::Column::DeletedAt.is_null())
            .filter(work_task::Column::Status.is_in(ACTIVE_STATUSES))
            .order_by_desc(work_task::Column::CreatedAt)
            .order_by_desc(work_task::Column::Id)
            .all(conn)
            .await?;
        for (item, task) in rows {
            if let Some(task) = task {
                newest.entry(item.source_key).or_insert(task);
            }
        }
    }
    Ok(keys
        .iter()
        .filter_map(|key| newest.remove(key).map(|task| (key.clone(), task)))
        .collect())
}

/// The items a task handles, lead first.
pub async fn task_source_keys<C: ConnectionTrait>(
    conn: &C,
    task_id: i32,
) -> Result<Vec<String>, DbError> {
    Ok(work_task_source_key::Entity::find()
        .select_only()
        .column(work_task_source_key::Column::SourceKey)
        .filter(work_task_source_key::Column::TaskId.eq(task_id))
        .order_by_asc(work_task_source_key::Column::Position)
        .order_by_asc(work_task_source_key::Column::Id)
        .into_tuple()
        .all(conn)
        .await?)
}

/// The items of each of `task_ids`, lead first — what the reverse lookup
/// says about a task made from several issues besides its status.
pub async fn source_keys_of_tasks(
    conn: &DatabaseConnection,
    task_ids: &[i32],
) -> Result<std::collections::HashMap<i32, Vec<String>>, DbError> {
    let mut out: std::collections::HashMap<i32, Vec<String>> = std::collections::HashMap::new();
    for chunk in task_ids.chunks(KEY_CHUNK) {
        let rows = work_task_source_key::Entity::find()
            .filter(work_task_source_key::Column::TaskId.is_in(chunk.iter().copied()))
            .order_by_asc(work_task_source_key::Column::TaskId)
            .order_by_asc(work_task_source_key::Column::Position)
            .order_by_asc(work_task_source_key::Column::Id)
            .all(conn)
            .await?;
        for row in rows {
            out.entry(row.task_id).or_default().push(row.source_key);
        }
    }
    Ok(out)
}

/// Resurrection guard: does ANOTHER active task handle one of this task's
/// items? Called (inside the claiming/requeue transaction) before a
/// failed/canceled forge task returns to the active set — without it,
/// "trigger a replacement, then requeue the old card" silently ends with two
/// live tasks on one issue. Every item counts: a combined task coming back
/// while one of its issues has moved on to a task of its own is the same
/// collision.
async fn other_active_for_task<C: ConnectionTrait>(
    conn: &C,
    task_id: i32,
) -> Result<Option<work_task::Model>, DbError> {
    let keys = task_source_keys(conn, task_id).await?;
    if keys.is_empty() {
        return Ok(None);
    }
    Ok(other_active_for_keys(conn, task_id, &keys)
        .await?
        .into_iter()
        .next()
        .map(|(_, task)| task))
}

/// Latest task row (any state, newest `created_at` per key) for each of the
/// given source keys — the workbench's reverse lookup for its visible rows.
/// One indexed query over the item rows; missing keys simply have no entry.
/// The key handed back is the ITEM's, so every issue of a combined task maps
/// to that task, not only the one its row names.
pub async fn lookup_latest_by_source_keys(
    conn: &DatabaseConnection,
    keys: &[String],
) -> Result<Vec<(String, work_task::Model)>, DbError> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for chunk in keys.chunks(KEY_CHUNK) {
        let rows = work_task_source_key::Entity::find()
            .filter(work_task_source_key::Column::SourceKey.is_in(chunk.iter().cloned()))
            .find_also_related(work_task::Entity)
            .filter(work_task::Column::DeletedAt.is_null())
            .order_by_desc(work_task::Column::CreatedAt)
            .order_by_desc(work_task::Column::Id)
            .all(conn)
            .await?;
        for (item, task) in rows {
            let Some(task) = task else { continue };
            if seen.insert(item.source_key.clone()) {
                out.push((item.source_key, task));
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn insert_todo_row<C: ConnectionTrait>(
    txn: &C,
    draft: &WorkTaskDraft,
    config_str: String,
    max_order: i32,
    now: chrono::DateTime<Utc>,
    source: Option<&crate::models::WorkTaskSource>,
    dispatch_id: Option<i32>,
    ext: Option<&WorkTaskExtOrigin>,
) -> Result<work_task::Model, DbError> {
    let source_meta = source
        .map(|s| {
            serde_json::to_string(&s.meta)
                .map_err(|e| DbError::Validation(format!("source meta not serializable: {e}")))
        })
        .transpose()?;
    let ext_source = ext
        .and_then(|e| e.source.as_ref())
        .map(|s| {
            serde_json::to_string(s)
                .map_err(|e| DbError::Validation(format!("extension source not serializable: {e}")))
        })
        .transpose()?;
    let active = work_task::ActiveModel {
        id: NotSet,
        folder_id: Set(draft.folder_id),
        title: Set(draft.title.trim().to_string()),
        config: Set(config_str),
        status: Set(WorkTaskStatus::Todo),
        failure_reason: Set(None),
        last_error: Set(None),
        run_seq: Set(0),
        sort_order: Set(max_order + 1),
        worktree_folder_id: Set(None),
        conversation_id: Set(None),
        connection_id: Set(None),
        base_branch: Set(None),
        base_sha: Set(None),
        work_branch: Set(None),
        merge_state: Set(None),
        pending_merge: Set(None),
        cleanup_state: Set(None),
        verdict: Set(None),
        result_summary: Set(None),
        files_changed: Set(None),
        additions: Set(None),
        deletions: Set(None),
        merge_commit: Set(None),
        completion_kind: Set(None),
        preflight: Set(None),
        archived_at: Set(None),
        scheduled_at: Set(None),
        deferred_at: Set(None),
        source_kind: Set(source.map(|s| s.kind.clone())),
        source_key: Set(source.map(|s| s.key.clone())),
        source_meta: Set(source_meta),
        delivery: Set(None),
        personal_agent_dispatch_id: Set(dispatch_id),
        writeback_drafts: Set(None),
        ext_instance: Set(ext.map(|e| e.instance.clone())),
        ext_source: Set(ext_source),
        created_at: Set(now),
        updated_at: Set(now),
        started_at: Set(None),
        settled_at: Set(None),
        finished_at: Set(None),
        deleted_at: Set(None),
    };
    let row = active.insert(txn).await?;
    // The task's items, in the same transaction as the row that carries them
    // — the one record every "which tasks handle item X" question reads.
    if let Some(source) = source {
        let items = source
            .keys()
            .enumerate()
            .map(|(position, key)| work_task_source_key::ActiveModel {
                id: NotSet,
                task_id: Set(row.id),
                source_key: Set(key.clone()),
                position: Set(position as i32),
            })
            .collect::<Vec<_>>();
        work_task_source_key::Entity::insert_many(items).exec(txn).await?;
    }
    Ok(row)
}

/// Edit title/config. Only meaningful outside an active run: allowed in
/// todo / failed / canceled. Moving to another folder is allowed only for a
/// pristine todo (no worktree minted yet).
/// How an edit treats the task's selector tuple (agent / mode / options).
/// Both default to `false`, which is what an older client sends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkTaskUpdateFlags {
    /// The editor's selectors were not touched: keep the CURRENT row's tuple
    /// and marker, whatever the (possibly stale) dialog sent.
    #[serde(default)]
    pub selection_untouched: bool,
    /// "Back to task settings": resolve the folder's task settings NOW and
    /// freeze that.
    #[serde(default)]
    pub selection_reset: bool,
    /// Only the selector tuple is edited (the review-time editor of a legacy
    /// replaced-agent task): refused unless the title, folder and work order
    /// still equal the CURRENT row's, so a stale dialog can never write an
    /// older brief back.
    #[serde(default)]
    pub selector_only: bool,
}

pub async fn update(
    conn: &DatabaseConnection,
    id: i32,
    draft: WorkTaskDraft,
) -> Result<WorkTaskInfo, DbError> {
    update_with(conn, id, draft, WorkTaskUpdateFlags::default()).await
}

/// The JSON keys of a config's selector tuple; the rest is the work order.
const SELECTOR_KEYS: [&str; 5] = [
    "agent_type",
    "mode_id",
    "config_values",
    "label_snapshot",
    "agent_config_frozen",
];

/// A config's work order, without its selector tuple — for "did a review
/// edit change anything but the selection?".
fn work_order_part(config: &serde_json::Value) -> serde_json::Value {
    let mut v = config.clone();
    if let Some(obj) = v.as_object_mut() {
        for k in SELECTOR_KEYS {
            obj.remove(k);
        }
    }
    v
}

/// Edit a task. The selector tuple is merged server-side (codeg#1179):
///
/// - a task that already has a conversation keeps its AGENT — any edit that
///   would change it is rejected — and its tuple is kept verbatim: its
///   agent, source, model and options are changed in that conversation, and
///   a rerun continues it on what it runs on now with its own selection. The
///   exception is a legacy task whose agent was changed while bound (its
///   conversation never ran on that agent): its next run starts a new
///   conversation with the task's tuple, so deliberate tuple edits ARE kept
///   (agent still locked), also as a selector-only edit while the task is in
///   review;
/// - otherwise an untouched selection, the same tuple, or an ambiguous
///   `agent_type: null` without a reset keeps the CURRENT tuple and marker;
///   a reset resolves the folder's task settings now; any other tuple is an
///   explicit change. Every outcome is frozen — no edit ever re-inherits.
///
/// The marker is never taken from the payload. Read and written in one
/// write-first transaction.
pub async fn update_with(
    conn: &DatabaseConnection,
    id: i32,
    draft: WorkTaskDraft,
    flags: WorkTaskUpdateFlags,
) -> Result<WorkTaskInfo, DbError> {
    validate_draft(&draft)?;
    let txn = conn.begin().await?;
    // Write first: claim the writer lock before reading (see
    // `persist_fork_outcome` for why a read-first transaction can fail).
    let claimed = work_task::Entity::update_many()
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if claimed.rows_affected != 1 {
        txn.rollback().await?;
        return Err(DbError::NotFound(format!("work task {id}")));
    }
    let row = work_task::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("work task {id}")))?;

    let current: WorkTaskConfig = serde_json::from_str(&row.config).unwrap_or_default();
    let incoming = parse_config(&draft.config);
    let conversation = match row.conversation_id {
        Some(cid) => {
            crate::db::entities::conversation::Entity::find_by_id(cid).one(&txn).await?
        }
        None => None,
    };
    let bound = conversation.is_some();
    let (current_agent, _, _) = resolve_agent_config(&txn, row.folder_id, &current).await?;
    let current_agent = current_agent.map(|pick| agent_pick_kind(&pick).to_owned());
    // A legacy task whose agent was changed while bound: its next run replaces
    // the conversation.
    let mismatched = match (&current_agent, &conversation) {
        (Some(agent), Some(conversation)) => !run_goes_on_in(&txn, agent, conversation).await?,
        _ => false,
    };
    // The agents a bound task may name: its own, and the one its conversation
    // was moved to.
    let locked_agents = [
        current_agent,
        conversation.filter(|_| !mismatched).map(|c| c.agent_type),
    ];

    let editable = matches!(
        row.status,
        WorkTaskStatus::Todo | WorkTaskStatus::Failed | WorkTaskStatus::Canceled
    );
    let work_order_unchanged = draft.folder_id == row.folder_id
        && draft.title.trim() == row.title
        && work_order_part(&draft.config)
            == work_order_part(
                &serde_json::from_str::<serde_json::Value>(&row.config)
                    .unwrap_or(serde_json::Value::Null),
            );
    if flags.selector_only && !work_order_unchanged {
        return Err(DbError::Validation(
            "the task changed since the editor opened — reopen it to edit".into(),
        ));
    }
    let selector_only_review_edit =
        row.status == WorkTaskStatus::Review && mismatched && work_order_unchanged;
    if !editable && !selector_only_review_edit {
        return Err(DbError::Validation(
            "only todo, failed, or canceled tasks can be edited".into(),
        ));
    }
    if draft.folder_id != row.folder_id
        && (row.status != WorkTaskStatus::Todo || row.worktree_folder_id.is_some())
    {
        return Err(DbError::Validation(
            "a task that already ran cannot move to another folder".into(),
        ));
    }
    // A forge-sourced task is pinned to the folder whose git remote was
    // validated against the source repository at trigger time; moving it —
    // even as a pristine todo — would void that check and run an issue's
    // prompt against an unrelated repo. Re-trigger in the right folder instead.
    if draft.folder_id != row.folder_id && row.source_kind.is_some() {
        return Err(DbError::Validation(
            "a forge-sourced task cannot move to another folder; trigger it again from the issue instead".into(),
        ));
    }

    // The tuple the edit asks for, if it asks for one at all.
    let requested: Option<WorkTaskConfig> = if flags.selection_untouched {
        None
    } else if flags.selection_reset {
        let mut reset = WorkTaskConfig::default();
        freeze_agent_config(&txn, draft.folder_id, &mut reset).await?;
        Some(reset)
    } else if selector_tuple(&incoming) == selector_tuple(&current) {
        None
    } else if incoming.agent_type.is_none() {
        // Ambiguous: an older client's untouched save, possibly from a dialog
        // opened before the task froze. Never a silent re-inherit.
        None
    } else {
        let mut explicit = incoming.clone();
        explicit.agent_config_frozen = true;
        Some(explicit)
    };
    if bound {
        if let Some(req) = requested.as_ref() {
            // Including a reset that resolves to NO agent: a bound task keeps
            // the agent it has.
            let agent = req.agent_type.as_deref().map(agent_pick_kind);
            if agent.is_none() || !locked_agents.iter().any(|a| a.as_deref() == agent) {
                return Err(DbError::Validation(
                    "this task already has a conversation — its agent can't be changed".into(),
                ));
            }
        }
    }
    // What is stored: the requested tuple where an edit may change it, the
    // current one otherwise.
    let chosen: WorkTaskConfig = match requested {
        Some(req) if !bound || mismatched => req,
        _ => current.clone(),
    };

    // `deliverable` is trigger-owned (a forge scenario stamps it; no editor
    // shows or edits it), and the dialog rebuilds the config from its own
    // fields — so an ABSENT key on an edit means "the client never knew",
    // not "clear it". Dropping it would silently restore the write licence
    // on a report task's next launch. Preserved at the JSON level: passing
    // the value through `WorkTaskConfig` here would strip every field this
    // build does not know about. An explicit `"deliverable": null` still
    // clears (that is a statement, not ignorance).
    //
    // `branch_hint` (an extension's, from `tasks/create`) is kept the same
    // way. `branch_suffix` is server-owned outright: drawn once at creation
    // and fixed, so the stored one always wins over whatever an edit sends.
    let mut config = draft.config;
    if let (Some(obj), Ok(stored)) = (
        config.as_object_mut(),
        serde_json::from_str::<serde_json::Value>(&row.config),
    ) {
        for key in ["deliverable", "branch_hint"] {
            if !obj.contains_key(key) {
                if let Some(value) = stored.get(key) {
                    obj.insert(key.to_string(), value.clone());
                }
            }
        }
        match stored.get("branch_suffix") {
            Some(suffix) => {
                obj.insert("branch_suffix".to_string(), suffix.clone());
            }
            None => {
                obj.remove("branch_suffix");
            }
        }
    }
    write_selector_tuple(&mut config, &chosen);
    let config_str = serde_json::to_string(&config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;
    let mut active = row.into_active_model();
    active.folder_id = Set(draft.folder_id);
    active.title = Set(draft.title.trim().to_string());
    active.config = Set(config_str);
    active.updated_at = Set(Utc::now());
    let updated = active.update(&txn).await?;
    // A bound task's next run may RESUME its session, which holds the work
    // order as it was when it last ran; the engine's retry prompt reads this
    // marker to hand the session the edited one.
    if bound && !work_order_unchanged {
        record_event(
            &txn,
            id,
            "user_action",
            "user",
            Some(serde_json::json!({ "action": "edit", "run_seq": updated.run_seq })),
        )
        .await?;
    }
    txn.commit().await?;
    Ok(to_info(updated))
}

/// Soft-delete, guarded on the status the caller validated.
///
/// The guard is not ceremony: three different arms can claim a `todo` task
/// (the user, the folder's auto-processor, a planned start coming due), and a
/// tombstone written over a generation that just started would strand it —
/// its worktree and its agent process would outlive the row that knows about
/// them, with nothing left to reap them. Returns `false` when the row moved on;
/// the caller must then re-read, settle whatever claimed it, and try again.
pub async fn soft_delete(
    conn: &DatabaseConnection,
    id: i32,
    expected: WorkTaskStatus,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::DeletedAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::Status.eq(expected))
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "user_action",
        "user",
        Some(serde_json::json!({ "action": "delete" })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

// ── state machine (all CAS; event in the same transaction) ─────────────────

/// Claim a task for a fresh execution generation: `from` → queued with
/// `run_seq + 1`, clearing stale failure fields. Returns the NEW run_seq, or
/// `None` if the CAS lost (wrong status / deleted).
pub async fn claim_for_run(
    conn: &DatabaseConnection,
    id: i32,
    from: WorkTaskStatus,
    actor: &str,
) -> Result<Option<i32>, DbError> {
    claim_inner(conn, id, from, actor, None, false, false, None).await
}

/// `claim_for_run` for a BULK start ("process all"), which must leave a planned
/// task alone.
///
/// The caller's list query already filters planned tasks out, but a list is a
/// snapshot: someone scheduling a task in the moment between the list and this
/// claim would have their plan silently overridden and an agent started at once.
/// So the exclusion rides the CAS too, and losing it simply means the task is
/// skipped — exactly as if it had carried a plan when the list was taken.
pub async fn claim_unplanned_for_run(
    conn: &DatabaseConnection,
    id: i32,
    from: WorkTaskStatus,
    actor: &str,
) -> Result<Option<i32>, DbError> {
    claim_inner(conn, id, from, actor, None, true, false, None).await
}

/// `claim_for_run` plus a `user_action` event written in the SAME transaction
/// as the CAS.
///
/// Both halves of that atomicity matter for an instruction the user attaches to
/// the claim (review feedback, a retry note):
/// - recorded before the CAS, a claim that LOSES leaves an orphan instruction
///   in the log for some later generation to pick up;
/// - recorded after the CAS commits, the task is already `queued` and a pump
///   running concurrently can claim and launch it before the instruction is
///   readable — the generation would then run without it.
pub async fn claim_for_run_with_action(
    conn: &DatabaseConnection,
    id: i32,
    from: WorkTaskStatus,
    actor: &str,
    action: Option<serde_json::Value>,
    allow_duplicate_source: bool,
) -> Result<Option<i32>, DbError> {
    claim_inner(conn, id, from, actor, action, false, allow_duplicate_source, None).await
}

/// What a claim from a row that read the task holds to (the personal
/// agent's activity, 6.5): the task as it read it, and whose it is.
#[derive(Debug, Clone, Copy)]
pub struct ClaimSeen {
    /// Its version as read: anything written since (set aside for later,
    /// run again, edited) and the claim misses.
    pub updated_at: chrono::DateTime<Utc>,
    /// The assistant's work it is of: `Some(d)`, that work's; `None`, the
    /// owner's own — no assistant's at all.
    pub dispatch_id: Option<i32>,
}

/// [`claim_for_run_with_action`] of the task as a row read it (`seen`).
pub async fn claim_for_run_seen(
    conn: &DatabaseConnection,
    id: i32,
    from: WorkTaskStatus,
    actor: &str,
    action: Option<serde_json::Value>,
    seen: ClaimSeen,
) -> Result<Option<i32>, DbError> {
    claim_inner(conn, id, from, actor, action, false, false, Some(seen)).await
}

/// The `user_action` event a claim wrote for ledger operation `op_id` (the
/// personal agent's, carried in the action's payload), with the generation
/// that claim started. The event commits in the claim's own transaction, so
/// finding it proves the claim happened — and not finding it, that it did
/// not: a task whose status or generation moved without it was moved by
/// someone else.
pub async fn user_action_by_op(
    conn: &DatabaseConnection,
    task_id: i32,
    op_id: &str,
) -> Result<Option<i32>, DbError> {
    let candidates = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(task_id))
        .filter(work_task_event::Column::Kind.eq("user_action"))
        .filter(work_task_event::Column::Payload.contains(op_id))
        .order_by_desc(work_task_event::Column::Id)
        .all(conn)
        .await?;
    Ok(candidates.into_iter().find_map(|e| {
        let payload: serde_json::Value = serde_json::from_str(e.payload.as_deref()?).ok()?;
        (payload.get("op_id").and_then(|v| v.as_str()) == Some(op_id)).then(|| {
            payload
                .get("run_seq")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or_default()
        })
    }))
}

/// How a guidance sent for the personal agent's ledger operation `op_id`
/// reached task `task_id` (`steered` / `new_turn`), from its `guide` entry on
/// the timeline (written once the guidance went out) — `None` without one.
pub async fn guide_by_op(
    conn: &DatabaseConnection,
    task_id: i32,
    op_id: &str,
) -> Result<Option<String>, DbError> {
    let candidates = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(task_id))
        .filter(work_task_event::Column::Kind.eq("guide"))
        .filter(work_task_event::Column::Payload.contains(op_id))
        .all(conn)
        .await?;
    Ok(candidates.into_iter().find_map(|e| {
        let p: serde_json::Value = serde_json::from_str(e.payload.as_deref()?).ok()?;
        (p.get("op_id").and_then(|v| v.as_str()) == Some(op_id)).then(|| {
            p.get("delivery")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        })
    }))
}

/// Shared body of every user-driven claim. `only_unplanned` narrows the CAS to
/// tasks without a planned start (see `claim_unplanned_for_run`); a targeted
/// start leaves it off, because pressing Start on one particular task IS the
/// instruction to override its plan. `allow_duplicate_source` waives the
/// resurrection guard (see [`resurrection_guard`]) for a claim the user
/// explicitly confirmed.
#[allow(clippy::too_many_arguments)]
async fn claim_inner(
    conn: &DatabaseConnection,
    id: i32,
    from: WorkTaskStatus,
    actor: &str,
    action: Option<serde_json::Value>,
    only_unplanned: bool,
    allow_duplicate_source: bool,
    seen: Option<ClaimSeen>,
) -> Result<Option<i32>, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Queued)),
        )
        .col_expr(
            work_task::Column::RunSeq,
            Expr::col(work_task::Column::RunSeq).add(1),
        )
        .col_expr(work_task::Column::FailureReason, Expr::value(None::<String>))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        // A fresh generation invalidates the previous run's self-reported
        // verdict (result_summary stays visible until the next settle).
        .col_expr(work_task::Column::Verdict, Expr::value(None::<String>))
        // …and the thread replies it drafted: a reply describes the run it
        // came from, and posting one written before a send-back would tell the
        // thread about work the next run may have undone.
        .col_expr(work_task::Column::WritebackDrafts, Expr::value(None::<String>))
        // A user-driven claim supersedes any auto-remerge intent and stale
        // preflight light, resurrects an archived terminal task, picks a
        // deferred one back up (this run IS the "later"), and consumes the
        // planned start (the task is starting now — there is no later start
        // left to plan, and a plan surviving into `canceled → todo` would fire
        // a run the user never asked for).
        .col_expr(
            work_task::Column::ScheduledAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        .col_expr(work_task::Column::Preflight, Expr::value(None::<String>))
        .col_expr(
            work_task::Column::ArchivedAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::FinishedAt, Expr::value(None::<chrono::DateTime<Utc>>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(from))
        .filter(work_task::Column::DeletedAt.is_null());
    if only_unplanned {
        update = update.filter(work_task::Column::ScheduledAt.is_null());
    }
    if let Some(seen) = seen {
        update = update.filter(work_task::Column::UpdatedAt.eq(seen.updated_at));
        update = match seen.dispatch_id {
            Some(d) => update.filter(work_task::Column::PersonalAgentDispatchId.eq(d)),
            None => update.filter(work_task::Column::PersonalAgentDispatchId.is_null()),
        };
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(None);
    }
    let claimed = work_task::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("work task {id}")))?;
    // Resurrection guard, inside the SAME transaction as the winning CAS: a
    // failed/canceled forge task must not come back to life while ANOTHER
    // active task already handles the same work item ("trigger a replacement,
    // then requeue the old card" would end with two live tasks on one issue).
    // The user can waive it explicitly per claim.
    if matches!(from, WorkTaskStatus::Failed | WorkTaskStatus::Canceled)
        && !allow_duplicate_source
    {
        if let Some(other) = other_active_for_task(&txn, id).await? {
            txn.rollback().await?;
            return Err(duplicate_active_source_error(&other));
        }
    }
    // The owner's press runs it again (6.5): its work is no turn's from
    // here — a stop of the turn that ran it before never takes the new run.
    // In the claim's own transaction: refused, nothing is written.
    if let Some(d) = seen.and_then(|s| s.dispatch_id) {
        use crate::db::entities::personal_agent_dispatch as dispatch;
        dispatch::Entity::update_many()
            .col_expr(
                dispatch::Column::SourceBatchId,
                Expr::value(Some(crate::personal_agent::ownership::NO_TURN)),
            )
            .filter(dispatch::Column::Id.eq(d))
            .exec(&txn)
            .await?;
    }
    let run_seq = claimed.run_seq;
    // The instruction lands before the status change, so a newest-first scan
    // that stops at the first user action never has to reason about ordering
    // within this transaction.
    if let Some(mut action) = action {
        if let serde_json::Value::Object(map) = &mut action {
            map.insert("run_seq".to_string(), serde_json::json!(run_seq));
        }
        record_event(&txn, id, "user_action", actor, Some(action)).await?;
    }
    status_changed_event(&txn, id, actor, Some(from), WorkTaskStatus::Queued, None).await?;
    txn.commit().await?;
    Ok(Some(run_seq))
}

/// Persist the board's new pending-column order: each id gets its index as its
/// `sort_order`. Scoped to the folder (an id from another folder simply
/// doesn't match the WHERE) — sort_order is a pure ordering field, so a task
/// that advanced mid-drag is harmless to renumber.
pub async fn reorder(
    conn: &DatabaseConnection,
    folder_id: i32,
    ordered_ids: &[i32],
) -> Result<(), DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    for (index, id) in ordered_ids.iter().enumerate() {
        work_task::Entity::update_many()
            .col_expr(work_task::Column::SortOrder, Expr::value(index as i32))
            .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
            .filter(work_task::Column::Id.eq(*id))
            .filter(work_task::Column::FolderId.eq(folder_id))
            .filter(work_task::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Scheduler arm of an auto_process folder: claim the head todo task (board
/// order) into the queue — todo → queued, `run_seq + 1` — but only while the
/// folder's concurrency budget has room. Unlike the launch pump's count, the
/// budget here INCLUDES queued tasks (manual or auto), so the auto arm never
/// piles up a queue beyond `max_concurrent`; the rest stay visible in todo.
///
/// Tasks with a planned start are invisible here — that plan IS their schedule,
/// and `claim_due_scheduled` owns it. The filter sits on the CAS as well as on
/// the head lookup, so a plan set between the two still wins (the retry loop
/// then simply picks the next head).
///
/// The CAS UPDATE is the transaction's first statement (write lock up front);
/// the budget is then re-checked INSIDE the same transaction and the claim is
/// rolled back when over — that in-transaction recheck is what makes the
/// reservation safe against concurrent manual starts. `max_concurrent <= 0`
/// means unlimited. Returns the claimed task id, or `None` when the folder has
/// no todo task or the budget is spent.
pub async fn auto_claim_next(
    conn: &DatabaseConnection,
    folder_id: i32,
    max_concurrent: i32,
) -> Result<Option<i32>, DbError> {
    loop {
        // Head lookup runs outside the transaction so the write stays first;
        // the CAS below re-checks the status and simply retries on a miss.
        let head = work_task::Entity::find()
            .filter(work_task::Column::DeletedAt.is_null())
            .filter(work_task::Column::FolderId.eq(folder_id))
            .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
            .filter(work_task::Column::ScheduledAt.is_null())
            .inner_join(folder::Entity)
            .filter(folder::Column::DeletedAt.is_null())
            .order_by_asc(work_task::Column::SortOrder)
            .order_by_asc(work_task::Column::Id)
            .one(conn)
            .await?;
        let Some(head) = head else {
            return Ok(None);
        };

        let now = Utc::now();
        let txn = conn.begin().await?;
        let res = work_task::Entity::update_many()
            .col_expr(
                work_task::Column::Status,
                Expr::value(status_str(WorkTaskStatus::Queued)),
            )
            .col_expr(
                work_task::Column::RunSeq,
                Expr::col(work_task::Column::RunSeq).add(1),
            )
            .col_expr(work_task::Column::FailureReason, Expr::value(None::<String>))
            .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
            // Every claim invalidates the previous run's self-report — the
            // settle path reads `verdict` as "this generation's", so a value
            // carried in from an older run (review → cancel → requeue → todo)
            // would decide an outcome it knows nothing about.
            .col_expr(work_task::Column::Verdict, Expr::value(None::<String>))
            .col_expr(work_task::Column::WritebackDrafts, Expr::value(None::<String>))
            .col_expr(work_task::Column::FinishedAt, Expr::value(None::<chrono::DateTime<Utc>>))
            .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
            .filter(work_task::Column::Id.eq(head.id))
            .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
            .filter(work_task::Column::ScheduledAt.is_null())
            .filter(work_task::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
        if res.rows_affected != 1 {
            // Someone moved the head (manual start, edit, delete, a plan) —
            // retry with the fresh head.
            txn.rollback().await?;
            continue;
        }
        if max_concurrent > 0 {
            let active = slots_taken(
                &txn,
                folder_id,
                [
                    WorkTaskStatus::Queued,
                    WorkTaskStatus::Preparing,
                    WorkTaskStatus::Running,
                    WorkTaskStatus::AwaitingInput,
                    WorkTaskStatus::Merging,
                ],
            )
            .await?;
            if active > max_concurrent as u64 {
                txn.rollback().await?;
                return Ok(None);
            }
        }
        status_changed_event(
            &txn,
            head.id,
            "engine",
            Some(WorkTaskStatus::Todo),
            WorkTaskStatus::Queued,
            Some(serde_json::json!({ "auto": true })),
        )
        .await?;
        txn.commit().await?;
        return Ok(Some(head.id));
    }
}

/// Plan (or, with `at = None`, un-plan) the start of a to-do task.
///
/// Only `todo` accepts a plan: every other status either has a run of its own
/// already or is terminal, and `scheduled_at` is read nowhere else. Returns
/// `false` when the CAS loses (wrong status / deleted), which the command layer
/// turns into a readable refusal.
pub async fn set_schedule(
    conn: &DatabaseConnection,
    id: i32,
    at: Option<chrono::DateTime<Utc>>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::ScheduledAt, Expr::value(at))
        // The user's plan from here on, not a wait (`postpone_start`).
        .col_expr(work_task::Column::FailureReason, Expr::value(None::<String>))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    let payload = match at {
        Some(at) => serde_json::json!({ "action": "schedule", "scheduled_at": at }),
        None => serde_json::json!({ "action": "unschedule" }),
    };
    record_event(&txn, id, "user_action", "user", Some(payload)).await?;
    txn.commit().await?;
    Ok(true)
}

/// Claim every to-do task whose planned start has arrived: todo → queued,
/// `run_seq + 1`, plan consumed — the same transition the user's own start
/// button performs. Returns the claimed `(task_id, folder_id)` pairs so the
/// caller can nudge each folder's pump.
///
/// Deliberately NOT budget-aware, unlike `auto_claim_next`: a planned start is
/// as explicit as pressing Start, so a busy folder must park the task in the
/// queue (where the pump drains it as slots free) instead of dropping the plan
/// on the floor. Clearing `scheduled_at` inside the CAS is what makes a plan
/// fire exactly once — a second sweep, in this process or after a restart,
/// no longer matches the row.
pub async fn claim_due_scheduled(
    conn: &DatabaseConnection,
    now: chrono::DateTime<Utc>,
) -> Result<Vec<(i32, i32)>, DbError> {
    // Live folders only: a task of a removed folder is unschedulable, exactly
    // as it is for the pump and the auto arm.
    let due = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
        .filter(work_task::Column::ScheduledAt.is_not_null())
        .filter(work_task::Column::ScheduledAt.lte(now))
        .inner_join(folder::Entity)
        .filter(folder::Column::DeletedAt.is_null())
        .order_by_asc(work_task::Column::ScheduledAt)
        .order_by_asc(work_task::Column::SortOrder)
        .order_by_asc(work_task::Column::Id)
        .all(conn)
        .await?;

    let mut claimed = Vec::new();
    for row in due {
        let txn = conn.begin().await?;
        let res = work_task::Entity::update_many()
            .col_expr(
                work_task::Column::Status,
                Expr::value(status_str(WorkTaskStatus::Queued)),
            )
            .col_expr(
                work_task::Column::RunSeq,
                Expr::col(work_task::Column::RunSeq).add(1),
            )
            .col_expr(
                work_task::Column::ScheduledAt,
                Expr::value(None::<chrono::DateTime<Utc>>),
            )
            .col_expr(work_task::Column::FailureReason, Expr::value(None::<String>))
            .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
            // Same reason as every other claim: the settle path treats a
            // present `verdict` as this generation's self-report.
            .col_expr(work_task::Column::Verdict, Expr::value(None::<String>))
            .col_expr(work_task::Column::WritebackDrafts, Expr::value(None::<String>))
            .col_expr(
                work_task::Column::FinishedAt,
                Expr::value(None::<chrono::DateTime<Utc>>),
            )
            .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(work_task::Column::Id.eq(row.id))
            .filter(work_task::Column::Status.eq(WorkTaskStatus::Todo))
            .filter(work_task::Column::ScheduledAt.is_not_null())
            .filter(work_task::Column::ScheduledAt.lte(now))
            .filter(work_task::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
        if res.rows_affected != 1 {
            // Started by hand, re-planned, or deleted since the scan.
            txn.rollback().await?;
            continue;
        }
        status_changed_event(
            &txn,
            row.id,
            "engine",
            Some(WorkTaskStatus::Todo),
            WorkTaskStatus::Queued,
            Some(serde_json::json!({ "scheduled": true })),
        )
        .await?;
        txn.commit().await?;
        claimed.push((row.id, row.folder_id));
    }
    Ok(claimed)
}

/// canceled → todo ("requeue"): back to the board, worktree (if any) reused at
/// the next start, optionally carrying the note the user attached to the
/// requeue.
///
/// `continue_session` decides what the next start does with the SESSION, since
/// `launch_mode_for` reads nothing but the conversation link:
/// - `true` keeps the link, so the next start resumes the canceled run's
///   session (`Retry`) with the note on top — a cancel to add something the
///   run had not been told yet;
/// - `false` drops it, so the next start runs the task from the top in a new
///   session — a cancel because the run went the wrong way.
///
/// A kept link carries the canceled run's `cancelled` conversation status into
/// the next generation; `mark_running` resets it, so the reconcile sweep never
/// reads that leftover as the new run's verdict.
///
/// The note is written in the SAME transaction as the CAS: the moment this
/// commits the task is schedulable, and an `auto_process` folder's pump can
/// claim and launch it — a note written afterwards would lose that race.
pub async fn requeue_canceled(
    conn: &DatabaseConnection,
    id: i32,
    note: Option<&str>,
    blocks: &[serde_json::Value],
    allow_duplicate_source: bool,
    continue_session: bool,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    // Claim first (write-first), then — when the requeue drops the
    // conversation — freeze it, so reopening it never applies the
    // new-conversation default (codeg#1179). A kept conversation is still the
    // task's own and needs no freezing.
    let claimed = work_task::Entity::update_many()
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Canceled))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if claimed.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    if !continue_session {
        if let Some(task) = work_task::Entity::find_by_id(id).one(&txn).await? {
            freeze_outgoing_task_conversation(&txn, &task, None).await?;
        }
    }
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Todo)),
        )
        .col_expr(work_task::Column::FailureReason, Expr::value(None::<String>))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        .col_expr(
            work_task::Column::ArchivedAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::FinishedAt, Expr::value(None::<chrono::DateTime<Utc>>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now));
    if !continue_session {
        // Starting over: drop the link to the run the user just canceled.
        // `launch_mode_for` reads exactly this column to decide `Retry` vs
        // `Fresh`. The worktree is still reused; the old conversation still
        // exists in its folder.
        update = update.col_expr(work_task::Column::ConversationId, Expr::value(None::<i32>));
    }
    let res = update
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Canceled))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    // Same resurrection guard as `claim_inner` — canceled → todo is the other
    // road back into the active set.
    if !allow_duplicate_source {
        if let Some(other) = other_active_for_task(&txn, id).await? {
            txn.rollback().await?;
            return Err(duplicate_active_source_error(&other));
        }
    }
    // An attachment is an instruction on its own: a screenshot with no sentence
    // still has to reach the next run, so the action is recorded whenever
    // EITHER part is present.
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some() || !blocks.is_empty() {
        record_event(
            &txn,
            id,
            "user_action",
            "user",
            Some(serde_json::json!({
                "action": "requeue",
                "note": note.unwrap_or_default(),
                "blocks": blocks,
            })),
        )
        .await?;
    }
    status_changed_event(
        &txn,
        id,
        "user",
        Some(WorkTaskStatus::Canceled),
        WorkTaskStatus::Todo,
        None,
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Record the minted worktree + branch/base coordinates (no status change).
pub async fn attach_worktree(
    conn: &DatabaseConnection,
    id: i32,
    worktree_folder_id: i32,
    base_branch: &str,
    base_sha: &str,
    work_branch: &str,
) -> Result<(), DbError> {
    work_task::Entity::update_many()
        .col_expr(
            work_task::Column::WorktreeFolderId,
            Expr::value(Some(worktree_folder_id)),
        )
        .col_expr(
            work_task::Column::BaseBranch,
            Expr::value(Some(base_branch.to_string())),
        )
        .col_expr(
            work_task::Column::BaseSha,
            Expr::value(Some(base_sha.to_string())),
        )
        .col_expr(
            work_task::Column::WorkBranch,
            Expr::value(Some(work_branch.to_string())),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

/// queued → todo, planned for `at`: every connection the task may use is used
/// up until then, as `why` says. `claim_due_scheduled` starts it again, after
/// a restart too, and the user can start, re-plan or un-plan it like any
/// planned task. `false` when a cancel or a newer generation got there first.
pub async fn postpone_start(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    at: chrono::DateTime<Utc>,
    why: &str,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Todo)),
        )
        .col_expr(work_task::Column::ScheduledAt, Expr::value(at))
        .col_expr(
            work_task::Column::FailureReason,
            Expr::value(WAITS_FOR_LIMIT),
        )
        .col_expr(work_task::Column::LastError, Expr::value(why))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Queued))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Queued),
        WorkTaskStatus::Todo,
        Some(serde_json::json!({ "waits_until": at, "error": why })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// A running generation goes on in its conversation on another connection: the
/// one it had is gone. `false` when it is over.
pub async fn go_on_live(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    conversation_id: i32,
    connection_id: &str,
) -> Result<bool, DbError> {
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Running)),
        )
        .col_expr(work_task::Column::ConnectionId, Expr::value(connection_id))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(
            work_task::Column::Status
                .is_in([WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput]),
        )
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::ConversationId.eq(conversation_id))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// queued → preparing for the given generation: the task leaves the queue and
/// starts its setup (worktree, init command, agent spawn). Does NOT bump
/// `run_seq` — it is the same generation, just past the wait for a slot.
/// Losing the CAS means a concurrent cancel/claim moved the task on.
pub async fn begin_setup(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Preparing)),
        )
        // The previous generation's connection died with it, and this one has
        // not spawned yet — a column still naming the dead one is what makes a
        // `preparing` row unreadable to anything that streams from it (see
        // `mark_preparing_live`, which publishes the live id as soon as there
        // is one). `begin_merge` clears it for the same reason.
        .col_expr(work_task::Column::ConnectionId, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Queued))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Queued),
        WorkTaskStatus::Preparing,
        None,
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// preparing → queued: the reconcile sweep's escape hatch for a setup that no
/// process owns any more (its launch task died without failing the row). Back
/// in the queue, the pump simply relaunches it — the same self-healing a stuck
/// `queued` row gets today.
pub async fn abandon_setup(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Queued)),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Preparing))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Preparing),
        WorkTaskStatus::Queued,
        None,
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Record the live connection/conversation of a generation that is still
/// SETTING UP — the status stays `preparing`, only the coordinates move.
///
/// The counterpart of [`mark_merging_live`] for every non-merge round, and it
/// exists for the same reason: between the agent spawn and the round's own
/// prompt a launch can spend minutes on the pre-prompt context compaction, and
/// for all of that time the agent is really working in a session no surface can
/// find. Publishing the pair here is what lets the board's session viewer
/// attach to (and stream) that turn instead of showing the previous round's
/// finished transcript.
///
/// Deliberately not a status change: `running` is the round's own turn, and
/// the settle paths key off it. CAS'd on (preparing, run_seq) so a cancel or a
/// newer generation that landed in between wins — a `false` return tells the
/// launch to unwind rather than compact a session nobody is waiting on.
pub async fn mark_preparing_live(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    conversation_id: i32,
    connection_id: &str,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    if !claim_binding(&txn, id, run_seq, WorkTaskStatus::Preparing, conversation_id).await? {
        txn.rollback().await?;
        return Ok(false);
    }
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::ConversationId,
            Expr::value(Some(conversation_id)),
        )
        .col_expr(
            work_task::Column::ConnectionId,
            Expr::value(Some(connection_id.to_string())),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Preparing))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(res.rows_affected == 1)
}

/// The first statement of a binding CAS (`mark_preparing_live` /
/// `mark_running` / `mark_merging_live`): a write that claims the row for
/// this generation (write-first, see `persist_fork_outcome`), then — when the
/// binding is about to REPLACE the task's conversation — freeze the outgoing
/// one's selection in the same transaction. Returns `false` when the
/// generation lost.
async fn claim_binding<C: ConnectionTrait>(
    txn: &C,
    id: i32,
    run_seq: i32,
    status: WorkTaskStatus,
    new_conversation_id: i32,
) -> Result<bool, DbError> {
    let claimed = work_task::Entity::update_many()
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(status))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(txn)
        .await?;
    if claimed.rows_affected != 1 {
        return Ok(false);
    }
    if let Some(task) = work_task::Entity::find_by_id(id).one(txn).await? {
        freeze_outgoing_task_conversation(txn, &task, Some(new_conversation_id)).await?;
    }
    Ok(true)
}

/// A task's conversation is being replaced (resume fallback, legacy agent
/// mismatch) or dropped (`requeue_canceled`, `new_conversation_id: None`):
/// give the outgoing conversation a selection of its own if it has
/// none, so reopening it never applies the new-conversation default — the
/// task's tuple when it names that conversation's agent, else an empty one
/// (replay nothing; the agent's restored selection is kept at its next bind).
pub async fn freeze_outgoing_task_conversation<C: ConnectionTrait>(
    txn: &C,
    task: &work_task::Model,
    new_conversation_id: Option<i32>,
) -> Result<(), DbError> {
    let Some(old) = task
        .conversation_id
        .filter(|old| Some(*old) != new_conversation_id)
    else {
        return Ok(());
    };
    let Some(conv) = crate::db::entities::conversation::Entity::find_by_id(old)
        .one(txn)
        .await?
    else {
        return Ok(());
    };
    if conv.selector_state.is_some() {
        return Ok(());
    }
    let cfg: WorkTaskConfig = serde_json::from_str(&task.config).unwrap_or_default();
    let (agent, mode_id, config_values) = resolve_agent_config(txn, task.folder_id, &cfg).await?;
    let selection = if agent.as_deref().map(agent_pick_kind) == Some(conv.agent_type.as_str()) {
        crate::models::ConversationSelection {
            picked_mode: mode_id.clone(),
            mode_id,
            composer_mode_id: None,
            config_values,
        }
    } else {
        crate::models::ConversationSelection::default()
    };
    crate::db::service::conversation_service::set_selector_state_if_absent(txn, old, &selection)
        .await?;
    Ok(())
}

/// preparing → running for the given generation; binds conversation +
/// connection.
pub async fn mark_running(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    conversation_id: i32,
    connection_id: &str,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    if !claim_binding(&txn, id, run_seq, WorkTaskStatus::Preparing, conversation_id).await? {
        txn.rollback().await?;
        return Ok(false);
    }
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Running)),
        )
        .col_expr(
            work_task::Column::ConversationId,
            Expr::value(Some(conversation_id)),
        )
        .col_expr(
            work_task::Column::ConnectionId,
            Expr::value(Some(connection_id.to_string())),
        )
        .col_expr(work_task::Column::StartedAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Preparing))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    // The run's conversation is live from this commit on. A resumed one
    // (retry, follow-up, a requeue that kept its session) still carries the
    // status its previous turn ended with until this round's prompt send
    // flips it, and the reconcile sweep reads that status as THIS
    // generation's verdict when the connection dies in between — a leftover
    // `cancelled` would cancel the new run, a leftover `pending_review` would
    // send it to review. Same transaction, so the sweep can never see the
    // `running` row beside the old status.
    crate::db::entities::conversation::Entity::update_many()
        .col_expr(
            crate::db::entities::conversation::Column::Status,
            Expr::value(crate::db::entities::conversation::ConversationStatus::InProgress),
        )
        .col_expr(
            crate::db::entities::conversation::Column::TurnFailed,
            Expr::value(false),
        )
        // Running since now: a runtime starting beside this one settles the
        // rows older than itself (`conversation_service::cancel_left_running`).
        .col_expr(
            crate::db::entities::conversation::Column::UpdatedAt,
            Expr::value(now),
        )
        .filter(crate::db::entities::conversation::Column::Id.eq(conversation_id))
        .exec(&txn)
        .await?;
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Preparing),
        WorkTaskStatus::Running,
        None,
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Record the live connection/conversation of a MERGE generation. The status
/// stays `merging` for the whole agent turn; the CAS (merging + run_seq) makes
/// a concurrent settle or recovery win cleanly.
pub async fn mark_merging_live(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    conversation_id: i32,
    connection_id: &str,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    if !claim_binding(&txn, id, run_seq, WorkTaskStatus::Merging, conversation_id).await? {
        txn.rollback().await?;
        return Ok(false);
    }
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::ConversationId,
            Expr::value(Some(conversation_id)),
        )
        .col_expr(
            work_task::Column::ConnectionId,
            Expr::value(Some(connection_id.to_string())),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Merging))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(res.rows_affected == 1)
}

/// `from` (any of) → failed with a reason. `run_seq: Some(n)` guards
/// engine-driven failures against stale generations; `None` is used by the
/// boot/reconcile sweeps that own the whole DB.
/// Point task `id` back at `previous` while it still names `discarded` — the
/// fresh row a launch made for a prompt an extension then refused, discarded
/// since — so the task does not link a deleted conversation. `previous` is
/// what the task named before that launch (an earlier run's conversation, or
/// none). Returns whether it did.
pub async fn restore_conversation(
    conn: &DatabaseConnection,
    id: i32,
    discarded: i32,
    previous: Option<i32>,
) -> Result<bool, DbError> {
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::ConversationId, Expr::value(previous))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::ConversationId.eq(discarded))
        .exec(conn)
        .await?;
    Ok(res.rows_affected > 0)
}

pub async fn fail(
    conn: &DatabaseConnection,
    id: i32,
    from: &[WorkTaskStatus],
    run_seq: Option<i32>,
    reason: &str,
    error: Option<String>,
) -> Result<bool, DbError> {
    fail_inner(conn, id, from, run_seq, None, reason, error).await
}

/// [`fail`] the running generation on what `connection_id` told, only while
/// the task is that connection's: a run that stopped may go on on another
/// ([`go_on_live`]) before the one it had is heard to end.
pub async fn fail_told_by(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    connection_id: Option<&str>,
    reason: &str,
    error: Option<String>,
) -> Result<bool, DbError> {
    let from = [WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput];
    fail_inner(conn, id, &from, Some(run_seq), connection_id, reason, error).await
}

async fn fail_inner(
    conn: &DatabaseConnection,
    id: i32,
    from: &[WorkTaskStatus],
    run_seq: Option<i32>,
    connection_id: Option<&str>,
    reason: &str,
    error: Option<String>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Failed)),
        )
        .col_expr(
            work_task::Column::FailureReason,
            Expr::value(Some(reason.to_string())),
        )
        .col_expr(work_task::Column::LastError, Expr::value(error.clone()))
        .col_expr(work_task::Column::ConnectionId, Expr::value(None::<String>))
        // Any failure abandons a pending auto-remerge — the user restarts the
        // cycle explicitly.
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        // A fresh failure is news, never a leftover of an earlier "handle
        // later": it lands in "needs you". (Every claim already cleared the
        // flag; this keeps the rule local to the status it is about.)
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::SettledAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.is_in(from.iter().copied()))
        .filter(work_task::Column::DeletedAt.is_null());
    if let Some(seq) = run_seq {
        update = update.filter(work_task::Column::RunSeq.eq(seq));
    }
    if let Some(connection_id) = connection_id {
        update = update.filter(work_task::Column::ConnectionId.eq(connection_id));
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(
        &txn,
        id,
        "engine",
        None,
        WorkTaskStatus::Failed,
        Some(serde_json::json!({ "reason": reason, "error": error })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Cancel the active generation when its agent reports a cancelled turn.
///
/// Unlike [`cancel`], this is an engine-owned transition: a delayed event must
/// not overwrite a generation that has already settled for review (or a newer
/// generation of the same task).
pub async fn cancel_running_generation(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
) -> Result<bool, DbError> {
    cancel_inner(
        conn,
        id,
        &[WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput],
        Some(run_seq),
        "engine",
        None,
    )
    .await
}

/// [`cancel_inner`] inside `txn`: `Ok(Some(run_seq))`, the run it ended
/// (a cancel leaves `run_seq` as it is), when the conditional write took;
/// `Ok(None)` only when it did not. Writing the task or its event failing
/// is an error, never `None`. `updated_at`, when given, is another
/// condition: a task moved since it was read (put back to do) is not
/// canceled. The event records the run and, a personal agent's stop,
/// `pa_stop`.
#[allow(clippy::too_many_arguments)]
pub async fn cancel_in<C: ConnectionTrait>(
    txn: &C,
    id: i32,
    expected: &[WorkTaskStatus],
    run_seq: Option<i32>,
    updated_at: Option<chrono::DateTime<Utc>>,
    actor: &str,
    reason: Option<&str>,
    pa_stop: Option<PaStop>,
) -> Result<Option<i32>, DbError> {
    let now = Utc::now();
    let mut update = cancel_update(id, expected, now);
    if let Some(run_seq) = run_seq {
        update = update.filter(work_task::Column::RunSeq.eq(run_seq));
    }
    if let Some(at) = updated_at {
        update = update.filter(work_task::Column::UpdatedAt.eq(at));
    }
    if update.exec(txn).await?.rows_affected != 1 {
        return Ok(None);
    }
    let run = work_task::Entity::find_by_id(id)
        .one(txn)
        .await?
        .map(|t| t.run_seq)
        .ok_or_else(|| DbError::NotFound(format!("task #{id}, inside its own cancel")))?;
    let mut extra = serde_json::json!({ "run_seq": run });
    if let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        extra["reason"] = r.into();
    }
    if let Some(p) = pa_stop {
        extra["pa_stop"] = serde_json::json!({ "dispatch_id": p.dispatch_id, "by": p.by });
    }
    status_changed_event(txn, id, actor, None, WorkTaskStatus::Canceled, Some(extra)).await?;
    Ok(Some(run))
}

/// The write of a cancel: the columns a cancel clears, on a live row in
/// one of `expected`.
fn cancel_update(
    id: i32,
    expected: &[WorkTaskStatus],
    now: chrono::DateTime<Utc>,
) -> sea_orm::UpdateMany<work_task::Entity> {
    work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Canceled)),
        )
        .col_expr(work_task::Column::ConnectionId, Expr::value(None::<String>))
        // A cancel mid-repair abandons the auto-remerge; a later requeue must
        // not re-fire a stale merge.
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        // Same reasoning for a planned start: stopping a task drops its plan,
        // so a requeue days later cannot resurrect a time nobody remembers
        // setting and launch an agent unattended. (A running row carries no
        // plan — every claim consumes it — so this only bites the user path,
        // but the clear belongs to "canceled", not to one caller.)
        .col_expr(
            work_task::Column::ScheduledAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        // Stopping a task the user had put aside settles the question it was
        // put aside for; a later requeue starts from "canceled", not from a
        // "handle later" nobody can see any more.
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::FinishedAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.is_in(expected.iter().copied()))
        .filter(work_task::Column::DeletedAt.is_null())
}

/// running/awaiting_input → review for the given generation. Captures the
/// agent's summary and the diff-stat snapshot; also writes a `diff_stat` event
/// when stats are present.
/// Record the agent's self-reported verdict (`task_complete` MCP tool) on the
/// current generation while it is still executing. `result_summary` is written
/// unconditionally (NULL when the report carried none), so a present verdict
/// always means the summary column reflects THIS generation's report — the
/// settle path relies on that to prefer it over the captured assistant text.
/// Same-transaction `agent_verdict` event.
pub async fn set_verdict(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    verdict: &str,
    summary: Option<&str>,
) -> Result<bool, DbError> {
    set_verdict_with_drafts(conn, id, run_seq, verdict, summary, None).await
}

/// [`set_verdict`], also recording the thread replies the agent drafted
/// (`writeback_drafts`, already sanitized and serialized by the caller) in the
/// same CAS. `None` leaves whatever an earlier report of this run recorded:
/// a second `task_complete` without replies must not wipe the first one's.
pub async fn set_verdict_with_drafts(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    verdict: &str,
    summary: Option<&str>,
    writeback_drafts: Option<&str>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many();
    if let Some(drafts) = writeback_drafts {
        update = update.col_expr(
            work_task::Column::WritebackDrafts,
            Expr::value(Some(drafts.to_string())),
        );
    }
    let res = update
        .col_expr(
            work_task::Column::Verdict,
            Expr::value(Some(verdict.to_string())),
        )
        .col_expr(
            work_task::Column::ResultSummary,
            Expr::value(summary.map(str::to_string)),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(
            work_task::Column::Status
                .is_in([WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput]),
        )
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "agent_verdict",
        "agent",
        Some(serde_json::json!({ "verdict": verdict, "summary": summary })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Set aside generation `run_seq`'s self-reported verdict while it still
/// runs — the agent's `task_complete` came before guidance the user sent it,
/// and the turn that guidance starts is what the run now ends on. Its own
/// report, if it makes one, is recorded fresh; without one the run settles
/// from its last answer like any other. `result_summary` is left as it is:
/// the settle only reads it beside a verdict. `Ok(false)` = not this
/// generation's, or it is not executing any more.
pub async fn clear_verdict(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
) -> Result<bool, DbError> {
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Verdict,
            Expr::value(Option::<String>::None),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(
            work_task::Column::Status
                .is_in([WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput]),
        )
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// Record a note for the next run of a task waiting to run again (to do, or
/// queued): a `user_action` of action `note`, which the next launch replays
/// after the note the task was re-queued or retried with (`instruction_scan`).
/// Claimed write-first on the status, so a launch that has started — whose
/// claim moves the row to `preparing` — is never handed a note after its
/// prompt was composed. A task queued by a follow-up is refused too: that
/// launch sends the follow-up's own captured words and replays nothing.
/// `Ok(false)` = not waiting to run any more (or not in a way a note reaches).
pub async fn add_run_note(
    conn: &DatabaseConnection,
    id: i32,
    note: &str,
    blocks: &[serde_json::Value],
) -> Result<bool, DbError> {
    add_run_note_with_op(conn, id, note, blocks, None).await
}

/// [`add_run_note`] for the personal agent's ledger operation `op_id`, which
/// rides in the note's `user_action` — found by [`user_action_by_op`], it
/// proves the note was taken.
pub async fn add_run_note_with_op(
    conn: &DatabaseConnection,
    id: i32,
    note: &str,
    blocks: &[serde_json::Value],
    op_id: Option<&str>,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let claimed = work_task::Entity::update_many()
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.is_in([WorkTaskStatus::Todo, WorkTaskStatus::Queued]))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if claimed.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    // How the row got to where it waits: the claim that queued a follow-up
    // records its move from review in the same transaction.
    let arrived_from_review = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(id))
        .filter(work_task_event::Column::Kind.eq("status_changed"))
        .order_by_desc(work_task_event::Column::Id)
        .one(&txn)
        .await?
        .and_then(|event| event.payload)
        .and_then(|payload| serde_json::from_str::<serde_json::Value>(&payload).ok())
        .is_some_and(|payload| payload.get("from").and_then(|v| v.as_str()) == Some("review"));
    if arrived_from_review {
        txn.rollback().await?;
        return Ok(false);
    }
    let mut action = serde_json::json!({
        "action": "note",
        "note": note,
        "blocks": blocks,
    });
    if let Some(op_id) = op_id {
        action["op_id"] = serde_json::json!(op_id);
    }
    record_event(&txn, id, "user_action", "user", Some(action)).await?;
    txn.commit().await?;
    Ok(true)
}

/// The user's answer about the thread comment, given while accepting a
/// forge-sourced task: whether it is posted (`source_meta.writeback`, the
/// trigger dialog's switch, overwritten) and the reply text to post with it
/// (`writeback_drafts`, replaced — `None` clears it).
///
/// Only while the task sits in review in generation `expect_run_seq` — the
/// one whose reply the user was shown — and bound to the snapshot this read:
/// the CAS covers status, `run_seq` AND the `source_meta` text, so neither a
/// run claimed in between nor a delivery that pinned its closing list into the
/// snapshot meanwhile can be overwritten with a stale copy, and a dialog left
/// open across a send-back cannot sign off on a reply it never showed.
/// `Ok(false)` = the task moved on (or is not forge-sourced); nothing was
/// written.
pub async fn set_writeback(
    conn: &DatabaseConnection,
    id: i32,
    expect_run_seq: i32,
    writeback: bool,
    drafts: Option<&str>,
) -> Result<bool, DbError> {
    let task = get_model(conn, id).await?;
    if task.status != WorkTaskStatus::Review
        || task.run_seq != expect_run_seq
        || task.source_kind.is_none()
    {
        return Ok(false);
    }
    let Some(old_meta) = task.source_meta.clone() else {
        return Ok(false);
    };
    // Edited as a JSON object rather than through `ForgeSourceMeta`, so keys a
    // newer build wrote survive the round trip.
    let mut meta: serde_json::Value = serde_json::from_str(&old_meta)
        .map_err(|e| DbError::Validation(format!("unreadable source snapshot: {e}")))?;
    let Some(object) = meta.as_object_mut() else {
        return Err(DbError::Validation("unreadable source snapshot".to_string()));
    };
    object.insert("writeback".to_string(), serde_json::Value::Bool(writeback));
    let new_meta = serde_json::to_string(&meta)
        .map_err(|e| DbError::Validation(format!("source snapshot not serializable: {e}")))?;
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::SourceMeta, Expr::value(Some(new_meta)))
        .col_expr(
            work_task::Column::WritebackDrafts,
            Expr::value(drafts.map(str::to_string)),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(task.run_seq))
        .filter(work_task::Column::SourceMeta.eq(old_meta))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// Re-write the diff counters of a task that is ALREADY in review because its
/// worktree's content may have changed since they were measured — a turn sent
/// to its session from outside the engine, a commit the user made by hand.
/// No status change and no timeline entry — the `diff_stat` event records what
/// the settle measured and stays as it was. Bound to the generation whose
/// counters these are (review, `run_seq`, not deleted): a task that started
/// another round between the read and this write must not be stamped with
/// numbers taken from the previous one.
///
/// `invalidate_preflight` clears the acceptance light in the same update: a
/// light measured on the old content says nothing about the new one, and a
/// green one left in place would let the auto-merge sweep land work no
/// preflight ever ran on. The caller re-runs the preflight afterwards.
pub async fn refresh_review_content(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    stats: (i32, i32, i32),
    invalidate_preflight: bool,
) -> Result<bool, DbError> {
    let mut update = work_task::Entity::update_many()
        .col_expr(work_task::Column::FilesChanged, Expr::value(Some(stats.0)))
        .col_expr(work_task::Column::Additions, Expr::value(Some(stats.1)))
        .col_expr(work_task::Column::Deletions, Expr::value(Some(stats.2)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()));
    if invalidate_preflight {
        update = update.col_expr(work_task::Column::Preflight, Expr::value(None::<String>));
    }
    let res = update
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// Tasks in review that a session's turn could have touched: the one whose
/// session it is (`conversation_id`), and any whose worktree the session runs
/// in (`folder_id` — another conversation opened inside the task's worktree).
/// Either id may be absent; with both absent nothing matches.
pub async fn list_review_tasks_for_session(
    conn: &DatabaseConnection,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
) -> Result<Vec<work_task::Model>, DbError> {
    if conversation_id.is_none() && folder_id.is_none() {
        return Ok(Vec::new());
    }
    let mut any = Condition::any();
    if let Some(conv) = conversation_id {
        any = any.add(work_task::Column::ConversationId.eq(conv));
    }
    if let Some(folder) = folder_id {
        any = any.add(work_task::Column::WorktreeFolderId.eq(folder));
    }
    Ok(work_task::Entity::find()
        .filter(any)
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::DeletedAt.is_null())
        .order_by_asc(work_task::Column::Id)
        .all(conn)
        .await?)
}

/// What a push-back learned as its push landed: the counters it measured (what
/// the push added to the pull request) and the source snapshot naming the head
/// it went onto. Written while the delivery is still in flight, bound to that
/// delivery (`merging`, its `run_seq`). See `TaskEngine::push_back_to_pull`.
pub async fn record_push_back(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    stats: (i32, i32, i32),
    source_meta_json: &str,
) -> Result<bool, DbError> {
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::FilesChanged, Expr::value(Some(stats.0)))
        .col_expr(work_task::Column::Additions, Expr::value(Some(stats.1)))
        .col_expr(work_task::Column::Deletions, Expr::value(Some(stats.2)))
        .col_expr(
            work_task::Column::SourceMeta,
            Expr::value(Some(source_meta_json.to_string())),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Merging))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

pub async fn settle_review(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    result_summary: Option<String>,
    stats: Option<(i32, i32, i32)>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Review)),
        )
        .col_expr(
            work_task::Column::ResultSummary,
            Expr::value(result_summary.clone()),
        )
        .col_expr(
            work_task::Column::FilesChanged,
            Expr::value(stats.map(|s| s.0)),
        )
        .col_expr(work_task::Column::Additions, Expr::value(stats.map(|s| s.1)))
        .col_expr(work_task::Column::Deletions, Expr::value(stats.map(|s| s.2)))
        .col_expr(work_task::Column::ConnectionId, Expr::value(None::<String>))
        // A fresh review starts with a fresh light; the preflight runner
        // rewrites it right after when one is configured.
        .col_expr(work_task::Column::Preflight, Expr::value(None::<String>))
        // ...and in "needs you", whatever an earlier generation's review was
        // put aside as (every claim already cleared that; see `fail`).
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::SettledAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(
            work_task::Column::Status
                .is_in([WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput]),
        )
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(&txn, id, "engine", None, WorkTaskStatus::Review, None).await?;
    if let Some((files, adds, dels)) = stats {
        record_event(
            &txn,
            id,
            "diff_stat",
            "engine",
            Some(serde_json::json!({
                "files_changed": files,
                "additions": adds,
                "deletions": dels,
            })),
        )
        .await?;
    }
    txn.commit().await?;
    Ok(true)
}

/// running ⇄ awaiting_input for the given generation.
pub async fn flip_awaiting(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    awaiting: bool,
) -> Result<bool, DbError> {
    let (from, to) = if awaiting {
        (WorkTaskStatus::Running, WorkTaskStatus::AwaitingInput)
    } else {
        (WorkTaskStatus::AwaitingInput, WorkTaskStatus::Running)
    };
    let now = Utc::now();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::Status, Expr::value(status_str(to)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(from))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(&txn, id, "engine", Some(from), to, None).await?;
    txn.commit().await?;
    Ok(true)
}

/// review → merging, persisting the merge intent in the same transaction (the
/// crash-recovery anchor). Also records a `merge_attempt` event. The CAS takes
/// `expect_run_seq` — the generation the caller read and validated — so a
/// dispatch that waited out the folder lock behind another attempt cannot land
/// on a row that has since moved on. `auto` marks a merge the engine
/// dispatched on its own (the folder's auto-merge setting): same transition,
/// timeline records who pulled the trigger, and the CAS additionally refuses
/// rows carrying `last_error` — a failed merge waits for a human instead of
/// being retried unattended.
pub async fn begin_merge(
    conn: &DatabaseConnection,
    id: i32,
    state: &WorkTaskMergeState,
    expect_run_seq: i32,
    auto: bool,
    expect_pending_merge: Option<&str>,
) -> Result<Option<i32>, DbError> {
    let state_json = serde_json::to_string(state)
        .map_err(|e| DbError::Validation(format!("merge state not serializable: {e}")))?;
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Merging)),
        )
        // The merge is a fresh agent generation: bump run_seq so stale events
        // of the settled run can't touch it, and clear the run-scoped fields.
        .col_expr(
            work_task::Column::RunSeq,
            Expr::col(work_task::Column::RunSeq).add(1),
        )
        .col_expr(work_task::Column::ConnectionId, Expr::value(None::<String>))
        .col_expr(work_task::Column::Verdict, Expr::value(None::<String>))
        .col_expr(work_task::Column::MergeState, Expr::value(Some(state_json)))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        // The queued intent (if any) is being spent right here — whether this
        // dispatch came from the pump draining the queue or from a click that
        // found the slot free.
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        // A merge the user started IS them handling the task, so a "handle
        // later" mark goes with it — and if the landing bounces, the task comes
        // back to "needs you", where a failed merge belongs. (The unattended
        // dispatch never gets this far on a deferred row; see below.)
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        // Bind the dispatch to the exact review generation the caller
        // validated: a merge_task that sat out the folder lock while the row
        // moved on (another dispatch bounced, a requeue) must miss, not merge
        // a generation nobody looked at.
        .filter(work_task::Column::RunSeq.eq(expect_run_seq))
        .filter(work_task::Column::DeletedAt.is_null());
    if auto {
        // last_error is the "waits for a human" latch of the no-auto-retry
        // invariant: an unattended dispatch never clears it — only a user's
        // does (the manual path right below this filter).
        update = update.filter(work_task::Column::LastError.is_null());
        // A merge the user parked is theirs to land, with the commit message
        // and worktree choice THEY picked; the unattended dispatch carries
        // neither and would clear the intent on its way past. This is the
        // authoritative gate — the sweep's own eligibility check reads a
        // snapshot taken before the folder lock, so a merge queued while it
        // worked would otherwise slip through here.
        update = update.filter(work_task::Column::PendingMerge.is_null());
        // Same shape for a task the user put aside to handle later: landing it
        // behind their back would answer the very decision they postponed.
        // Authoritative here for the same reason — the sweep's snapshot cannot
        // see a deferral made while it waited for the folder lock.
        update = update.filter(work_task::Column::DeferredAt.is_null());
    }
    // A dispatch OF a queued merge also binds to that exact intent: run_seq
    // alone cannot tell "the merge the pump picked up" from "the one the user
    // withdrew or edited a moment later", and both leave the generation alone.
    if let Some(expected) = expect_pending_merge {
        update = update.filter(work_task::Column::PendingMerge.eq(expected));
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(None);
    }
    let run_seq = work_task::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .map(|m| m.run_seq)
        .ok_or_else(|| DbError::NotFound(format!("work task {id}")))?;
    let actor = if auto { "auto" } else { "user" };
    record_event(
        &txn,
        id,
        "merge_attempt",
        actor,
        Some(serde_json::json!({
            "strategy": state.strategy,
            "pre_merge_head": state.pre_merge_head,
            "auto": auto,
            // The generation it merges in: who landed THIS run is read off
            // it (the personal agent's "merged" news, A5).
            "run_seq": run_seq,
        })),
    )
    .await?;
    status_changed_event(
        &txn,
        id,
        actor,
        Some(WorkTaskStatus::Review),
        WorkTaskStatus::Merging,
        // The timeline's merging header shows this line, so an unattended
        // merge says who started it.
        auto.then(|| serde_json::json!({ "reason": "started by auto-merge" })),
    )
    .await?;
    txn.commit().await?;
    Ok(Some(run_seq))
}

/// Park a merge on a reviewed task because the folder's merge slot is busy —
/// the review→merging CAS's patient twin, and the only writer of
/// `pending_merge`. Same generation binding as [`begin_merge`] (review +
/// `expect_run_seq`), so an intent can never land on a row that moved on while
/// the caller waited for the folder lock.
///
/// Clears `last_error` like a manual dispatch does: the user re-asking for this
/// merge IS the human intervention the banner was waiting for, and leaving it
/// on would make the queued row look like it had already failed. A "handle
/// later" mark goes for the same reason — accepting the task is handling it,
/// and its place in line is something the review column has to show.
///
/// `expect_pending_merge` is the pump's re-queue guard: `Some(json)` demands
/// that the row still hold exactly that intent, so a re-park cannot resurrect
/// a withdrawn merge or overwrite an edit the user made while the pump was
/// working. A click passes `None` — the user's latest word always wins.
pub async fn queue_merge(
    conn: &DatabaseConnection,
    id: i32,
    intent: &WorkTaskQueuedMerge,
    expect_run_seq: i32,
    expect_pending_merge: Option<&str>,
) -> Result<bool, DbError> {
    let intent_json = serde_json::to_string(intent)
        .map_err(|e| DbError::Validation(format!("merge intent not serializable: {e}")))?;
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::PendingMerge,
            Expr::value(Some(intent_json)),
        )
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(expect_run_seq))
        .filter(work_task::Column::DeletedAt.is_null());
    if let Some(expected) = expect_pending_merge {
        update = update.filter(work_task::Column::PendingMerge.eq(expected));
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "merge_queued",
        "user",
        Some(serde_json::json!({
            "auto_message": intent.message.is_none(),
            "delete_worktree": intent.delete_worktree,
        })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// The user withdrew a queued merge (still in review, nothing dispatched yet).
/// CAS-guarded on "actually queued" so a withdrawal that races the pump's
/// dispatch reports the miss instead of silently pretending.
pub async fn unqueue_merge(conn: &DatabaseConnection, id: i32) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::PendingMerge.is_not_null())
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "user_action",
        "user",
        Some(serde_json::json!({ "action": "unqueue_merge" })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Drop a queued intent without a timeline entry — the engine's cleanup when a
/// queued dispatch turns out to be impossible (the reason lands on the row as
/// the error banner instead, which is what the user needs to read).
///
/// CAS'd on the exact intent being refused: by the time a dispatch fails, the
/// user may have withdrawn that merge or queued a different one, and neither
/// deserves to be swept up by the refusal of an older request. `false` = the
/// row moved on, so the caller must not banner it either.
pub async fn clear_queued_merge(
    conn: &DatabaseConnection,
    id: i32,
    expect_pending_merge: &str,
) -> Result<bool, DbError> {
    let res = work_task::Entity::update_many()
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::PendingMerge.eq(expect_pending_merge))
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// review → merging for a DELIVERY (`op = deliver_pr`) — the engine pushing a
/// branch and opening a pull request, with no agent generation behind it.
///
/// Mirrors [`begin_merge`]'s two protective writes for the same reasons, and
/// deliberately differs in one: `verdict` is KEPT. A merge dispatch clears it
/// because the agent is about to produce a new one; a delivery spawns nobody,
/// so clearing it would just erase the review badge the user is looking at.
pub async fn begin_delivery(
    conn: &DatabaseConnection,
    id: i32,
    state: &WorkTaskMergeState,
    expect_run_seq: i32,
) -> Result<Option<i32>, DbError> {
    begin_delivery_recording(conn, id, state, expect_run_seq, None).await
}

/// [`begin_delivery`], also replacing the row's `source_meta` with
/// `source_meta` when given — how a task made from several issues fixes the
/// list of issues its pull request closes at its first delivery: in the same
/// write as the CAS, so the list is recorded exactly when the delivery that
/// publishes it begins. Serialized by the CALLER from the row it read, and
/// handed in beside the text it read (`(read, new)`): the CAS on status and
/// `run_seq` keeps the run current, and the one on the read text keeps the
/// snapshot current — the write-back answer ([`set_writeback`]) is written
/// there while a task sits in review.
pub async fn begin_delivery_recording(
    conn: &DatabaseConnection,
    id: i32,
    state: &WorkTaskMergeState,
    expect_run_seq: i32,
    source_meta: Option<(Option<&str>, &str)>,
) -> Result<Option<i32>, DbError> {
    let state_json = serde_json::to_string(state)
        .map_err(|e| DbError::Validation(format!("merge state not serializable: {e}")))?;
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many();
    if let Some((read, meta)) = source_meta {
        update = update.col_expr(
            work_task::Column::SourceMeta,
            Expr::value(Some(meta.to_string())),
        );
        // The snapshot is rewritten from the copy the caller read, so it must
        // still be that copy: the user's write-back answer ([`set_writeback`])
        // is the one other write a task in review takes there.
        update = match read {
            Some(read) => update.filter(work_task::Column::SourceMeta.eq(read)),
            None => update.filter(work_task::Column::SourceMeta.is_null()),
        };
    }
    let res = update
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Merging)),
        )
        // Bumped so events of the run that just settled cannot act on a row
        // that is now delivering.
        .col_expr(
            work_task::Column::RunSeq,
            Expr::col(work_task::Column::RunSeq).add(1),
        )
        // Cleared so crash recovery cannot mistake the settled run's still-open
        // session for "a live generation owns this settle" and skip a delivery
        // that died with the process. `conversation_id` (the history link the
        // UI shows) is untouched.
        .col_expr(work_task::Column::ConnectionId, Expr::value(None::<String>))
        .col_expr(work_task::Column::MergeState, Expr::value(Some(state_json)))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        // Delivering is handling it — same as a merge dispatch.
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(expect_run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(None);
    }
    let run_seq = work_task::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .map(|m| m.run_seq)
        .ok_or_else(|| DbError::NotFound(format!("work task {id}")))?;
    record_event(
        &txn,
        id,
        "deliver_attempt",
        "user",
        Some(serde_json::json!({
            "remote_branch": state.remote_branch,
            "expected_head": state.expected_head,
        })),
    )
    .await?;
    status_changed_event(
        &txn,
        id,
        "user",
        Some(WorkTaskStatus::Review),
        WorkTaskStatus::Merging,
        Some(serde_json::json!({ "reason": "delivering to a pull request" })),
    )
    .await?;
    txn.commit().await?;
    Ok(Some(run_seq))
}

/// Where a settling delivery records the pull request it reached, serialized
/// by the CALLER (see [`complete_delivered`] for why it cannot be read and
/// rewritten inside the settle's own transaction).
#[derive(Debug, Clone, Copy)]
pub enum DeliveryRecord<'a> {
    /// A forge-sourced task: its provenance snapshot, `result_pr` filled in.
    SourceMeta(&'a str),
    /// A task without forge provenance: its `forge::WorkTaskDelivery`.
    Delivery(&'a str),
}

impl DeliveryRecord<'_> {
    fn column(self) -> (work_task::Column, String) {
        match self {
            DeliveryRecord::SourceMeta(json) => (work_task::Column::SourceMeta, json.to_string()),
            DeliveryRecord::Delivery(json) => (work_task::Column::Delivery, json.to_string()),
        }
    }
}

/// merging → done for a delivery: the pull request carrying this task is open
/// (or already merged) and anchored to the commit we pushed.
///
/// `record` carries the pull request (see [`DeliveryRecord`]), serialized by
/// the CALLER. That is not an accident of layering: the update below has to be
/// the transaction's FIRST statement. A deferred SQLite transaction that reads
/// before it writes cannot upgrade to a writer under WAL — it fails with
/// `database is locked` instead of waiting — so any read-modify-write of the
/// recorded JSON happens outside, and the CAS filter is what makes a stale
/// read harmless.
pub async fn complete_delivered(
    conn: &DatabaseConnection,
    id: i32,
    expect_run_seq: i32,
    pr_url: &str,
    record: DeliveryRecord<'_>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let (record_column, record_json) = record.column();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Done)),
        )
        .col_expr(
            work_task::Column::CompletionKind,
            Expr::value(Some(COMPLETION_DELIVERED_PR.to_string())),
        )
        .col_expr(record_column, Expr::value(Some(record_json)))
        .col_expr(work_task::Column::MergeState, Expr::value(None::<String>))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        .col_expr(work_task::Column::FinishedAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Merging))
        .filter(work_task::Column::RunSeq.eq(expect_run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "delivered_pr",
        "engine",
        Some(serde_json::json!({ "pr_url": pr_url })),
    )
    .await?;
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Merging),
        WorkTaskStatus::Done,
        Some(serde_json::json!({ "pr_url": pr_url })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// merging → review for a delivery that SUCCEEDED but was asked not to finish
/// the task (`WorkTaskMergeState::keep_in_review`): the pull request is open
/// (or merged) and anchored to the commit we pushed, exactly as for
/// [`complete_delivered`], and the task goes back to waiting on its user with
/// that pull request recorded — for another round on the same branch, a
/// later delivery that does finish it, or any other acceptance.
///
/// Same CAS and the same caller-serialized `record` as [`complete_delivered`]
/// (and for the same reason). No error is written — nothing failed — and the
/// banner of an earlier attempt is cleared like a fresh dispatch clears it.
pub async fn delivered_to_review(
    conn: &DatabaseConnection,
    id: i32,
    expect_run_seq: i32,
    pr_url: &str,
    record: DeliveryRecord<'_>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let (record_column, record_json) = record.column();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Review)),
        )
        .col_expr(record_column, Expr::value(Some(record_json)))
        .col_expr(work_task::Column::MergeState, Expr::value(None::<String>))
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Merging))
        .filter(work_task::Column::RunSeq.eq(expect_run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "delivered_pr",
        "engine",
        Some(serde_json::json!({ "pr_url": pr_url, "kept_in_review": true })),
    )
    .await?;
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Merging),
        WorkTaskStatus::Review,
        Some(serde_json::json!({ "pr_url": pr_url })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// The three ways a task can be `done`, recorded in `completion_kind`.
pub const COMPLETION_MERGED: &str = "merged";
pub const COMPLETION_DELIVERED_PR: &str = "delivered_pr";
/// Deliberately an umbrella rather than `no_changes`: [`complete_without_merge`]
/// also accepts a task whose worktree is GONE, and that branch may still hold
/// commits nobody landed. Claiming "no changes" there would be false evidence;
/// the existing reason string still distinguishes the two situations.
pub const COMPLETION_ACCEPTED_WITHOUT_MERGE: &str = "accepted_without_merge";

/// merging → done. The merge path's writer of `done` (the other is
/// [`complete_without_merge`]); never rolls back. Used both by the live merge
/// path and by crash recovery back-filling a landed merge.
pub async fn merge_landed(
    conn: &DatabaseConnection,
    id: i32,
    merge_commit: &str,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Done)),
        )
        .col_expr(
            work_task::Column::MergeCommit,
            Expr::value(Some(merge_commit.to_string())),
        )
        .col_expr(
            work_task::Column::CompletionKind,
            Expr::value(Some(COMPLETION_MERGED.to_string())),
        )
        .col_expr(work_task::Column::FinishedAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Merging))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Merging),
        WorkTaskStatus::Done,
        Some(serde_json::json!({ "merge_commit": merge_commit })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// review → done for a task with no merge to run: the user accepted it
/// outright — because the change set is empty, or because the worktree is gone
/// and no merge generation could execute. The second writer of `done` (see
/// [`merge_landed`]) — `merge_commit` stays NULL, and the caller has already
/// checked git truth, so the CAS is the whole guard. `reason` is the
/// human-readable line the timeline shows under the done header.
pub async fn complete_without_merge(
    conn: &DatabaseConnection,
    id: i32,
    reason: &str,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Done)),
        )
        .col_expr(
            work_task::Column::CompletionKind,
            Expr::value(Some(COMPLETION_ACCEPTED_WITHOUT_MERGE.to_string())),
        )
        // A refused merge attempt leaves its reason on the row; the task is
        // finishing on purpose now, so that banner must not follow it — and
        // neither does a "handle later": this is the later.
        .col_expr(work_task::Column::LastError, Expr::value(None::<String>))
        .col_expr(work_task::Column::PendingMerge, Expr::value(None::<String>))
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::FinishedAt, Expr::value(Some(now)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    status_changed_event(
        &txn,
        id,
        "user",
        Some(WorkTaskStatus::Review),
        WorkTaskStatus::Done,
        Some(serde_json::json!({ "reason": reason })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Leave an error banner on a task still in review — an auto-merge dispatch
/// that was refused before the review→merging CAS (wrong base branch, staged
/// changes, …) has no status transition to carry its reason, and the manual
/// path's toast has no one to pop for. Guarded on review + run_seq; a present
/// `last_error` also excludes the row from later auto-merge attempts, so the
/// banner doubles as the retry stop.
///
/// Never lands on a task the user put aside to handle later: both callers are
/// unattended (the auto-merge sweep, the merge queue), and a sweep whose
/// snapshot predates the deferral can still be refused for a reason of its own
/// after it. Bannering then would decorate a row the user said can wait, and
/// latch it out of the auto-merge it gets again once it is back in "needs
/// you" — where a refusal that still holds banners as usual.
pub async fn set_review_error(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    error: &str,
) -> Result<bool, DbError> {
    let res = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::LastError,
            Expr::value(Some(error.to_string())),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeferredAt.is_null())
        .filter(work_task::Column::DeletedAt.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// merging → review after a conflict / preflight failure / crash cleanup.
/// Clears the merge intent; records `merge_conflict` when files are known.
pub async fn merge_back_to_review(
    conn: &DatabaseConnection,
    id: i32,
    // `Some` binds the bounce to one generation — a delivery recovery that
    // spent time at the forge must not undo a newer attempt that started while
    // it was deciding. `None` keeps the historical merge behavior.
    expect_run_seq: Option<i32>,
    error: Option<String>,
    conflict_files: Option<Vec<String>>,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::Status,
            Expr::value(status_str(WorkTaskStatus::Review)),
        )
        .col_expr(work_task::Column::MergeState, Expr::value(None::<String>))
        .col_expr(work_task::Column::LastError, Expr::value(error.clone()))
        // A bounced landing is the user's to look at — back in "needs you"
        // (the dispatch already cleared any deferral; see `settle_review`).
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(None::<chrono::DateTime<Utc>>),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Merging))
        .filter(work_task::Column::DeletedAt.is_null());
    let update = match expect_run_seq {
        Some(seq) => update.filter(work_task::Column::RunSeq.eq(seq)),
        None => update,
    };
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    if let Some(files) = conflict_files {
        record_event(
            &txn,
            id,
            "merge_conflict",
            "engine",
            Some(serde_json::json!({ "files": files })),
        )
        .await?;
    }
    status_changed_event(
        &txn,
        id,
        "engine",
        Some(WorkTaskStatus::Merging),
        WorkTaskStatus::Review,
        Some(serde_json::json!({ "error": error })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Write the preflight light for the CURRENT review generation. Guarded on
/// review + run_seq so a slow command finishing after the task moved on is a
/// no-op. Records a `preflight_result` event for terminal statuses.
pub async fn set_preflight(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    preflight: &crate::models::WorkTaskPreflight,
) -> Result<bool, DbError> {
    write_preflight(conn, id, run_seq, preflight, None).await
}

/// Write a preflight run's verdict — only while the row still holds the exact
/// `running` light that run wrote (`running_json`, as stored). Within one
/// review generation the light can be cleared because the task's content
/// changed (see [`refresh_review_content`]) or replaced by a newer run of the
/// command; either way this run measured something the row no longer
/// describes, and its verdict must not land.
pub async fn finish_preflight(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    running_json: &str,
    preflight: &crate::models::WorkTaskPreflight,
) -> Result<bool, DbError> {
    write_preflight(conn, id, run_seq, preflight, Some(running_json)).await
}

async fn write_preflight(
    conn: &DatabaseConnection,
    id: i32,
    run_seq: i32,
    preflight: &crate::models::WorkTaskPreflight,
    expect: Option<&str>,
) -> Result<bool, DbError> {
    let json = serde_json::to_string(preflight)
        .map_err(|e| DbError::Validation(format!("preflight not serializable: {e}")))?;
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(work_task::Column::Preflight, Expr::value(Some(json)))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::Status.eq(WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(run_seq))
        .filter(work_task::Column::DeletedAt.is_null());
    if let Some(expect) = expect {
        update = update.filter(work_task::Column::Preflight.eq(expect));
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    if preflight.status != "running" {
        record_event(
            &txn,
            id,
            "preflight_result",
            "engine",
            Some(serde_json::json!({
                "status": preflight.status,
                "command": preflight.command,
                "exit_code": preflight.exit_code,
            })),
        )
        .await?;
    }
    txn.commit().await?;
    Ok(true)
}

/// Archive / unarchive. Only terminal tasks (done / failed / canceled) can be
/// archived — active ones stay on the board by construction; unarchiving is
/// status-agnostic. Records the user action.
pub async fn set_archived(
    conn: &DatabaseConnection,
    id: i32,
    archived: bool,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::ArchivedAt,
            Expr::value(archived.then_some(now)),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::DeletedAt.is_null());
    if archived {
        update = update
            .filter(work_task::Column::Status.is_in([
                WorkTaskStatus::Done,
                WorkTaskStatus::Failed,
                WorkTaskStatus::Canceled,
            ]))
            .filter(work_task::Column::ArchivedAt.is_null());
    } else {
        update = update.filter(work_task::Column::ArchivedAt.is_not_null());
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "user_action",
        "user",
        Some(serde_json::json!({ "action": if archived { "archive" } else { "unarchive" } })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// The statuses a task can be put aside in: settled and waiting on the user,
/// with nothing running that a deferral would leave hanging out of sight. An
/// `awaiting_input` task is waiting on the user too, but its agent is live and
/// holds a concurrency slot — that one is answered or canceled, not parked —
/// and `merging` is in flight.
pub const DEFERRABLE_STATUSES: [WorkTaskStatus; 2] =
    [WorkTaskStatus::Review, WorkTaskStatus::Failed];

/// Put a settled task aside to handle later, or bring it back to "needs you".
/// No status change: the task stays exactly as resumable as it was, and its
/// follow-up / retry / merge picks it back up on its own (each of those clears
/// the mark — see the module invariants). Records the user action.
///
/// Deferring is refused (`false`) unless the row is reviewed or failed (see
/// [`DEFERRABLE_STATUSES`]), not archived (archiving already put it away), not
/// already deferred, and not waiting in its project's merge queue — a queued
/// merge is an acceptance already made, and the decision left on it is whether
/// to leave the queue, not when to look at the task. Bringing it back only
/// needs the mark to be there, whatever the status, like unarchiving.
pub async fn set_deferred(
    conn: &DatabaseConnection,
    id: i32,
    deferred: bool,
) -> Result<bool, DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    let mut update = work_task::Entity::update_many()
        .col_expr(
            work_task::Column::DeferredAt,
            Expr::value(deferred.then_some(now)),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .filter(work_task::Column::DeletedAt.is_null());
    if deferred {
        update = update
            .filter(work_task::Column::Status.is_in(DEFERRABLE_STATUSES))
            .filter(work_task::Column::DeferredAt.is_null())
            .filter(work_task::Column::ArchivedAt.is_null())
            .filter(work_task::Column::PendingMerge.is_null());
    } else {
        update = update.filter(work_task::Column::DeferredAt.is_not_null());
    }
    let res = update.exec(&txn).await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }
    record_event(
        &txn,
        id,
        "user_action",
        "user",
        Some(serde_json::json!({ "action": if deferred { "defer" } else { "undefer" } })),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// Any non-terminal state EXCEPT merging → canceled. Returns whether the CAS
/// won (the engine tears the connection down only when it did).
///
/// `reason` is what the user typed when stopping the task; it rides the
/// `status_changed` payload, where the drawer's timeline already renders it
/// under the phase header. It is a record for the reader, NOT an instruction:
/// `outstanding_instruction` takes instructions only from `user_action` events
/// (it reads `status_changed` purely as the review barrier), so a reason can
/// never be replayed into a later generation's prompt — a requeue carries its
/// own note for that.
pub async fn cancel(
    conn: &DatabaseConnection,
    id: i32,
    reason: Option<&str>,
) -> Result<bool, DbError> {
    cancel_inner(conn, id, CANCELABLE, None, "user", reason).await
}

/// The states a task can be canceled from: any not terminal, but merging.
pub const CANCELABLE: &[WorkTaskStatus] = &[
    WorkTaskStatus::Todo,
    WorkTaskStatus::Queued,
    WorkTaskStatus::Preparing,
    WorkTaskStatus::Running,
    WorkTaskStatus::AwaitingInput,
    WorkTaskStatus::Review,
    WorkTaskStatus::Failed,
];

/// A personal agent's stop of the dispatch a task runs (`by`: who stopped
/// it, `owner` / `owner_in_session` / `agent`), recorded on the task's
/// cancel so every reader of the board's history tells it from a cancel
/// on the board.
#[derive(Debug, Clone)]
pub struct PaStop {
    pub dispatch_id: i32,
    pub by: String,
}

/// What a task's cancel event says: who (`actor`), the run it ended
/// (`run_seq`, absent on events written before it was kept), and — a
/// personal agent's stop — which dispatch and who stopped it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelRecord {
    pub actor: String,
    pub run_seq: Option<i32>,
    pub pa_stop: Option<(i32, String)>,
}

/// The latest cancel of task `id`'s run `run_seq`, as its `status_changed`
/// event records it. One with no run recorded is not taken for any run.
pub async fn latest_cancel_of_run<C: ConnectionTrait>(
    conn: &C,
    id: i32,
    run_seq: i32,
) -> Result<Option<CancelRecord>, DbError> {
    let events = work_task_event::Entity::find()
        .filter(work_task_event::Column::TaskId.eq(id))
        .filter(work_task_event::Column::Kind.eq("status_changed"))
        .order_by_desc(work_task_event::Column::Id)
        .limit(50)
        .all(conn)
        .await?;
    for ev in events {
        let payload: serde_json::Value = ev
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or_default();
        if payload["to"].as_str() != Some(status_str(WorkTaskStatus::Canceled)) {
            continue;
        }
        let run = payload["run_seq"].as_i64().and_then(|r| i32::try_from(r).ok());
        if run != Some(run_seq) {
            continue;
        }
        let pa_stop = payload.get("pa_stop").and_then(|p| {
            Some((
                i32::try_from(p["dispatch_id"].as_i64()?).ok()?,
                p["by"].as_str()?.to_string(),
            ))
        });
        return Ok(Some(CancelRecord {
            actor: ev.actor,
            run_seq: run,
            pa_stop,
        }));
    }
    Ok(None)
}

/// The single conditional UPDATE behind both cancels: `expected` (and, for an
/// engine-owned transition, `run_seq`) is the CAS; `actor` / `reason` is the
/// audit trail. One write, so the columns a cancel has to clear can never drift
/// between the user's stop button and the engine's own.
async fn cancel_inner(
    conn: &DatabaseConnection,
    id: i32,
    expected: &[WorkTaskStatus],
    run_seq: Option<i32>,
    actor: &str,
    reason: Option<&str>,
) -> Result<bool, DbError> {
    let txn = conn.begin().await?;
    match cancel_in(&txn, id, expected, run_seq, None, actor, reason, None).await? {
        Some(_) => {
            txn.commit().await?;
            Ok(true)
        }
        None => {
            txn.rollback().await?;
            Ok(false)
        }
    }
}

/// Flag / clear the worktree-cleanup outcome. Never touches `status` — a done
/// task with a failed cleanup stays done. Writes a `cleanup_failed` event when
/// flagging.
pub async fn set_cleanup_state(
    conn: &DatabaseConnection,
    id: i32,
    failed: bool,
    error: Option<String>,
) -> Result<(), DbError> {
    let now = Utc::now();
    let txn = conn.begin().await?;
    work_task::Entity::update_many()
        .col_expr(
            work_task::Column::CleanupState,
            Expr::value(if failed { Some("failed".to_string()) } else { None }),
        )
        .col_expr(work_task::Column::UpdatedAt, Expr::value(now))
        .filter(work_task::Column::Id.eq(id))
        .exec(&txn)
        .await?;
    if failed {
        record_event(
            &txn,
            id,
            "cleanup_failed",
            "engine",
            Some(serde_json::json!({ "error": error })),
        )
        .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Detach the (now removed) worktree from the task and clear any cleanup flag.
pub async fn clear_worktree(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    work_task::Entity::update_many()
        .col_expr(work_task::Column::WorktreeFolderId, Expr::value(None::<i32>))
        .col_expr(work_task::Column::CleanupState, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Which of `conversation_ids` a live (not deleted) to-do task is bound to, in
/// any status — finished tasks included. A task's conversation belongs to the
/// task: its resume, retry and transcript view all find the session through
/// the task's worktree and row, so "move to project" refuses these outright.
#[codeg_macros::boxed_async]
pub async fn conversations_bound_to_tasks(
    conn: &DatabaseConnection,
    conversation_ids: &[i32],
) -> Result<std::collections::HashSet<i32>, DbError> {
    if conversation_ids.is_empty() {
        return Ok(Default::default());
    }
    let rows: Vec<Option<i32>> = work_task::Entity::find()
        .select_only()
        .column(work_task::Column::ConversationId)
        .filter(work_task::Column::ConversationId.is_in(conversation_ids.to_vec()))
        .filter(work_task::Column::DeletedAt.is_null())
        .into_tuple()
        .all(conn)
        .await?;
    Ok(rows.into_iter().flatten().collect())
}

/// Tasks in a status that is actively using their worktree — mid-run or
/// mid-merge. Removing such a worktree would pull the directory out from under
/// a live agent, so [`tasks_blocking_worktree_removal`] refuses on their behalf.
const WORKTREE_BUSY_STATUSES: &[WorkTaskStatus] = &[
    WorkTaskStatus::Queued,
    WorkTaskStatus::Preparing,
    WorkTaskStatus::Running,
    WorkTaskStatus::AwaitingInput,
    WorkTaskStatus::Merging,
];

/// Titles of the live tasks currently working inside `folder_id`'s worktree.
/// Non-empty means the worktree must not be removed yet — the card's own
/// "remove worktree" refuses the same statuses.
pub async fn tasks_blocking_worktree_removal(
    conn: &DatabaseConnection,
    folder_id: i32,
) -> Result<Vec<String>, DbError> {
    let rows = work_task::Entity::find()
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::WorktreeFolderId.eq(folder_id))
        .filter(work_task::Column::Status.is_in(WORKTREE_BUSY_STATUSES.iter().copied()))
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(|row| row.title).collect())
}

/// [`clear_worktree`] for every task pointing at a folder that has just been
/// removed, whoever removed it. Returns the ids it detached so the caller can
/// tell clients to refetch those cards — a task still advertising a worktree
/// that no longer exists offers cleanup and diff actions that can only fail.
pub async fn clear_worktree_by_folder(
    conn: &DatabaseConnection,
    folder_id: i32,
) -> Result<Vec<i32>, DbError> {
    let ids: Vec<i32> = work_task::Entity::find()
        .filter(work_task::Column::WorktreeFolderId.eq(folder_id))
        .all(conn)
        .await?
        .into_iter()
        .map(|row| row.id)
        .collect();
    if ids.is_empty() {
        return Ok(ids);
    }
    work_task::Entity::update_many()
        .col_expr(work_task::Column::WorktreeFolderId, Expr::value(None::<i32>))
        .col_expr(work_task::Column::CleanupState, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(work_task::Column::WorktreeFolderId.eq(folder_id))
        .exec(conn)
        .await?;
    Ok(ids)
}

/// Whether a running task's conversation stopped because its connection can't
/// be used, and goes on (or asks) by itself.
pub async fn goes_on_later(
    conn: &DatabaseConnection,
    task: &work_task::Model,
) -> Result<bool, DbError> {
    let running = matches!(
        task.status,
        WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput
    );
    match task.conversation_id.filter(|_| running) {
        Some(id) => Ok(conversation_stop_service::get(conn, id).await?.is_some()),
        None => Ok(false),
    }
}

/// Boot recovery: a fresh process has no live connections, so every
/// queued/running/awaiting_input task is an interruption → failed(interrupted)
/// (retry is idempotent and reuses the worktree), but for a running one whose
/// conversation waits for its connection: it goes on. Merging tasks are NOT touched
/// here — the engine recovers them from git truth. Only sound while this
/// process provably owns the engine (the data-dir file lock).
pub async fn boot_reconcile_interrupted(conn: &DatabaseConnection) -> Result<u64, DbError> {
    let active = list_by_status(
        conn,
        &[
            WorkTaskStatus::Queued,
            WorkTaskStatus::Preparing,
            WorkTaskStatus::Running,
            WorkTaskStatus::AwaitingInput,
        ],
    )
    .await?;
    let mut n = 0;
    for t in active {
        if goes_on_later(conn, &t).await? {
            continue;
        }
        if fail(
            conn,
            t.id,
            &[
                WorkTaskStatus::Queued,
                WorkTaskStatus::Preparing,
                WorkTaskStatus::Running,
                WorkTaskStatus::AwaitingInput,
            ],
            None,
            "interrupted",
            Some("interrupted by restart".to_string()),
        )
        .await?
        {
            n += 1;
        }
    }
    Ok(n)
}

// ── per-folder settings ─────────────────────────────────────────────────────

pub async fn settings_get<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
) -> Result<WorkTaskFolderSettings, DbError> {
    let row = work_task_settings::Entity::find()
        .filter(work_task_settings::Column::FolderId.eq(folder_id))
        .one(conn)
        .await?;
    Ok(row
        .and_then(|r| serde_json::from_str(&r.config).ok())
        .unwrap_or_default())
}

/// The folder's own row only — `None` when the folder never saved its own
/// settings (and thus follows the global row). This is what lets the settings
/// dialog distinguish "own settings" from the global fallback, which
/// `settings_get_effective` deliberately hides.
pub async fn settings_get_own(
    conn: &DatabaseConnection,
    folder_id: i32,
) -> Result<Option<WorkTaskFolderSettings>, DbError> {
    let row = work_task_settings::Entity::find()
        .filter(work_task_settings::Column::FolderId.eq(folder_id))
        .one(conn)
        .await?;
    Ok(row.and_then(|r| serde_json::from_str(&r.config).ok()))
}

/// Drop the folder's own settings row so it follows the global defaults
/// again. Idempotent — a folder without a row is left as-is.
pub async fn settings_delete(
    conn: &DatabaseConnection,
    folder_id: i32,
) -> Result<(), DbError> {
    work_task_settings::Entity::delete_many()
        .filter(work_task_settings::Column::FolderId.eq(folder_id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Sentinel `folder_id` of the global-defaults settings row. Real folders
/// start at 1 (AUTOINCREMENT), so 0 can never collide.
pub const GLOBAL_SETTINGS_FOLDER_ID: i32 = 0;

/// Effective settings for a folder: the folder's own row wins wholesale; a
/// folder that never saved its own settings falls back to the global row
/// (`folder_id = 0`), then to the built-in defaults. Deliberately not a
/// field-by-field merge — one save detaches the folder from the global row
/// entirely, which keeps the behavior predictable.
pub async fn settings_get_effective<C: ConnectionTrait>(
    conn: &C,
    folder_id: i32,
) -> Result<WorkTaskFolderSettings, DbError> {
    let own = work_task_settings::Entity::find()
        .filter(work_task_settings::Column::FolderId.eq(folder_id))
        .one(conn)
        .await?
        .and_then(|r| serde_json::from_str(&r.config).ok());
    if let Some(settings) = own {
        return Ok(settings);
    }
    settings_get(conn, GLOBAL_SETTINGS_FOLDER_ID).await
}

pub async fn settings_set(
    conn: &DatabaseConnection,
    folder_id: i32,
    settings: &WorkTaskFolderSettings,
) -> Result<(), DbError> {
    check_agent_pick(settings.default_agent_type.as_deref())?;
    let config = serde_json::to_string(settings)
        .map_err(|e| DbError::Validation(format!("settings not serializable: {e}")))?;
    let now = Utc::now();
    let existing = work_task_settings::Entity::find()
        .filter(work_task_settings::Column::FolderId.eq(folder_id))
        .one(conn)
        .await?;
    match existing {
        Some(row) => {
            let mut active = row.into_active_model();
            active.config = Set(config);
            active.updated_at = Set(now);
            active.update(conn).await?;
        }
        None => {
            let active = work_task_settings::ActiveModel {
                id: NotSet,
                folder_id: Set(folder_id),
                config: Set(config),
                created_at: Set(now),
                updated_at: Set(now),
            };
            active.insert(conn).await?;
        }
    }
    Ok(())
}

// ── Templates ───────────────────────────────────────────────────────────────

fn to_template_info(m: work_task_template::Model) -> crate::models::WorkTaskTemplateInfo {
    crate::models::WorkTaskTemplateInfo {
        id: m.id,
        name: m.name,
        title: m.title,
        config: serde_json::from_str(&m.config).unwrap_or(serde_json::Value::Null),
        created_at: m.created_at,
        updated_at: m.updated_at,
    }
}

pub async fn template_list(
    conn: &DatabaseConnection,
) -> Result<Vec<crate::models::WorkTaskTemplateInfo>, DbError> {
    let rows = work_task_template::Entity::find()
        .order_by_asc(work_task_template::Column::Name)
        .order_by_asc(work_task_template::Column::Id)
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(to_template_info).collect())
}

/// Upsert by exact name: saving under an existing template's name replaces its
/// title + config in place instead of accumulating duplicates.
pub async fn template_save(
    conn: &DatabaseConnection,
    draft: &crate::models::WorkTaskTemplateDraft,
) -> Result<crate::models::WorkTaskTemplateInfo, DbError> {
    let name = draft.name.trim();
    if name.is_empty() {
        return Err(DbError::Validation("template name is required".into()));
    }
    if draft.title.trim().is_empty() {
        return Err(DbError::Validation("template title is required".into()));
    }
    if !draft.config.is_object() {
        return Err(DbError::Validation("template config must be an object".into()));
    }
    check_agent_pick(draft.config.get("agent_type").and_then(|v| v.as_str()))?;
    let config = serde_json::to_string(&draft.config)
        .map_err(|e| DbError::Validation(format!("template config not serializable: {e}")))?;
    let now = Utc::now();
    let existing = work_task_template::Entity::find()
        .filter(work_task_template::Column::Name.eq(name))
        .one(conn)
        .await?;
    let model = match existing {
        Some(row) => {
            let mut active = row.into_active_model();
            active.title = Set(draft.title.trim().to_string());
            active.config = Set(config);
            active.updated_at = Set(now);
            active.update(conn).await?
        }
        None => {
            let active = work_task_template::ActiveModel {
                id: NotSet,
                name: Set(name.to_string()),
                title: Set(draft.title.trim().to_string()),
                config: Set(config),
                created_at: Set(now),
                updated_at: Set(now),
            };
            active.insert(conn).await?
        }
    };
    Ok(to_template_info(model))
}

pub async fn template_delete(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    work_task_template::Entity::delete_by_id(id).exec(conn).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::WorkTaskMergeOp;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

    fn draft(folder_id: i32, title: &str) -> WorkTaskDraft {
        WorkTaskDraft {
            folder_id,
            title: title.to_string(),
            config: serde_json::json!({
                "display_text": "do the thing",
                "prompt_blocks": [{ "type": "text", "text": "do the thing" }],
            }),
        }
    }

    #[tokio::test]
    async fn create_list_get_roundtrip_and_validation() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-test").await;

        assert!(create(&db.conn, draft(folder_id, "")).await.is_err());
        let mut no_prompt = draft(folder_id, "x");
        no_prompt.config = serde_json::json!({ "display_text": "", "prompt_blocks": [] });
        assert!(create(&db.conn, no_prompt).await.is_err());

        let t = create(&db.conn, draft(folder_id, "fix login")).await.unwrap();
        assert_eq!(t.status, WorkTaskStatus::Todo);
        assert_eq!(t.run_seq, 0);

        let listed = list(&db.conn, Some(folder_id)).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(get(&db.conn, t.id).await.unwrap().id, t.id);

        // The created event landed in the same transaction.
        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        assert_eq!(events[0].kind, "created");
    }

    /// The card's live note line: whose news it is, and what it says while a
    /// round is parked on its pre-prompt compaction.
    #[tokio::test]
    async fn the_live_note_belongs_to_the_current_generation() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-live-note").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let first = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, t.id, first).await.unwrap());
        assert!(mark_running(&db.conn, t.id, first, 7, "conn-1").await.unwrap());
        record_event(
            &db.conn,
            t.id,
            "agent_progress",
            "agent",
            Some(serde_json::json!({ "message": "installing deps", "run_seq": first })),
        )
        .await
        .unwrap();
        let one = |v: &Vec<WorkTaskInfo>| v.iter().find(|i| i.id == t.id).cloned().unwrap();
        let row = one(&list(&db.conn, Some(folder_id)).await.unwrap());
        assert_eq!(row.latest_progress.as_deref(), Some("installing deps"));
        assert!(!row.compacting);

        // A merge is a NEW generation. Its card used to inherit the work
        // round's last milestone and narrate work it is not doing.
        assert!(settle_review(&db.conn, t.id, first, None, None).await.unwrap());
        let merge = begin_merge(
            &db.conn,
            t.id,
            &WorkTaskMergeState::default(),
            first,
            false,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_ne!(merge, first);
        let row = one(&list(&db.conn, Some(folder_id)).await.unwrap());
        assert_eq!(row.latest_progress, None, "the previous round's news is not this one's");

        // The compaction announces itself when the turn goes out…
        let compact = |status: &str| {
            record_event(
                &db.conn,
                t.id,
                "context_compact",
                "engine",
                Some(serde_json::json!({ "status": status, "run_seq": merge })),
            )
        };
        compact("started").await.unwrap();
        assert!(one(&list(&db.conn, Some(folder_id)).await.unwrap()).compacting);
        // …and the outcome retires it, whatever the outcome was.
        compact("canceled").await.unwrap();
        assert!(!one(&list(&db.conn, Some(folder_id)).await.unwrap()).compacting);
    }

    /// `preparing` is a live status for the note line: a resumed round spends
    /// it on the compaction turn, which is the whole reason the line exists.
    /// A generation that never compacted must not inherit the last one's
    /// dangling `started` (a launch killed mid-compaction leaves one).
    #[tokio::test]
    async fn a_preparing_round_reports_its_own_compaction_only() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-preparing-note").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let first = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, t.id, first).await.unwrap());
        record_event(
            &db.conn,
            t.id,
            "context_compact",
            "engine",
            Some(serde_json::json!({ "status": "started", "run_seq": first })),
        )
        .await
        .unwrap();
        let one = |v: &Vec<WorkTaskInfo>| v.iter().find(|i| i.id == t.id).cloned().unwrap();
        let row = one(&list(&db.conn, Some(folder_id)).await.unwrap());
        assert_eq!(row.status, WorkTaskStatus::Preparing);
        assert!(row.compacting, "preparing is where a resumed round compacts");

        // Killed mid-compaction; the sweep hands it back and the next run
        // starts clean.
        assert!(abandon_setup(&db.conn, t.id, first).await.unwrap());
        let next = claim_for_run(&db.conn, t.id, WorkTaskStatus::Queued, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, t.id, next).await.unwrap());
        assert!(
            !one(&list(&db.conn, Some(folder_id)).await.unwrap()).compacting,
            "a dangling `started` answers only for the generation that wrote it"
        );
    }

    #[tokio::test]
    async fn claim_cas_is_exclusive_and_bumps_run_seq() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-claim").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap();
        assert_eq!(seq, Some(1));
        // Second claim of the same todo loses (status is now queued).
        assert_eq!(
            claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
                .await
                .unwrap(),
            None
        );
        assert_eq!(get(&db.conn, t.id).await.unwrap().status, WorkTaskStatus::Queued);
    }

    #[tokio::test]
    async fn setup_transition_is_generation_guarded_and_reversible() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-setup").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();

        // A stale generation loses; the live one wins exactly once.
        assert!(!begin_setup(&db.conn, t.id, seq + 1).await.unwrap());
        assert!(begin_setup(&db.conn, t.id, seq).await.unwrap());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().status,
            WorkTaskStatus::Preparing
        );
        assert!(!begin_setup(&db.conn, t.id, seq).await.unwrap());
        // Setup is the SAME run as the queue wait — no new generation.
        assert_eq!(get_model(&db.conn, t.id).await.unwrap().run_seq, seq);

        // The orphan sweep hands it back for a clean relaunch.
        assert!(!abandon_setup(&db.conn, t.id, seq + 1).await.unwrap());
        assert!(abandon_setup(&db.conn, t.id, seq).await.unwrap());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().status,
            WorkTaskStatus::Queued
        );
        // todo→queued, queued→preparing, preparing→queued — all on the timeline.
        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        assert_eq!(
            events.iter().filter(|e| e.kind == "status_changed").count(),
            3
        );
    }

    /// What a `preparing` row's `connection_id` is allowed to mean: the LIVE
    /// connection of the setup in progress, or nothing at all. Never the
    /// previous generation's, which is dead by the time a new one is claimed —
    /// a viewer that streams this status (the pre-prompt compaction is a real
    /// agent turn) would otherwise open onto a connection that is gone.
    #[tokio::test]
    async fn a_preparing_row_names_the_live_connection_or_none() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-preparing-live").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, t.id, seq).await.unwrap());
        assert!(mark_preparing_live(&db.conn, t.id, seq, 42, "conn-1").await.unwrap());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.connection_id.as_deref(), Some("conn-1"));
        assert_eq!(row.conversation_id, Some(42));
        // The coordinates move; the status does not — `running` is the round's
        // own turn, and every settle path keys off it.
        assert_eq!(row.status, WorkTaskStatus::Preparing);
        assert!(row.started_at.is_none());

        // A stale generation cannot repoint a live row.
        assert!(!mark_preparing_live(&db.conn, t.id, seq + 1, 99, "conn-stale")
            .await
            .unwrap());
        assert_eq!(
            get_model(&db.conn, t.id).await.unwrap().connection_id.as_deref(),
            Some("conn-1")
        );

        // Requeued and relaunched: the next setup starts with the dead
        // connection cleared, and publishes its own when it has one.
        let next = claim_for_run(&db.conn, t.id, WorkTaskStatus::Preparing, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, t.id, next).await.unwrap());
        assert!(get_model(&db.conn, t.id).await.unwrap().connection_id.is_none());
    }

    #[tokio::test]
    async fn preparing_is_cancelable_and_interrupted_by_a_restart() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-preparing").await;

        // Canceled mid-setup (the init command is still installing).
        let canceled = create(&db.conn, draft(folder_id, "canceled")).await.unwrap();
        let seq = claim_for_run(&db.conn, canceled.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, canceled.id, seq).await.unwrap());
        assert!(cancel(&db.conn, canceled.id, None).await.unwrap());
        assert_eq!(
            get(&db.conn, canceled.id).await.unwrap().status,
            WorkTaskStatus::Canceled
        );

        // Still setting up when the process died → interrupted, like queued.
        let cut = create(&db.conn, draft(folder_id, "cut")).await.unwrap();
        let seq = claim_for_run(&db.conn, cut.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, cut.id, seq).await.unwrap());
        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 1);
        let row = get_model(&db.conn, cut.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Failed);
        assert_eq!(row.failure_reason.as_deref(), Some("interrupted"));
    }

    #[tokio::test]
    async fn auto_claim_counts_preparing_against_the_budget() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-auto-preparing").await;
        // The one slot is spent by a task that already left the queue and is
        // setting up — the scheduler cannot see the engine's in-memory map, so
        // `preparing` has to count in SQL or the folder over-launches.
        let busy = create(&db.conn, draft(folder_id, "busy")).await.unwrap();
        let seq = claim_for_run(&db.conn, busy.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(begin_setup(&db.conn, busy.id, seq).await.unwrap());
        let next = create(&db.conn, draft(folder_id, "next")).await.unwrap();

        assert_eq!(auto_claim_next(&db.conn, folder_id, 1).await.unwrap(), None);
        assert_eq!(
            get(&db.conn, next.id).await.unwrap().status,
            WorkTaskStatus::Todo
        );
    }

    #[tokio::test]
    async fn auto_claim_counts_queued_against_the_budget() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-auto-budget").await;

        // Budget 2, spent by one running + one manually queued task.
        let running = create(&db.conn, draft(folder_id, "running")).await.unwrap();
        let seq = claim_for_run(&db.conn, running.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, running.id, seq, 1, "c1").await.unwrap());
        let queued = create(&db.conn, draft(folder_id, "queued")).await.unwrap();
        claim_for_run(&db.conn, queued.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        let todo = create(&db.conn, draft(folder_id, "todo")).await.unwrap();

        assert_eq!(auto_claim_next(&db.conn, folder_id, 2).await.unwrap(), None);
        assert_eq!(
            get(&db.conn, todo.id).await.unwrap().status,
            WorkTaskStatus::Todo
        );

        // The running task settles → a slot frees → the head is claimed with a
        // fresh generation and an engine-actor event.
        assert!(settle_review(&db.conn, running.id, seq, None, None).await.unwrap());
        assert_eq!(
            auto_claim_next(&db.conn, folder_id, 2).await.unwrap(),
            Some(todo.id)
        );
        let claimed = get(&db.conn, todo.id).await.unwrap();
        assert_eq!(claimed.status, WorkTaskStatus::Queued);
        assert_eq!(claimed.run_seq, 1);
        let events = list_events(&db.conn, todo.id, 10).await.unwrap();
        assert!(events
            .iter()
            .any(|e| e.kind == "status_changed" && e.actor == "engine"));

        // Budget full again; nothing left to claim either way.
        assert_eq!(auto_claim_next(&db.conn, folder_id, 2).await.unwrap(), None);
    }

    /// A task that waits for a usage limit to pass leaves its slot to others
    /// until then; one that asks what to do keeps it.
    #[tokio::test]
    async fn a_task_that_waits_for_its_connection_takes_no_slot() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-waiting-slot").await;
        let kind = crate::models::AgentType::ClaudeCode;
        let conversation = seed_conversation(&db, folder_id, kind).await;
        let waits = create(&db.conn, draft(folder_id, "waits")).await.unwrap();
        let seq = claim_for_run(&db.conn, waits.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, waits.id, seq, conversation, "c").await.unwrap());
        let next = create(&db.conn, draft(folder_id, "next")).await.unwrap();

        let hour = chrono::Duration::hours(1);
        for (state, until) in [
            (StopState::Asking, Some(Utc::now() + hour)),
            (StopState::Taken, Some(Utc::now() + hour)),
            (StopState::Waiting, Some(Utc::now() - hour)),
            (StopState::Waiting, None),
        ] {
            put_stop(&db, conversation, state, until).await;
            assert_eq!(active_launched_count(&db.conn, folder_id).await.unwrap(), 1);
            assert_eq!(auto_claim_next(&db.conn, folder_id, 1).await.unwrap(), None);
        }

        put_stop(&db, conversation, StopState::Waiting, Some(Utc::now() + hour)).await;
        assert_eq!(active_launched_count(&db.conn, folder_id).await.unwrap(), 0);
        assert_eq!(
            auto_claim_next(&db.conn, folder_id, 1).await.unwrap(),
            Some(next.id)
        );
    }

    #[tokio::test]
    async fn auto_claim_drains_in_board_order_and_zero_is_unlimited() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-auto-order").await;
        let a = create(&db.conn, draft(folder_id, "a")).await.unwrap();
        let b = create(&db.conn, draft(folder_id, "b")).await.unwrap();
        let c = create(&db.conn, draft(folder_id, "c")).await.unwrap();

        assert_eq!(auto_claim_next(&db.conn, folder_id, 2).await.unwrap(), Some(a.id));
        assert_eq!(auto_claim_next(&db.conn, folder_id, 2).await.unwrap(), Some(b.id));
        // Two queued spend the budget; c stays visible in todo.
        assert_eq!(auto_claim_next(&db.conn, folder_id, 2).await.unwrap(), None);
        assert_eq!(get(&db.conn, c.id).await.unwrap().status, WorkTaskStatus::Todo);
        // 0 = unlimited.
        assert_eq!(auto_claim_next(&db.conn, folder_id, 0).await.unwrap(), Some(c.id));
        assert_eq!(auto_claim_next(&db.conn, folder_id, 0).await.unwrap(), None);
    }

    #[tokio::test]
    async fn schedule_is_todo_only_and_fires_exactly_once() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-schedule").await;
        let due = create(&db.conn, draft(folder_id, "due")).await.unwrap();
        let later = create(&db.conn, draft(folder_id, "later")).await.unwrap();

        let now = Utc::now();
        assert!(set_schedule(&db.conn, due.id, Some(now - chrono::Duration::minutes(1)))
            .await
            .unwrap());
        assert!(set_schedule(&db.conn, later.id, Some(now + chrono::Duration::hours(2)))
            .await
            .unwrap());
        assert!(get(&db.conn, due.id).await.unwrap().scheduled_at.is_some());

        // Only what is due is claimed, and the plan is consumed by the claim.
        let claimed = claim_due_scheduled(&db.conn, now).await.unwrap();
        assert_eq!(claimed, vec![(due.id, folder_id)]);
        let row = get(&db.conn, due.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Queued);
        assert_eq!(row.run_seq, 1);
        assert!(row.scheduled_at.is_none());
        assert_eq!(
            get(&db.conn, later.id).await.unwrap().status,
            WorkTaskStatus::Todo
        );
        // Exactly once: a second sweep (or a restart's catch-up pass) finds
        // nothing, because the row no longer carries a plan.
        assert!(claim_due_scheduled(&db.conn, now).await.unwrap().is_empty());

        // Planning is a to-do-only affair — the queued task above refuses.
        assert!(!set_schedule(&db.conn, due.id, Some(now)).await.unwrap());

        // Clearing puts the task back under manual/auto control.
        assert!(set_schedule(&db.conn, later.id, None).await.unwrap());
        assert!(get(&db.conn, later.id).await.unwrap().scheduled_at.is_none());
        let events = list_events(&db.conn, later.id, 50).await.unwrap();
        let actions: Vec<&str> = events
            .iter()
            .filter(|e| e.kind == "user_action")
            .filter_map(|e| e.payload.as_ref()?.get("action")?.as_str())
            .collect();
        assert_eq!(actions, vec!["schedule", "unschedule"]);
    }

    /// A task whose connections are all used up goes back to the board with a
    /// start of its own, which reads as a wait until the user plans it anew.
    #[tokio::test]
    async fn a_postponed_task_waits_and_starts_again() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-postpone").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let claim = || claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user");
        let seq = claim().await.unwrap().unwrap();
        let reset = Utc::now() + chrono::Duration::hours(2);
        let postpone = |seq| postpone_start(&db.conn, t.id, seq, reset, "used up");
        assert!(!postpone(seq + 1).await.unwrap());
        assert!(postpone(seq).await.unwrap());

        let row = get(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Todo);
        assert_eq!(row.failure_reason, None);
        assert_eq!(row.scheduled_at, Some(reset));
        assert_eq!(row.limit_wait.and_then(|wait| wait.until), Some(reset));
        // It is planned, so nothing starts it before; a restart changes nothing.
        assert_eq!(auto_claim_next(&db.conn, folder_id, 0).await.unwrap(), None);
        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 0);
        assert!(claim_due_scheduled(&db.conn, Utc::now()).await.unwrap().is_empty());

        // The user's own plan is no wait.
        assert!(set_schedule(&db.conn, t.id, Some(reset)).await.unwrap());
        assert_eq!(get(&db.conn, t.id).await.unwrap().limit_wait, None);

        let claimed = claim_due_scheduled(&db.conn, reset).await.unwrap();
        assert_eq!(claimed, vec![(t.id, folder_id)]);
        assert!(postpone(seq + 1).await.unwrap());
        assert_eq!(claim().await.unwrap(), Some(seq + 2));
        assert_eq!(get(&db.conn, t.id).await.unwrap().limit_wait, None);
    }

    /// A running task whose conversation stopped goes on after a restart, on
    /// another connection.
    #[tokio::test]
    async fn boot_leaves_a_task_that_waits_alone() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-boot-waits").await;
        let kind = crate::models::AgentType::ClaudeCode;
        let conversation = seed_conversation(&db, folder_id, kind).await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        start_running(&db.conn, t.id, seq, conversation, "gone").await.unwrap();
        put_stop(&db, conversation, StopState::Waiting, None).await;

        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 0);
        assert!(!go_on_live(&db.conn, t.id, seq + 1, conversation, "new").await.unwrap());
        assert!(go_on_live(&db.conn, t.id, seq, conversation, "new").await.unwrap());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.connection_id.as_deref(), Some("new"));
        let gone = Some("gone");
        assert!(!fail_told_by(&db.conn, t.id, seq, gone, "agent_error", None).await.unwrap());

        conversation_stop_service::clear(&db.conn, conversation, None).await.unwrap();
        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 1);
        assert!(!go_on_live(&db.conn, t.id, seq, conversation, "late").await.unwrap());
    }

    /// #649: start, cancel, requeue, start again used to land the task in
    /// `canceled`. The requeue kept the conversation of the run the user had
    /// just stopped, and `launch_mode_for` reads exactly that column to pick
    /// `Retry` over `Fresh`, so the second start resumed the killed session
    /// instead of running the task, on a conversation row still recorded as
    /// `cancelled`, which the reconcile sweep then read as this generation's
    /// verdict. A requeue that starts over keeps the worktree and drops the
    /// session (the one that continues is pinned below).
    #[tokio::test]
    async fn a_requeue_drops_the_canceled_run_s_conversation() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-requeue-conversation").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        attach_worktree(&db.conn, t.id, folder_id, "main", "abc123", "task/t")
            .await
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 41, "c1").await.unwrap());
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert_eq!(
            get_model(&db.conn, t.id).await.unwrap().conversation_id,
            Some(41),
            "cancel keeps the link so the stopped run stays reachable"
        );

        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false)
            .await
            .unwrap());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Todo);
        assert_eq!(
            row.conversation_id, None,
            "a requeued task must start over, not resume the canceled session"
        );
        assert_eq!(
            row.worktree_folder_id,
            Some(folder_id),
            "the worktree is still reused"
        );
        // …and `started_at` outlives the requeue, unlike `finished_at` beside
        // it. `compose_prompt`'s fresh arm reads exactly this column to decide
        // whether to warn the new session that the worktree already holds an
        // earlier run's work: clearing it here for symmetry would silently send
        // a re-queued task back in reading like a first run.
        assert!(
            row.started_at.is_some(),
            "the fresh arm's 'this worktree is not empty' warning keys off it"
        );
        assert!(row.finished_at.is_none());

        // Retry (failed -> queued) is the path that DOES continue the same
        // session, and it is untouched.
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 42, "c2").await.unwrap());
        assert!(fail(
            &db.conn,
            t.id,
            &[WorkTaskStatus::Running],
            Some(seq),
            "agent_error",
            Some("boom".to_string()),
        )
        .await
        .unwrap());
        assert!(
            claim_for_run(&db.conn, t.id, WorkTaskStatus::Failed, "user")
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            get_model(&db.conn, t.id).await.unwrap().conversation_id,
            Some(42),
            "retry continues the same session"
        );
    }

    /// A plan must not outlive the task's stay in `todo`: cancel drops it, so
    /// a requeue weeks later cannot launch an agent at a time nobody remembers
    /// setting. And a claim — from any arm — invalidates the previous run's
    /// self-reported verdict, which the settle path reads as this generation's.
    #[tokio::test]
    async fn a_claim_or_a_cancel_consumes_the_plan_and_the_stale_verdict() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-schedule-stale").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        // Run once and let the agent report, then abandon it back to the board.
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c1").await.unwrap());
        assert!(set_verdict(&db.conn, t.id, seq, "blocked", Some("gave up"))
            .await
            .unwrap());
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false).await.unwrap());
        assert_eq!(
            get_model(&db.conn, t.id).await.unwrap().verdict.as_deref(),
            Some("blocked"),
            "requeue keeps the old report visible — the claim is what clears it"
        );

        // Plan it, then stop it: the plan goes with the cancel, and requeuing
        // must not bring it back.
        let now = Utc::now();
        assert!(set_schedule(&db.conn, t.id, Some(now + chrono::Duration::hours(1)))
            .await
            .unwrap());
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert!(get_model(&db.conn, t.id).await.unwrap().scheduled_at.is_none());
        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false).await.unwrap());
        assert!(get_model(&db.conn, t.id).await.unwrap().scheduled_at.is_none());

        // A due plan claims the task and clears the stale verdict with it.
        assert!(set_schedule(&db.conn, t.id, Some(now - chrono::Duration::minutes(1)))
            .await
            .unwrap());
        assert_eq!(
            claim_due_scheduled(&db.conn, now).await.unwrap(),
            vec![(t.id, folder_id)]
        );
        assert_eq!(get_model(&db.conn, t.id).await.unwrap().verdict, None);

        // The auto-process arm holds the same invariant.
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false).await.unwrap());
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c2").await.unwrap());
        assert!(set_verdict(&db.conn, t.id, seq, "blocked", None).await.unwrap());
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false).await.unwrap());
        assert_eq!(
            auto_claim_next(&db.conn, folder_id, 0).await.unwrap(),
            Some(t.id)
        );
        assert_eq!(get_model(&db.conn, t.id).await.unwrap().verdict, None);
    }

    #[tokio::test]
    async fn a_planned_task_is_skipped_by_bulk_starts_and_freed_by_an_explicit_one() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-schedule-bulk").await;
        let planned = create(&db.conn, draft(folder_id, "planned")).await.unwrap();
        let plain = create(&db.conn, draft(folder_id, "plain")).await.unwrap();
        assert!(
            set_schedule(&db.conn, planned.id, Some(Utc::now() + chrono::Duration::hours(3)))
                .await
                .unwrap()
        );

        // "Start all" and the auto-process arm both leave the plan alone —
        // `planned` is the board head, so this also proves the head lookup
        // skips it rather than stopping there.
        assert_eq!(list_todo_ids(&db.conn, folder_id).await.unwrap(), vec![plain.id]);
        assert_eq!(
            auto_claim_next(&db.conn, folder_id, 0).await.unwrap(),
            Some(plain.id)
        );
        assert_eq!(auto_claim_next(&db.conn, folder_id, 0).await.unwrap(), None);
        assert_eq!(
            get(&db.conn, planned.id).await.unwrap().status,
            WorkTaskStatus::Todo
        );

        // "Start all" claims through the unplanned-only CAS, so a plan set
        // between its list query and its claim is still honoured — the list is
        // only a snapshot, and a bulk button must not override an individual
        // plan just because it read the row a moment earlier.
        assert_eq!(
            claim_unplanned_for_run(&db.conn, planned.id, WorkTaskStatus::Todo, "user")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            get(&db.conn, planned.id).await.unwrap().status,
            WorkTaskStatus::Todo
        );

        // The task's own start button overrides the plan and consumes it.
        assert!(claim_for_run(&db.conn, planned.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .is_some());
        assert!(get(&db.conn, planned.id).await.unwrap().scheduled_at.is_none());
    }

    #[tokio::test]
    async fn agent_verdict_is_generation_guarded_and_cleared_on_claim() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-verdict").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c1").await.unwrap());

        // Wrong generation → rejected; current one records verdict + summary
        // (+ the agent_verdict event).
        assert!(!set_verdict(&db.conn, t.id, seq + 1, "success", None).await.unwrap());
        assert!(
            set_verdict(&db.conn, t.id, seq, "needs_review", Some("check the tests"))
                .await
                .unwrap()
        );
        let m = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(m.verdict.as_deref(), Some("needs_review"));
        assert_eq!(m.result_summary.as_deref(), Some("check the tests"));
        let events = list_events(&db.conn, t.id, 20).await.unwrap();
        assert!(events.iter().any(|e| e.kind == "agent_verdict"));

        // Settled tasks reject further reports; the next claim (a return from
        // review) invalidates the stale verdict.
        assert!(settle_review(&db.conn, t.id, seq, None, None).await.unwrap());
        assert!(!set_verdict(&db.conn, t.id, seq, "success", None).await.unwrap());
        claim_for_run(&db.conn, t.id, WorkTaskStatus::Review, "user")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(get_model(&db.conn, t.id).await.unwrap().verdict, None);
    }

    #[tokio::test]
    async fn stale_generation_events_are_no_ops() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-stale").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "conn-1").await.unwrap());

        // User cancels; a late TurnComplete for the old generation must be a
        // zero-side-effect no-op (the cancel-late-TurnComplete race).
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert!(!settle_review(&db.conn, t.id, seq, None, None).await.unwrap());
        assert!(!flip_awaiting(&db.conn, t.id, seq, true).await.unwrap());
        assert!(!fail(
            &db.conn,
            t.id,
            &[WorkTaskStatus::Running],
            Some(seq),
            "agent_error",
            None
        )
        .await
        .unwrap());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().status,
            WorkTaskStatus::Canceled
        );

        // Requeue resurrects it; the next claim bumps the generation.
        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false).await.unwrap());
        let seq2 = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(seq2, seq + 1);
    }

    /// The reason the user gave when stopping a task rides the `canceled`
    /// status event, which is what the drawer's timeline renders under the
    /// phase header. Blank input must leave the payload alone — an empty
    /// `reason` key would render as a stray empty line.
    #[tokio::test]
    async fn a_cancel_reason_rides_the_status_event() {
        async fn cancel_reason(conn: &DatabaseConnection, id: i32) -> Option<String> {
            list_events(conn, id, 100)
                .await
                .unwrap()
                .into_iter()
                .find(|e| {
                    e.kind == "status_changed"
                        && e.payload.as_ref().and_then(|p| p.get("to")).and_then(|v| v.as_str())
                            == Some("canceled")
                })
                .and_then(|e| e.payload)
                .and_then(|p| p.get("reason").and_then(|v| v.as_str()).map(str::to_string))
        }

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-cancel-reason").await;

        let told = create(&db.conn, draft(folder_id, "told")).await.unwrap();
        assert!(cancel(&db.conn, told.id, Some("  wrong approach  ")).await.unwrap());
        assert_eq!(
            cancel_reason(&db.conn, told.id).await.as_deref(),
            Some("wrong approach")
        );

        let blank = create(&db.conn, draft(folder_id, "blank")).await.unwrap();
        assert!(cancel(&db.conn, blank.id, Some("   ")).await.unwrap());
        assert_eq!(cancel_reason(&db.conn, blank.id).await, None);

        let silent = create(&db.conn, draft(folder_id, "silent")).await.unwrap();
        assert!(cancel(&db.conn, silent.id, None).await.unwrap());
        assert_eq!(cancel_reason(&db.conn, silent.id).await, None);
    }

    #[tokio::test]
    async fn merge_lifecycle_is_cas_guarded_and_done_never_rolls_back() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-merge").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "conn-1").await.unwrap());
        assert!(settle_review(&db.conn, t.id, seq, Some("done".into()), Some((2, 10, 3)))
            .await
            .unwrap());

        let state = WorkTaskMergeState {
            pre_merge_head: "abc123".into(),
            message: "feat: t".into(),
            strategy: "squash".into(),
            delete_worktree: true,
            auto_message: false,
            ..Default::default()
        };
        // The merge is a fresh agent generation: begin bumps run_seq and
        // clears the run-scoped fields.
        let merge_seq = begin_merge(&db.conn, t.id, &state, seq, false, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(merge_seq, seq + 1);
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert!(row.connection_id.is_none());
        assert!(row.verdict.is_none());
        // Double begin loses (already merging) — merge idempotency.
        assert!(begin_merge(&db.conn, t.id, &state, seq, false, None)
            .await
            .unwrap()
            .is_none());
        // Cancel is refused while merging.
        assert!(!cancel(&db.conn, t.id, None).await.unwrap());

        assert!(merge_landed(&db.conn, t.id, "def456").await.unwrap());
        // A second landing (event vs recovery race) is a no-op.
        assert!(!merge_landed(&db.conn, t.id, "zzz").await.unwrap());
        // And nothing can pull a done task back to review.
        assert!(!merge_back_to_review(&db.conn, t.id, None, None, None).await.unwrap());

        let got = get(&db.conn, t.id).await.unwrap();
        assert_eq!(got.status, WorkTaskStatus::Done);
        assert_eq!(got.merge_commit.as_deref(), Some("def456"));

        // Cleanup failure keeps done, only flags cleanup_state.
        set_cleanup_state(&db.conn, t.id, true, Some("worktree remove failed".into()))
            .await
            .unwrap();
        let got = get(&db.conn, t.id).await.unwrap();
        assert_eq!(got.status, WorkTaskStatus::Done);
        assert_eq!(got.cleanup_state.as_deref(), Some("failed"));
    }

    /// `done` no longer means one thing, so every writer of it has to say
    /// which ending this was — a NULL `completion_kind` on a fresh row would
    /// make the board guess again.
    #[tokio::test]
    async fn each_ending_records_how_the_task_finished() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-endings").await;

        let landed = reviewed(&db, folder_id, "merged one").await;
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            strategy: "squash".into(),
            ..Default::default()
        };
        begin_merge(&db.conn, landed.0, &state, landed.1, false, None)
            .await
            .unwrap()
            .unwrap();
        assert!(merge_landed(&db.conn, landed.0, "def456").await.unwrap());
        assert_eq!(
            get(&db.conn, landed.0).await.unwrap().completion_kind.as_deref(),
            Some(COMPLETION_MERGED)
        );

        let accepted = reviewed(&db, folder_id, "nothing to land").await;
        assert!(complete_without_merge(&db.conn, accepted.0, "no changes")
            .await
            .unwrap());
        assert_eq!(
            get(&db.conn, accepted.0).await.unwrap().completion_kind.as_deref(),
            Some(COMPLETION_ACCEPTED_WITHOUT_MERGE)
        );
    }

    /// A delivery's whole lifecycle at the service layer: the CAS that starts
    /// it, what it keeps and clears, and the settle that records the pull
    /// request on the row the issue list reads back.
    #[tokio::test]
    async fn a_delivery_starts_settles_and_binds_to_its_own_generation() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-deliver").await;
        let (id, seq) = reviewed(&db, folder_id, "deliver me").await;

        let state = WorkTaskMergeState {
            op: WorkTaskMergeOp::DeliverPr,
            remote_branch: Some("task/1".into()),
            expected_head: Some("abc123".into()),
            ..Default::default()
        };
        let deliver_seq = begin_delivery(&db.conn, id, &state, seq)
            .await
            .unwrap()
            .expect("CAS");
        assert_eq!(deliver_seq, seq + 1, "a delivery is its own generation");
        let row = get_model(&db.conn, id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Merging);
        assert!(row.connection_id.is_none(), "recovery must not see a live session");
        assert_eq!(
            row.verdict.as_deref(),
            Some("success"),
            "no new agent runs, so the review badge stays"
        );
        // Cancel is refused while merging — a delivery inherits that.
        assert!(!cancel(&db.conn, id, None).await.unwrap());
        // Double begin loses: the row is no longer in review.
        assert!(begin_delivery(&db.conn, id, &state, seq).await.unwrap().is_none());

        let meta = r#"{"provider":"github","result_pr":"https://x/pull/9"}"#;
        // A settle bound to the WRONG generation must miss, or a recovery pass
        // racing a live delivery could settle a run that already moved on.
        assert!(!complete_delivered(
            &db.conn,
            id,
            seq,
            "https://x/pull/9",
            DeliveryRecord::SourceMeta(meta)
        )
        .await
        .unwrap());
        assert!(complete_delivered(
            &db.conn,
            id,
            deliver_seq,
            "https://x/pull/9",
            DeliveryRecord::SourceMeta(meta)
        )
        .await
        .unwrap());

        let done = get_model(&db.conn, id).await.unwrap();
        assert_eq!(done.status, WorkTaskStatus::Done);
        assert_eq!(done.completion_kind.as_deref(), Some(COMPLETION_DELIVERED_PR));
        assert_eq!(done.source_meta.as_deref(), Some(meta));
        assert!(done.merge_state.is_none(), "the intent is spent");
        assert!(done.finished_at.is_some());
        // A second settle (event vs recovery race) is a no-op, and nothing
        // pulls a delivered task back to review.
        assert!(!complete_delivered(
            &db.conn,
            id,
            deliver_seq,
            "https://x/pull/9",
            DeliveryRecord::SourceMeta(meta)
        )
        .await
        .unwrap());
        assert!(!merge_back_to_review(&db.conn, id, None, None, None)
            .await
            .unwrap());
        assert!(!merge_back_to_review(&db.conn, id, None, None, None).await.unwrap());
    }

    /// A delivery asked NOT to finish the task settles back to review: the
    /// pull request lands in the record the caller named — the delivery
    /// column for a task without provenance, nothing else touched — and the
    /// settle binds to its own generation exactly like the `done` one.
    #[tokio::test]
    async fn a_delivery_kept_in_review_records_its_pull_request_and_stays_reviewable() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-deliver-keep").await;
        let (id, seq) = reviewed(&db, folder_id, "deliver, keep reviewing").await;
        let state = WorkTaskMergeState {
            op: WorkTaskMergeOp::DeliverPr,
            remote_branch: Some("task/1".into()),
            expected_head: Some("abc123".into()),
            keep_in_review: true,
            ..Default::default()
        };
        let deliver_seq = begin_delivery(&db.conn, id, &state, seq)
            .await
            .unwrap()
            .expect("CAS");

        let delivery = r#"{"provider":"github","pr_url":"https://x/pull/9","pr_number":9}"#;
        assert!(
            !delivered_to_review(
                &db.conn,
                id,
                seq,
                "https://x/pull/9",
                DeliveryRecord::Delivery(delivery)
            )
            .await
            .unwrap(),
            "a settle bound to the wrong generation misses"
        );
        assert!(delivered_to_review(
            &db.conn,
            id,
            deliver_seq,
            "https://x/pull/9",
            DeliveryRecord::Delivery(delivery)
        )
        .await
        .unwrap());

        let row = get_model(&db.conn, id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Review);
        assert_eq!(row.delivery.as_deref(), Some(delivery));
        assert!(
            row.source_meta.is_none(),
            "a local task grows no provenance"
        );
        assert!(row.completion_kind.is_none(), "it did not finish");
        assert!(row.finished_at.is_none());
        assert!(row.merge_state.is_none(), "the intent is spent");
        assert!(row.last_error.is_none(), "nothing failed");
        assert_eq!(
            row.run_seq, deliver_seq,
            "the next acceptance binds to this generation"
        );
        // Reviewable as ever: the next delivery starts from here.
        assert!(begin_delivery(&db.conn, id, &state, deliver_seq)
            .await
            .unwrap()
            .is_some());
    }

    /// Run a fresh task all the way to `review` — the state every acceptance
    /// path starts from.
    async fn reviewed(
        db: &crate::db::AppDatabase,
        folder_id: i32,
        title: &str,
    ) -> (i32, i32) {
        let t = create(&db.conn, draft(folder_id, title)).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c").await.unwrap());
        // Stamped while the run is still live (that is the only window
        // `set_verdict` accepts), so the review badge is present for the
        // acceptance paths to preserve or clear.
        assert!(set_verdict(&db.conn, t.id, seq, "success", Some("done"))
            .await
            .unwrap());
        assert!(settle_review(&db.conn, t.id, seq, None, None).await.unwrap());
        (t.id, seq)
    }

    #[tokio::test]
    async fn merge_conflict_returns_to_review() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-conflict").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c").await.unwrap());
        assert!(settle_review(&db.conn, t.id, seq, None, None).await.unwrap());
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: "m".into(),
            strategy: "squash".into(),
            delete_worktree: false,
            auto_message: false,
            ..Default::default()
        };
        assert!(begin_merge(&db.conn, t.id, &state, seq, false, None)
            .await
            .unwrap()
            .is_some());
        assert!(merge_back_to_review(&db.conn, t.id, None, Some("conflict".into()),
            Some(vec!["a.rs".into()])
        )
        .await
        .unwrap());
        let got = get(&db.conn, t.id).await.unwrap();
        assert_eq!(got.status, WorkTaskStatus::Review);
        assert_eq!(got.last_error.as_deref(), Some("conflict"));
        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        assert!(events.iter().any(|e| e.kind == "merge_conflict"));
    }

    /// The auto-merge bookkeeping: a refused dispatch leaves its banner on the
    /// review row (generation-guarded, and the stop that keeps auto-merge from
    /// retrying a hopeless dispatch forever), and a dispatched auto merge
    /// records "auto" as the actor who pulled the trigger.
    #[tokio::test]
    async fn auto_merge_marks_actor_and_banners_refused_dispatches() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-auto").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        // Not in review yet — nothing to banner.
        assert!(!set_review_error(&db.conn, t.id, 0, "early").await.unwrap());

        let seq = to_review(&db, t.id).await;
        // Stale generation writes nothing; the current one lands on the row.
        assert!(!set_review_error(&db.conn, t.id, seq + 1, "stale").await.unwrap());
        assert!(set_review_error(&db.conn, t.id, seq, "wrong branch").await.unwrap());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().last_error.as_deref(),
            Some("wrong branch")
        );

        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: String::new(),
            strategy: "squash".into(),
            delete_worktree: true,
            auto_message: true,
            ..Default::default()
        };
        // An unattended dispatch never clears a banner — the failed row waits
        // for a human (the no-auto-retry latch) …
        assert!(begin_merge(&db.conn, t.id, &state, seq, true, None)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().last_error.as_deref(),
            Some("wrong branch")
        );
        // … while a user dispatch is exactly that human: retry allowed, and
        // the fresh merge starts with a fresh slate.
        assert!(begin_merge(&db.conn, t.id, &state, seq, false, None)
            .await
            .unwrap()
            .is_some());
        assert!(get(&db.conn, t.id).await.unwrap().last_error.is_none());

        // Back in clean review for the unattended path proper.
        assert!(merge_back_to_review(&db.conn, t.id, None, None, None).await.unwrap());
        assert!(begin_merge(&db.conn, t.id, &state, seq + 1, true, None)
            .await
            .unwrap()
            .is_some());
        // The timeline knows the engine, not the user, started this one.
        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        let auto_attempt = events
            .iter()
            .find(|e| e.kind == "merge_attempt" && e.actor == "auto")
            .expect("auto merge attempt event");
        assert_eq!(
            auto_attempt
                .payload
                .as_ref()
                .and_then(|p| p.get("auto"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(events.iter().any(|e| {
            e.kind == "status_changed"
                && e.payload.as_ref().and_then(|p| p.get("to")).and_then(|v| v.as_str())
                    == Some("merging")
                && e.payload
                    .as_ref()
                    .and_then(|p| p.get("reason"))
                    .and_then(|v| v.as_str())
                    == Some("started by auto-merge")
        }));
        // A banner cannot land on a row that already left review.
        assert!(!set_review_error(&db.conn, t.id, seq, "late").await.unwrap());
    }

    /// The lock-wait race of the no-auto-retry invariant: two unattended
    /// sweeps pick the same review generation, the first dispatch fails after
    /// bumping it, and the second — queued on the folder lock with the
    /// pre-failure snapshot — must not redispatch. Its stale generation
    /// misses the CAS, and even a fresh re-listing is stopped by the banner;
    /// only a user dispatch reopens the row.
    #[tokio::test]
    async fn auto_merge_never_retries_a_failed_generation() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-auto-retry").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: String::new(),
            strategy: "squash".into(),
            delete_worktree: true,
            auto_message: true,
            ..Default::default()
        };

        // Sweep A dispatches generation `seq` and its launch fails: back to
        // review with the banner on, generation now `seq + 1`.
        assert!(begin_merge(&db.conn, t.id, &state, seq, true, None)
            .await
            .unwrap()
            .is_some());
        assert!(
            merge_back_to_review(&db.conn, t.id, None, Some("launch failed".into()), None)
                .await
                .unwrap()
        );

        // Sweep B, dispatched against the pre-failure snapshot: stale
        // generation, CAS miss.
        assert!(begin_merge(&db.conn, t.id, &state, seq, true, None)
            .await
            .unwrap()
            .is_none());
        // A later sweep re-lists and sees the current generation — the banner
        // still blocks any unattended dispatch.
        assert!(begin_merge(&db.conn, t.id, &state, seq + 1, true, None)
            .await
            .unwrap()
            .is_none());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Review);
        assert_eq!(row.last_error.as_deref(), Some("launch failed"));
        // Exactly one merge attempt made the timeline.
        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        assert_eq!(
            events.iter().filter(|e| e.kind == "merge_attempt").count(),
            1
        );

        // The human path stays open: a user dispatch on the current
        // generation retries and clears the banner.
        assert!(begin_merge(&db.conn, t.id, &state, seq + 1, false, None)
            .await
            .unwrap()
            .is_some());
        assert!(get(&db.conn, t.id).await.unwrap().last_error.is_none());
    }

    /// The parked column is the ONLY carrier of the user's extra merge
    /// instructions between the dialog and the pump's later dispatch — a drop
    /// anywhere along park → column → parse → wire loses what they asked for
    /// with no trace on the card or the timeline.
    #[tokio::test]
    async fn a_queued_merge_carries_the_users_extra_instructions() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-merge-extra").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;

        let intent = WorkTaskQueuedMerge {
            message: None,
            delete_worktree: true,
            instructions: Some("prefer ours on conflict".into()),
            queued_at: Utc::now(),
        };
        assert!(queue_merge(&db.conn, t.id, &intent, seq, None).await.unwrap());

        let raw = get_model(&db.conn, t.id)
            .await
            .unwrap()
            .pending_merge
            .expect("parked");
        assert_eq!(
            queued_merge(Some(raw.as_str()))
                .expect("parses")
                .instructions
                .as_deref(),
            Some("prefer ours on conflict"),
            "this is what the pump replays into the merge generation"
        );
        assert_eq!(
            get(&db.conn, t.id)
                .await
                .unwrap()
                .merge_queued
                .expect("on the wire")
                .instructions
                .as_deref(),
            Some("prefer ours on conflict"),
            "reopening the dialog has to show what is parked"
        );

        // An intent WITHOUT them serializes exactly as it did before the field
        // existed. The queue CASes on this column's RAW text, so a key that
        // appeared out of nowhere would make every merge parked before the
        // upgrade miss its own claim.
        let bare = WorkTaskQueuedMerge {
            instructions: None,
            ..intent
        };
        assert!(!serde_json::to_string(&bare).unwrap().contains("instructions"));
        // …and the mirror: a row parked before the upgrade still parses.
        assert!(queued_merge(Some(
            r#"{"message":null,"delete_worktree":true,"queued_at":"2026-08-01T00:30:00Z"}"#
        ))
        .expect("legacy intent parses")
        .instructions
        .is_none());
    }

    /// The merge queue's row-level contract: an intent only lands on the exact
    /// review generation the caller validated, it survives on the row until
    /// something spends it, and a dispatch (from the pump or from a click that
    /// found the slot free) consumes it.
    #[tokio::test]
    async fn a_queued_merge_is_generation_bound_and_spent_by_the_dispatch() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-merge-queue").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        let intent = WorkTaskQueuedMerge {
            message: Some("feat: land it".into()),
            delete_worktree: true,
            instructions: None,
            queued_at: Utc::now(),
        };
        // Not in review yet — nothing to queue on.
        assert!(!queue_merge(&db.conn, t.id, &intent, 0, None).await.unwrap());

        let seq = to_review(&db, t.id).await;
        // A banner from an earlier refusal is what the user is answering by
        // clicking merge again; queuing clears it.
        assert!(set_review_error(&db.conn, t.id, seq, "wrong branch").await.unwrap());
        // A stale generation misses, the current one lands.
        assert!(!queue_merge(&db.conn, t.id, &intent, seq + 1, None).await.unwrap());
        assert!(queue_merge(&db.conn, t.id, &intent, seq, None).await.unwrap());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert!(row.last_error.is_none());
        assert_eq!(row.status, WorkTaskStatus::Review);
        let parked = queued_merge(row.pending_merge.as_deref()).expect("intent parked");
        assert_eq!(parked.message.as_deref(), Some("feat: land it"));
        assert!(parked.delete_worktree);
        let on_wire = get(&db.conn, t.id).await.unwrap().merge_queued.expect("on the wire");
        assert_eq!(on_wire.queued_at, parked.queued_at);
        // The options ride along, so reopening the dialog can show what is
        // parked instead of quietly replacing it with the defaults.
        assert_eq!(on_wire.message.as_deref(), Some("feat: land it"));
        assert!(on_wire.delete_worktree);

        // Re-queuing with new options is an edit of the same place in line —
        // the engine passes the original instant back in.
        let edited = WorkTaskQueuedMerge {
            message: None,
            delete_worktree: false,
            instructions: None,
            queued_at: parked.queued_at,
        };
        assert!(queue_merge(&db.conn, t.id, &edited, seq, None).await.unwrap());
        let row = get_model(&db.conn, t.id).await.unwrap();
        let parked = queued_merge(row.pending_merge.as_deref()).unwrap();
        assert_eq!(parked.queued_at, edited.queued_at);
        assert!(parked.message.is_none());

        // The dispatch spends it: the row must not carry an intent the pump
        // could dispatch a second time.
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: String::new(),
            strategy: "squash".into(),
            delete_worktree: false,
            auto_message: true,
            ..Default::default()
        };
        assert!(begin_merge(&db.conn, t.id, &state, seq, false, None)
            .await
            .unwrap()
            .is_some());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Merging);
        assert!(row.pending_merge.is_none());
        assert!(get(&db.conn, t.id).await.unwrap().merge_queued.is_none());
        assert_eq!(
            list_events(&db.conn, t.id, 100)
                .await
                .unwrap()
                .iter()
                .filter(|e| e.kind == "merge_queued")
                .count(),
            2
        );
    }

    /// The pump scans the queue, then spends real time on it — a worktree
    /// stat, the folder git lock, three git subprocesses — before the CAS that
    /// spends the intent. A user can withdraw or edit the merge anywhere in
    /// that window WITHOUT moving `run_seq`, so the intent itself is the token:
    /// every write the pump makes demands the column still equal what it
    /// scanned. Without this, a withdrawn merge still landed on the base
    /// branch, and a refusal could delete an edit made a moment earlier.
    #[tokio::test]
    async fn a_queued_dispatch_loses_to_a_withdrawal_or_an_edit_under_it() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-merge-queue-race").await;
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: String::new(),
            strategy: "squash".into(),
            delete_worktree: true,
            auto_message: true,
            ..Default::default()
        };
        let intent = |secs: i64| WorkTaskQueuedMerge {
            message: Some(format!("feat: land it {secs}")),
            delete_worktree: true,
            instructions: None,
            queued_at: chrono::DateTime::from_timestamp(1_800_000_000 + secs, 0)
                .expect("valid instant"),
        };
        /// What the pump scanned: the row's raw column value.
        async fn scanned(db: &crate::db::AppDatabase, id: i32) -> String {
            get_model(&db.conn, id)
                .await
                .unwrap()
                .pending_merge
                .expect("intent parked")
        }

        // Withdrawn under the pump: the dispatch must miss, and the task must
        // stay in review rather than land a merge nobody wants anymore.
        let withdrawn = create(&db.conn, draft(folder_id, "withdrawn")).await.unwrap();
        let seq = to_review(&db, withdrawn.id).await;
        assert!(queue_merge(&db.conn, withdrawn.id, &intent(1), seq, None)
            .await
            .unwrap());
        let claim = scanned(&db, withdrawn.id).await;
        assert!(unqueue_merge(&db.conn, withdrawn.id).await.unwrap());
        assert!(
            begin_merge(&db.conn, withdrawn.id, &state, seq, false, Some(&claim))
                .await
                .unwrap()
                .is_none(),
            "a withdrawn merge must not dispatch"
        );
        assert_eq!(
            get_model(&db.conn, withdrawn.id).await.unwrap().status,
            WorkTaskStatus::Review
        );

        // Edited under the pump: same miss, and the edit survives untouched —
        // the next pump picks it up.
        let edited = create(&db.conn, draft(folder_id, "edited")).await.unwrap();
        let seq = to_review(&db, edited.id).await;
        assert!(queue_merge(&db.conn, edited.id, &intent(1), seq, None)
            .await
            .unwrap());
        let claim = scanned(&db, edited.id).await;
        assert!(queue_merge(&db.conn, edited.id, &intent(2), seq, None)
            .await
            .unwrap());
        assert!(
            begin_merge(&db.conn, edited.id, &state, seq, false, Some(&claim))
                .await
                .unwrap()
                .is_none(),
            "the superseded intent must not dispatch"
        );
        // A re-park of the stale intent (the slot got taken first) must not
        // revert the edit either …
        assert!(
            !queue_merge(&db.conn, edited.id, &intent(1), seq, Some(&claim))
                .await
                .unwrap(),
            "the pump must not re-park an intent the user replaced"
        );
        // … and the refusal path must not sweep up the newer request.
        assert!(!clear_queued_merge(&db.conn, edited.id, &claim).await.unwrap());
        let parked = queued_merge(
            get_model(&db.conn, edited.id)
                .await
                .unwrap()
                .pending_merge
                .as_deref(),
        )
        .expect("the edit survives");
        assert_eq!(parked.message.as_deref(), Some("feat: land it 2"));

        // The auto sweep decides its eligibility from a snapshot taken before
        // the folder lock, so the CAS has to hold the line: a merge queued
        // while the sweep worked must not be landed — and silently cleared —
        // with the unattended defaults.
        let raced = create(&db.conn, draft(folder_id, "raced")).await.unwrap();
        let seq = to_review(&db, raced.id).await;
        assert!(queue_merge(&db.conn, raced.id, &intent(4), seq, None)
            .await
            .unwrap());
        assert!(
            begin_merge(&db.conn, raced.id, &state, seq, true, None)
                .await
                .unwrap()
                .is_none(),
            "an unattended dispatch must not take a row the user queued"
        );
        let row = get_model(&db.conn, raced.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Review);
        assert!(row.pending_merge.is_some(), "the user's intent survives");
        // The queue's own dispatch still lands it, with the user's options.
        let claim = scanned(&db, raced.id).await;
        assert!(
            begin_merge(&db.conn, raced.id, &state, seq, false, Some(&claim))
                .await
                .unwrap()
                .is_some()
        );

        // The uncontested path still works: the intent the pump scanned is the
        // one on the row, so it dispatches.
        let clean = create(&db.conn, draft(folder_id, "clean")).await.unwrap();
        let seq = to_review(&db, clean.id).await;
        assert!(queue_merge(&db.conn, clean.id, &intent(3), seq, None)
            .await
            .unwrap());
        let claim = scanned(&db, clean.id).await;
        assert!(begin_merge(&db.conn, clean.id, &state, seq, false, Some(&claim))
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            get_model(&db.conn, clean.id).await.unwrap().status,
            WorkTaskStatus::Merging
        );
    }

    /// Withdrawing a queued merge: only from review, only when something is
    /// actually queued (so a withdrawal that lost the race to the pump reports
    /// the miss), and the engine's silent variant leaves no timeline entry.
    #[tokio::test]
    async fn unqueue_merge_is_guarded_and_the_silent_clear_is_not() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-merge-unqueue").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;

        // Nothing queued yet.
        assert!(!unqueue_merge(&db.conn, t.id).await.unwrap());

        let intent = WorkTaskQueuedMerge {
            message: None,
            delete_worktree: true,
            instructions: None,
            queued_at: Utc::now(),
        };
        assert!(queue_merge(&db.conn, t.id, &intent, seq, None).await.unwrap());
        assert!(unqueue_merge(&db.conn, t.id).await.unwrap());
        assert!(get_model(&db.conn, t.id)
            .await
            .unwrap()
            .pending_merge
            .is_none());
        // Twice is a miss, not a second withdrawal.
        assert!(!unqueue_merge(&db.conn, t.id).await.unwrap());
        assert_eq!(
            list_events(&db.conn, t.id, 100)
                .await
                .unwrap()
                .iter()
                .filter(|e| e.kind == "user_action"
                    && e.payload
                        .as_ref()
                        .and_then(|p| p.get("action"))
                        .and_then(|v| v.as_str())
                        == Some("unqueue_merge"))
                .count(),
            1
        );

        // The engine's refusal path clears without a timeline entry — the
        // reason it writes on the row is what the user reads — and only when
        // the row still holds the exact intent being refused.
        assert!(queue_merge(&db.conn, t.id, &intent, seq, None).await.unwrap());
        let parked = get_model(&db.conn, t.id)
            .await
            .unwrap()
            .pending_merge
            .expect("intent parked");
        assert!(!clear_queued_merge(&db.conn, t.id, "{\"stale\":true}")
            .await
            .unwrap());
        assert!(get_model(&db.conn, t.id)
            .await
            .unwrap()
            .pending_merge
            .is_some());
        assert!(clear_queued_merge(&db.conn, t.id, &parked).await.unwrap());
        assert!(get_model(&db.conn, t.id)
            .await
            .unwrap()
            .pending_merge
            .is_none());
        assert_eq!(
            list_events(&db.conn, t.id, 100)
                .await
                .unwrap()
                .iter()
                .filter(|e| e.kind == "user_action"
                    && e.payload
                        .as_ref()
                        .and_then(|p| p.get("action"))
                        .and_then(|v| v.as_str())
                        == Some("unqueue_merge"))
                .count(),
            1
        );
    }

    /// A task that leaves review by any door drops its place in the merge
    /// queue with it — a follow-up, a stop, or an outright completion must not
    /// leave an intent the pump would later dispatch.
    #[tokio::test]
    async fn leaving_review_drops_the_queued_merge() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-merge-queue-exit").await;
        let intent = WorkTaskQueuedMerge {
            message: None,
            delete_worktree: true,
            instructions: None,
            queued_at: Utc::now(),
        };

        // Follow-up (claim for a new run).
        let followed = create(&db.conn, draft(folder_id, "followed")).await.unwrap();
        let seq = to_review(&db, followed.id).await;
        assert!(queue_merge(&db.conn, followed.id, &intent, seq, None).await.unwrap());
        assert!(claim_for_run(&db.conn, followed.id, WorkTaskStatus::Review, "user")
            .await
            .unwrap()
            .is_some());
        assert!(get_model(&db.conn, followed.id)
            .await
            .unwrap()
            .pending_merge
            .is_none());

        // Stopped.
        let stopped = create(&db.conn, draft(folder_id, "stopped")).await.unwrap();
        let seq = to_review(&db, stopped.id).await;
        assert!(queue_merge(&db.conn, stopped.id, &intent, seq, None).await.unwrap());
        assert!(cancel(&db.conn, stopped.id, None).await.unwrap());
        assert!(get_model(&db.conn, stopped.id)
            .await
            .unwrap()
            .pending_merge
            .is_none());

        // Accepted with nothing to land.
        let finished = create(&db.conn, draft(folder_id, "finished")).await.unwrap();
        let seq = to_review(&db, finished.id).await;
        assert!(queue_merge(&db.conn, finished.id, &intent, seq, None).await.unwrap());
        assert!(complete_without_merge(&db.conn, finished.id, "nothing to merge")
            .await
            .unwrap());
        assert!(get_model(&db.conn, finished.id)
            .await
            .unwrap()
            .pending_merge
            .is_none());
    }

    /// A task that changed nothing finishes without a merge commit — from
    /// review only, and once.
    #[tokio::test]
    async fn complete_without_merge_lands_done_from_review_only() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-complete").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        // A todo task is not up for acceptance.
        assert!(!complete_without_merge(&db.conn, t.id, "no changes")
            .await
            .unwrap());

        let seq = to_review(&db, t.id).await;
        // A refused merge leaves its banner on the review row; finishing the
        // task on purpose must not carry that error into Done.
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: "m".into(),
            strategy: "squash".into(),
            delete_worktree: false,
            auto_message: false,
            ..Default::default()
        };
        assert!(begin_merge(&db.conn, t.id, &state, seq, false, None)
            .await
            .unwrap()
            .is_some());
        assert!(merge_back_to_review(&db.conn, t.id, None, Some("nope".into()), None)
            .await
            .unwrap());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().last_error.as_deref(),
            Some("nope")
        );

        assert!(complete_without_merge(&db.conn, t.id, "no changes")
            .await
            .unwrap());
        let got = get(&db.conn, t.id).await.unwrap();
        assert_eq!(got.status, WorkTaskStatus::Done);
        // Nothing was merged, so nothing points at a merge commit.
        assert!(got.merge_commit.is_none());
        assert!(got.finished_at.is_some());
        assert!(got.last_error.is_none());

        // Terminal: a second acceptance and a late merge settle are no-ops.
        assert!(!complete_without_merge(&db.conn, t.id, "no changes")
            .await
            .unwrap());
        assert!(!merge_landed(&db.conn, t.id, "abc").await.unwrap());
        assert_eq!(
            get(&db.conn, t.id).await.unwrap().status,
            WorkTaskStatus::Done
        );

        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        let settle = events
            .iter()
            .rfind(|e| e.kind == "status_changed")
            .expect("status change");
        assert_eq!(
            settle.payload.as_ref().and_then(|p| p.get("to")).and_then(|v| v.as_str()),
            Some("done")
        );
        // The caller's reason is what the timeline shows under the header.
        assert_eq!(
            settle
                .payload
                .as_ref()
                .and_then(|p| p.get("reason"))
                .and_then(|v| v.as_str()),
            Some("no changes")
        );
    }

    #[tokio::test]
    async fn boot_reconcile_interrupts_active_but_not_merging() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-boot").await;

        let queued = create(&db.conn, draft(folder_id, "q")).await.unwrap();
        claim_for_run(&db.conn, queued.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap();

        let running = create(&db.conn, draft(folder_id, "r")).await.unwrap();
        let seq = claim_for_run(&db.conn, running.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        start_running(&db.conn, running.id, seq, 1, "c").await.unwrap();

        let merging = create(&db.conn, draft(folder_id, "m")).await.unwrap();
        let seq = claim_for_run(&db.conn, merging.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        start_running(&db.conn, merging.id, seq, 2, "c2").await.unwrap();
        settle_review(&db.conn, merging.id, seq, None, None).await.unwrap();
        begin_merge(
            &db.conn,
            merging.id,
            &WorkTaskMergeState {
                pre_merge_head: "abc".into(),
                message: "m".into(),
                strategy: "squash".into(),
                delete_worktree: false,
                auto_message: false,
                ..Default::default()
            },
            seq,
            false,
            None,
        )
        .await
        .unwrap();

        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 2);
        // Idempotent: a second sweep finds nothing.
        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 0);

        let q = get(&db.conn, queued.id).await.unwrap();
        assert_eq!(q.status, WorkTaskStatus::Failed);
        assert_eq!(q.failure_reason.as_deref(), Some("interrupted"));
        // The interrupted queued task retries idempotently: failed → queued.
        assert!(claim_for_run(&db.conn, queued.id, WorkTaskStatus::Failed, "user")
            .await
            .unwrap()
            .is_some());

        // Merging is exempt — its recovery goes through git truth.
        assert_eq!(
            get(&db.conn, merging.id).await.unwrap().status,
            WorkTaskStatus::Merging
        );
    }

    #[tokio::test]
    async fn counts_and_settings_roundtrip() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-counts").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        assert_eq!(attention_count(&db.conn).await.unwrap(), 0);
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        start_running(&db.conn, t.id, seq, 1, "c").await.unwrap();
        assert_eq!(active_launched_count(&db.conn, folder_id).await.unwrap(), 1);
        settle_review(&db.conn, t.id, seq, None, None).await.unwrap();
        assert_eq!(attention_count(&db.conn).await.unwrap(), 1);
        assert_eq!(active_launched_count(&db.conn, folder_id).await.unwrap(), 0);

        // Settings default → save → read back.
        let s = settings_get(&db.conn, folder_id).await.unwrap();
        assert_eq!(s.max_concurrent, 2);
        assert!(s.delete_worktree_default);
        assert!(!s.auto_process);
        assert!(s.stage_prompts.is_empty());
        let mut s2 = s;
        s2.max_concurrent = 0;
        s2.merge_strategy = "merge".into();
        s2.stage_prompts
            .insert("merge".into(), "Write the message in Chinese.".into());
        settings_set(&db.conn, folder_id, &s2).await.unwrap();
        let s3 = settings_get(&db.conn, folder_id).await.unwrap();
        assert_eq!(s3.max_concurrent, 0);
        assert_eq!(s3.merge_strategy, "merge");
        assert_eq!(
            s3.stage_prompts.get("merge").map(String::as_str),
            Some("Write the message in Chinese.")
        );
    }

    #[tokio::test]
    async fn effective_settings_fall_back_to_the_global_row_wholesale() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-global").await;

        // No rows anywhere → built-in defaults.
        let s = settings_get_effective(&db.conn, folder_id).await.unwrap();
        assert_eq!(s.max_concurrent, 2);

        // A global row applies to folders without their own settings.
        let global = WorkTaskFolderSettings {
            max_concurrent: 5,
            init_command: Some("pnpm install".into()),
            ..Default::default()
        };
        settings_set(&db.conn, GLOBAL_SETTINGS_FOLDER_ID, &global)
            .await
            .unwrap();
        let s = settings_get_effective(&db.conn, folder_id).await.unwrap();
        assert_eq!(s.max_concurrent, 5);
        assert_eq!(s.init_command.as_deref(), Some("pnpm install"));
        // The raw read is untouched by the fallback.
        assert_eq!(settings_get(&db.conn, folder_id).await.unwrap().max_concurrent, 2);

        // Saving the folder's own settings detaches it entirely — no
        // field-by-field merge.
        let own = WorkTaskFolderSettings {
            max_concurrent: 1,
            ..Default::default()
        };
        settings_set(&db.conn, folder_id, &own).await.unwrap();
        let s = settings_get_effective(&db.conn, folder_id).await.unwrap();
        assert_eq!(s.max_concurrent, 1);
        assert!(s.init_command.is_none());
    }

    #[tokio::test]
    async fn folders_with_todos_lists_distinct_live_folders() {
        let db = fresh_in_memory_db().await;
        let f1 = seed_folder(&db, "/tmp/wt-todos-1").await;
        let f2 = seed_folder(&db, "/tmp/wt-todos-2").await;
        create(&db.conn, draft(f1, "a")).await.unwrap();
        create(&db.conn, draft(f1, "b")).await.unwrap();
        let started = create(&db.conn, draft(f2, "c")).await.unwrap();
        assert_eq!(folders_with_todos(&db.conn).await.unwrap(), vec![f1, f2]);
        // A folder whose only task left todo drops out.
        claim_for_run(&db.conn, started.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap();
        assert_eq!(folders_with_todos(&db.conn).await.unwrap(), vec![f1]);
    }

    #[tokio::test]
    async fn delete_rules() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-del").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        // The guard is the point: a tombstone must not land on a row that was
        // claimed since the caller looked at it, or the run it just started
        // would outlive the row (worktree and agent process included).
        assert!(!soft_delete(&db.conn, t.id, WorkTaskStatus::Queued)
            .await
            .unwrap());
        assert_eq!(get(&db.conn, t.id).await.unwrap().status, WorkTaskStatus::Todo);

        assert!(soft_delete(&db.conn, t.id, WorkTaskStatus::Todo).await.unwrap());
        assert!(get(&db.conn, t.id).await.is_err());
        assert!(list(&db.conn, Some(folder_id)).await.unwrap().is_empty());
        // A second delete is a clean no-op rather than a second tombstone.
        assert!(!soft_delete(&db.conn, t.id, WorkTaskStatus::Todo).await.unwrap());
    }

    async fn put_stop(
        db: &crate::db::AppDatabase,
        conversation_id: i32,
        state: StopState,
        until: Option<chrono::DateTime<Utc>>,
    ) {
        let stop = conversation_stop_service::NewStop {
            conversation_id,
            attempt_id: "turn/1".into(),
            instance: "claude_code@work".parse().unwrap(),
            reason: codeg_protocol::agent::OutReason::UsageLimit,
            until,
            state,
            failure: None,
            input: None,
            evidence: None,
            owner: None,
            unattended: true,
        };
        conversation_stop_service::put(&db.conn, stop).await.unwrap();
    }

    /// Drive a claimed (queued) task all the way to running, the way a launch
    /// does: out of the queue into setup, then bound to its connection.
    async fn start_running(
        conn: &DatabaseConnection,
        id: i32,
        run_seq: i32,
        conversation_id: i32,
        connection_id: &str,
    ) -> Result<bool, DbError> {
        assert!(begin_setup(conn, id, run_seq).await?);
        mark_running(conn, id, run_seq, conversation_id, connection_id).await
    }

    /// Drive a task to review and return its current run_seq.
    async fn to_review(db: &crate::db::AppDatabase, id: i32) -> i32 {
        let seq = claim_for_run(&db.conn, id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, id, seq, 1, "c").await.unwrap());
        assert!(settle_review(&db.conn, id, seq, None, None).await.unwrap());
        seq
    }

    #[tokio::test]
    async fn preflight_is_generation_guarded_and_reset_by_claim_and_settle() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-preflight").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;

        let mut light = crate::models::WorkTaskPreflight {
            status: "running".into(),
            command: "tests".into(),
            exit_code: None,
            output_tail: None,
            run_id: None,
        };
        // Stale generation / wrong status writes are no-ops.
        assert!(!set_preflight(&db.conn, t.id, seq + 1, &light).await.unwrap());
        assert!(set_preflight(&db.conn, t.id, seq, &light).await.unwrap());
        light.status = "failed".into();
        light.exit_code = Some(2);
        light.output_tail = Some("boom".into());
        assert!(set_preflight(&db.conn, t.id, seq, &light).await.unwrap());
        let info = get(&db.conn, t.id).await.unwrap();
        assert_eq!(
            info.preflight.as_ref().and_then(|p| p.get("status")).and_then(|s| s.as_str()),
            Some("failed")
        );
        let events = list_events(&db.conn, t.id, 100).await.unwrap();
        assert!(events.iter().any(|e| e.kind == "preflight_result"));

        // A return claim wipes the stale light; the next settle starts clean
        // (and a slow old-generation finish can no longer write).
        let seq2 = claim_for_run(&db.conn, t.id, WorkTaskStatus::Review, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(get_model(&db.conn, t.id).await.unwrap().preflight.is_none());
        assert!(start_running(&db.conn, t.id, seq2, 1, "c2").await.unwrap());
        assert!(settle_review(&db.conn, t.id, seq2, None, None).await.unwrap());
        assert!(!set_preflight(&db.conn, t.id, seq, &light).await.unwrap());
        assert!(get_model(&db.conn, t.id).await.unwrap().preflight.is_none());
    }

    /// A run's verdict lands only on the `running` light that run wrote: a
    /// content refresh that cleared it, or a newer run that replaced it, makes
    /// the old run's finish a no-op — no stale verdict, no timeline entry.
    #[tokio::test]
    async fn a_preflight_verdict_needs_its_own_running_light() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-preflight-run").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;
        let running = |run: &str| crate::models::WorkTaskPreflight {
            status: "running".into(),
            command: "tests".into(),
            exit_code: None,
            output_tail: None,
            run_id: Some(run.into()),
        };
        let passed = |run: &str| crate::models::WorkTaskPreflight {
            status: "passed".into(),
            exit_code: Some(0),
            ..running(run)
        };
        let json = |p: &crate::models::WorkTaskPreflight| serde_json::to_string(p).unwrap();
        let verdicts = |events: Vec<crate::models::WorkTaskEventInfo>| {
            events
                .iter()
                .filter(|e| e.kind == "preflight_result")
                .count()
        };

        // Cleared by a content refresh while the run was going.
        assert!(set_preflight(&db.conn, t.id, seq, &running("a"))
            .await
            .unwrap());
        assert!(refresh_review_content(&db.conn, t.id, seq, (1, 1, 0), true)
            .await
            .unwrap());
        assert!(
            !finish_preflight(&db.conn, t.id, seq, &json(&running("a")), &passed("a"))
                .await
                .unwrap()
        );
        assert!(get_model(&db.conn, t.id).await.unwrap().preflight.is_none());

        // Replaced by a newer run: only the newer one's verdict lands.
        assert!(set_preflight(&db.conn, t.id, seq, &running("b"))
            .await
            .unwrap());
        assert!(set_preflight(&db.conn, t.id, seq, &running("c"))
            .await
            .unwrap());
        assert!(
            !finish_preflight(&db.conn, t.id, seq, &json(&running("b")), &passed("b"))
                .await
                .unwrap()
        );
        assert_eq!(verdicts(list_events(&db.conn, t.id, 100).await.unwrap()), 0);
        assert!(
            finish_preflight(&db.conn, t.id, seq, &json(&running("c")), &passed("c"))
                .await
                .unwrap()
        );
        let stored = get_model(&db.conn, t.id).await.unwrap().preflight.unwrap();
        assert_eq!(stored, json(&passed("c")));
        assert_eq!(verdicts(list_events(&db.conn, t.id, 100).await.unwrap()), 1);
    }

    /// The content refresh is bound to the generation it measured: a task
    /// that started another round meanwhile is not stamped. Without
    /// `invalidate_preflight` the light survives the counters.
    #[tokio::test]
    async fn a_content_refresh_is_generation_guarded() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-refresh-content").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;
        let light = crate::models::WorkTaskPreflight {
            status: "passed".into(),
            command: "tests".into(),
            exit_code: Some(0),
            output_tail: None,
            run_id: None,
        };
        assert!(set_preflight(&db.conn, t.id, seq, &light).await.unwrap());

        assert!(
            !refresh_review_content(&db.conn, t.id, seq + 1, (9, 9, 9), true)
                .await
                .unwrap()
        );
        assert!(
            refresh_review_content(&db.conn, t.id, seq, (2, 3, 4), false)
                .await
                .unwrap()
        );
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(
            (row.files_changed, row.additions, row.deletions),
            (Some(2), Some(3), Some(4))
        );
        assert!(row.preflight.is_some(), "kept when not asked to clear it");

        claim_for_run(&db.conn, t.id, WorkTaskStatus::Review, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(
            !refresh_review_content(&db.conn, t.id, seq, (5, 5, 5), true)
                .await
                .unwrap(),
            "a task that left review is its new round's to measure"
        );
    }

    #[tokio::test]
    async fn review_tasks_for_a_session_match_its_conversation_or_its_folder() {
        use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-session-match").await;
        let wt_a = seed_folder(&db, "/tmp/wt-session-match/a").await;
        let wt_b = seed_folder(&db, "/tmp/wt-session-match/b").await;
        let mut ids = Vec::new();
        for (conv, wt) in [
            (Some(11), Some(wt_a)),
            (Some(12), Some(wt_b)),
            (Some(13), None),
        ] {
            let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
            to_review(&db, t.id).await;
            let mut active = get_model(&db.conn, t.id).await.unwrap().into_active_model();
            active.conversation_id = Set(conv);
            active.worktree_folder_id = Set(wt);
            active.update(&db.conn).await.unwrap();
            ids.push(t.id);
        }
        let found = |conv, folder| {
            let conn = db.conn.clone();
            async move {
                list_review_tasks_for_session(&conn, conv, folder)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|t| t.id)
                    .collect::<Vec<_>>()
            }
        };

        assert_eq!(found(None, None).await, Vec::<i32>::new());
        assert_eq!(found(Some(12), None).await, vec![ids[1]]);
        assert_eq!(found(None, Some(wt_a)).await, vec![ids[0]]);
        // One task matching both ways is listed once; the OR also picks up a
        // second task through the other id.
        assert_eq!(found(Some(11), Some(wt_a)).await, vec![ids[0]]);
        assert_eq!(found(Some(13), Some(wt_b)).await, vec![ids[1], ids[2]]);

        // Only review rows.
        claim_for_run(&db.conn, ids[1], WorkTaskStatus::Review, "user")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found(Some(12), None).await, Vec::<i32>::new());
    }

    #[tokio::test]
    async fn archive_is_terminal_only_and_resurrection_unarchives() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-archive").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        // Active tasks cannot be archived.
        assert!(!set_archived(&db.conn, t.id, true).await.unwrap());

        // failed → archived leaves the attention badge…
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c").await.unwrap());
        assert!(fail(
            &db.conn,
            t.id,
            &[WorkTaskStatus::Running],
            Some(seq),
            "agent_error",
            None
        )
        .await
        .unwrap());
        assert_eq!(attention_count(&db.conn).await.unwrap(), 1);
        assert!(set_archived(&db.conn, t.id, true).await.unwrap());
        assert!(!set_archived(&db.conn, t.id, true).await.unwrap()); // already archived
        assert_eq!(attention_count(&db.conn).await.unwrap(), 0);
        assert!(get(&db.conn, t.id).await.unwrap().archived_at.is_some());

        // …a retry claim resurrects it out of the archive…
        assert!(claim_for_run(&db.conn, t.id, WorkTaskStatus::Failed, "user")
            .await
            .unwrap()
            .is_some());
        assert!(get(&db.conn, t.id).await.unwrap().archived_at.is_none());

        // …and so does requeueing an archived canceled task.
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        assert!(set_archived(&db.conn, t.id, true).await.unwrap());
        assert!(requeue_canceled(&db.conn, t.id, None, &[], false, false).await.unwrap());
        let row = get(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Todo);
        assert!(row.archived_at.is_none());

        // Explicit unarchive requires an archived row.
        assert!(!set_archived(&db.conn, t.id, false).await.unwrap());
    }

    /// The `user_action` names a task's timeline recorded, oldest first.
    async fn user_actions(db: &crate::db::AppDatabase, id: i32) -> Vec<String> {
        list_events(&db.conn, id, 500)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "user_action")
            .filter_map(|e| {
                e.payload
                    .and_then(|p| p.get("action").and_then(|a| a.as_str()).map(str::to_string))
            })
            .collect()
    }

    fn deferred(db_row: &work_task::Model) -> bool {
        db_row.deferred_at.is_some()
    }

    /// "Handle later": a reviewed or failed task leaves the attention badge
    /// without changing status, and comes back by hand. Everything else —
    /// a live run, a merge in flight, a finished task, an archived or
    /// merge-queued one — refuses the mark.
    #[tokio::test]
    async fn deferring_parks_a_settled_task_out_of_the_badge_and_back() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-defer").await;

        // Nothing to put aside before the task has run.
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        assert!(!set_deferred(&db.conn, t.id, true).await.unwrap());

        // A live run is answered or stopped, never parked out of sight.
        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, 1, "c").await.unwrap());
        assert!(!set_deferred(&db.conn, t.id, true).await.unwrap());
        assert!(flip_awaiting(&db.conn, t.id, seq, true).await.unwrap());
        assert!(!set_deferred(&db.conn, t.id, true).await.unwrap());
        assert!(flip_awaiting(&db.conn, t.id, seq, false).await.unwrap());

        // Reviewed: the badge counts it until it is put aside — and the status
        // is untouched, so every acceptance stays on offer.
        assert!(settle_review(&db.conn, t.id, seq, None, None)
            .await
            .unwrap());
        assert_eq!(attention_count(&db.conn).await.unwrap(), 1);
        assert!(set_deferred(&db.conn, t.id, true).await.unwrap());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Review);
        assert!(deferred(&row));
        assert!(get(&db.conn, t.id).await.unwrap().deferred_at.is_some());
        assert_eq!(attention_count(&db.conn).await.unwrap(), 0);
        // Once is enough; and the way back needs the mark to be there.
        assert!(!set_deferred(&db.conn, t.id, true).await.unwrap());
        assert!(set_deferred(&db.conn, t.id, false).await.unwrap());
        assert!(!deferred(&get_model(&db.conn, t.id).await.unwrap()));
        assert_eq!(attention_count(&db.conn).await.unwrap(), 1);
        assert!(!set_deferred(&db.conn, t.id, false).await.unwrap());
        assert_eq!(user_actions(&db, t.id).await, ["defer", "undefer"]);

        // Waiting in the merge queue is an acceptance already made.
        let intent = WorkTaskQueuedMerge {
            message: None,
            delete_worktree: true,
            instructions: None,
            queued_at: Utc::now(),
        };
        assert!(queue_merge(&db.conn, t.id, &intent, seq, None)
            .await
            .unwrap());
        assert!(!set_deferred(&db.conn, t.id, true).await.unwrap());
        assert!(unqueue_merge(&db.conn, t.id).await.unwrap());
        assert!(set_deferred(&db.conn, t.id, true).await.unwrap());

        // Failed: same deal. Archiving a deferred task keeps the mark (the way
        // back out of the archive is to where it was), but an archived task is
        // already put away and is not deferred on top.
        let f = create(&db.conn, draft(folder_id, "f")).await.unwrap();
        let fseq = claim_for_run(&db.conn, f.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, f.id, fseq, 2, "cf").await.unwrap());
        assert!(fail(
            &db.conn,
            f.id,
            &[WorkTaskStatus::Running],
            Some(fseq),
            "agent_error",
            None
        )
        .await
        .unwrap());
        assert_eq!(attention_count(&db.conn).await.unwrap(), 1);
        assert!(set_archived(&db.conn, f.id, true).await.unwrap());
        assert!(!set_deferred(&db.conn, f.id, true).await.unwrap());
        assert!(set_archived(&db.conn, f.id, false).await.unwrap());
        assert!(set_deferred(&db.conn, f.id, true).await.unwrap());
        assert_eq!(attention_count(&db.conn).await.unwrap(), 0);
        assert!(set_archived(&db.conn, f.id, true).await.unwrap());
        assert!(set_archived(&db.conn, f.id, false).await.unwrap());
        let row = get_model(&db.conn, f.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Failed);
        assert!(deferred(&row));
        assert_eq!(attention_count(&db.conn).await.unwrap(), 0);

        // Finished or stopped tasks have nothing left to handle.
        let d = create(&db.conn, draft(folder_id, "d")).await.unwrap();
        to_review(&db, d.id).await;
        assert!(complete_without_merge(&db.conn, d.id, "nothing to merge")
            .await
            .unwrap());
        assert!(!set_deferred(&db.conn, d.id, true).await.unwrap());
        let c = create(&db.conn, draft(folder_id, "c")).await.unwrap();
        assert!(cancel(&db.conn, c.id, None).await.unwrap());
        assert!(!set_deferred(&db.conn, c.id, true).await.unwrap());
    }

    /// A fresh task run to review and then put aside — returns (id, run_seq).
    async fn parked(db: &crate::db::AppDatabase, folder_id: i32, title: &str) -> (i32, i32) {
        let t = create(&db.conn, draft(folder_id, title)).await.unwrap();
        let seq = to_review(db, t.id).await;
        assert!(set_deferred(&db.conn, t.id, true).await.unwrap());
        (t.id, seq)
    }

    /// A deferred task is picked back up by HANDLING it, whichever way: every
    /// door out of review / failed takes the mark along, so the task that ran
    /// again — or bounced — lands back in "needs you" instead of the pile it
    /// was parked on.
    #[tokio::test]
    async fn every_way_of_handling_a_deferred_task_clears_the_mark() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-defer-exit").await;
        let merge = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: String::new(),
            strategy: "squash".into(),
            delete_worktree: false,
            auto_message: true,
            ..Default::default()
        };
        // 继续处理: the follow-up claim starts the next run, and that run's
        // review is news again.
        let (id, _) = parked(&db, folder_id, "followed").await;
        let seq = claim_for_run(&db.conn, id, WorkTaskStatus::Review, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));
        assert!(start_running(&db.conn, id, seq, 1, "c2").await.unwrap());
        assert!(settle_review(&db.conn, id, seq, None, None).await.unwrap());
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));
        assert_eq!(attention_count(&db.conn).await.unwrap(), 1);

        // A user's merge picks it up — and a bounced landing is theirs to see.
        let (id, seq) = parked(&db, folder_id, "merged").await;
        let merge_seq = begin_merge(&db.conn, id, &merge, seq, false, None)
            .await
            .unwrap()
            .expect("a user's merge takes a deferred task");
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));
        assert!(
            merge_back_to_review(&db.conn, id, Some(merge_seq), Some("conflict".into()), None)
                .await
                .unwrap()
        );
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));

        // Queued behind another landing: its place in line belongs on review.
        let (id, seq) = parked(&db, folder_id, "queued").await;
        let intent = WorkTaskQueuedMerge {
            message: None,
            delete_worktree: false,
            instructions: None,
            queued_at: Utc::now(),
        };
        assert!(queue_merge(&db.conn, id, &intent, seq, None).await.unwrap());
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));

        // Delivered, completed outright, or stopped.
        let (id, seq) = parked(&db, folder_id, "delivered").await;
        let delivery = WorkTaskMergeState {
            op: WorkTaskMergeOp::DeliverPr,
            remote_branch: Some("task/x".into()),
            expected_head: Some("abc123".into()),
            ..Default::default()
        };
        assert!(begin_delivery(&db.conn, id, &delivery, seq)
            .await
            .unwrap()
            .is_some());
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));
        let (id, _) = parked(&db, folder_id, "completed").await;
        assert!(complete_without_merge(&db.conn, id, "nothing to merge")
            .await
            .unwrap());
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));
        let (id, _) = parked(&db, folder_id, "abandoned").await;
        assert!(cancel(&db.conn, id, None).await.unwrap());
        assert!(!deferred(&get_model(&db.conn, id).await.unwrap()));

        // A deferred failure is retried by the same claim, and the retry's own
        // failure is news too.
        let f = create(&db.conn, draft(folder_id, "retried")).await.unwrap();
        let seq = claim_for_run(&db.conn, f.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, f.id, seq, 1, "cf").await.unwrap());
        assert!(fail(
            &db.conn,
            f.id,
            &[WorkTaskStatus::Running],
            Some(seq),
            "agent_error",
            None
        )
        .await
        .unwrap());
        assert!(set_deferred(&db.conn, f.id, true).await.unwrap());
        let seq = claim_for_run(&db.conn, f.id, WorkTaskStatus::Failed, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(!deferred(&get_model(&db.conn, f.id).await.unwrap()));
        assert!(start_running(&db.conn, f.id, seq, 1, "cf2").await.unwrap());
        assert!(fail(
            &db.conn,
            f.id,
            &[WorkTaskStatus::Running],
            Some(seq),
            "agent_error",
            None
        )
        .await
        .unwrap());
        assert!(!deferred(&get_model(&db.conn, f.id).await.unwrap()));
    }

    /// The unattended merge never lands a task the user put aside: the CAS
    /// itself refuses it (the sweep's snapshot can predate the deferral), and
    /// the row is left exactly as the user parked it.
    #[tokio::test]
    async fn auto_merge_refuses_a_deferred_task() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-defer-auto").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;
        let state = WorkTaskMergeState {
            pre_merge_head: "abc".into(),
            message: String::new(),
            strategy: "squash".into(),
            delete_worktree: true,
            auto_message: true,
            ..Default::default()
        };
        assert!(set_deferred(&db.conn, t.id, true).await.unwrap());
        assert!(begin_merge(&db.conn, t.id, &state, seq, true, None)
            .await
            .unwrap()
            .is_none());
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Review);
        assert_eq!(row.run_seq, seq);
        assert!(deferred(&row));

        // Brought back, the same dispatch goes through.
        assert!(set_deferred(&db.conn, t.id, false).await.unwrap());
        assert!(begin_merge(&db.conn, t.id, &state, seq, true, None)
            .await
            .unwrap()
            .is_some());
    }

    /// An unattended dispatch refused for a reason of its own (wrong base
    /// branch, staged changes) after the user put the task aside — its sweep
    /// snapshot predates the deferral — must not banner the parked row: that
    /// would both decorate a task the user said can wait and latch it out of
    /// the auto-merge it gets again once it is back in "needs you".
    #[tokio::test]
    async fn an_unattended_refusal_leaves_a_deferred_task_unbannered() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-defer-banner").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let seq = to_review(&db, t.id).await;

        assert!(set_deferred(&db.conn, t.id, true).await.unwrap());
        assert!(
            !set_review_error(&db.conn, t.id, seq, "auto-merge failed: staged changes")
                .await
                .unwrap()
        );
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert!(row.last_error.is_none());
        assert!(deferred(&row));

        // Back in "needs you", the next refusal banners as before.
        assert!(set_deferred(&db.conn, t.id, false).await.unwrap());
        assert!(
            set_review_error(&db.conn, t.id, seq, "auto-merge failed: staged changes")
                .await
                .unwrap()
        );
        assert_eq!(
            get_model(&db.conn, t.id)
                .await
                .unwrap()
                .last_error
                .as_deref(),
            Some("auto-merge failed: staged changes")
        );
    }

    #[tokio::test]
    async fn template_save_upserts_by_name() {
        let db = fresh_in_memory_db().await;
        let d = |name: &str, title: &str| crate::models::WorkTaskTemplateDraft {
            name: name.to_string(),
            title: title.to_string(),
            config: serde_json::json!({ "display_text": title, "prompt_blocks": [] }),
        };

        let a = template_save(&db.conn, &d("Release", "cut a release")).await.unwrap();
        template_save(&db.conn, &d("Audit", "audit deps")).await.unwrap();
        // Same name replaces in place instead of duplicating.
        let a2 = template_save(&db.conn, &d("Release", "cut a patch release"))
            .await
            .unwrap();
        assert_eq!(a2.id, a.id);

        let listed = template_list(&db.conn).await.unwrap();
        assert_eq!(
            listed.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["Audit", "Release"],
            "name-ordered"
        );
        assert_eq!(listed[1].title, "cut a patch release");

        assert!(template_save(&db.conn, &d("  ", "x")).await.is_err());
        template_delete(&db.conn, a.id).await.unwrap();
        assert_eq!(template_list(&db.conn).await.unwrap().len(), 1);
    }

    fn source(key: &str) -> crate::models::WorkTaskSource {
        crate::models::WorkTaskSource {
            kind: "forge_issue".to_string(),
            key: key.to_string(),
            extra_keys: Vec::new(),
            meta: serde_json::json!({
                "provider": "github",
                "server_host": "github.com",
                "owner_repo": "acme/app",
                "number": 123,
                "url": "https://github.com/acme/app/issues/123",
                "title": "Login times out",
            }),
        }
    }

    /// The forge path is the only writer of the source columns; the public
    /// create leaves them NULL, and the dedup guard turns a second trigger
    /// into a `Duplicate` answer unless the user forces a second live task.
    #[tokio::test]
    async fn forge_create_writes_source_and_dedups_active() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge").await;
        let key = "github:github.com:acme/app:issue:123";

        let plain = create(&db.conn, draft(folder_id, "manual card")).await.unwrap();
        assert_eq!(plain.source_kind, None);
        assert_eq!(plain.source_key, None);

        let first = match create_from_forge(&db.conn, draft(folder_id, "#123 · fix"), source(key), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected Created, got {other:?}"),
        };
        assert_eq!(first.source_kind.as_deref(), Some("forge_issue"));
        assert_eq!(first.source_key.as_deref(), Some(key));
        assert_eq!(
            first.source_meta.as_ref().and_then(|m| m["number"].as_i64()),
            Some(123)
        );
        // The provenance audit event landed in the create transaction.
        let events = list_events(&db.conn, first.id, 100).await.unwrap();
        assert!(events.iter().any(|e| e.kind == "forge_linked"));

        // Second trigger answers with the live task instead of a twin…
        match create_from_forge(&db.conn, draft(folder_id, "#123 · again"), source(key), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Duplicate(conflicts) => {
                assert_eq!(conflicts.len(), 1);
                assert_eq!(conflicts[0].key, key);
                assert_eq!(conflicts[0].existing.id, first.id);
            }
            other => panic!("expected Duplicate, got {other:?}"),
        }
        // …unless the user explicitly forces a second one.
        let forced = match create_from_forge(&db.conn, draft(folder_id, "#123 · fork"), source(key), true)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected forced Created, got {other:?}"),
        };
        assert_ne!(forced.id, first.id);

        // The resurrection guard sees the OTHER live task for the same key.
        let other = other_active_with_same_source(&db.conn, forced.id, key)
            .await
            .unwrap()
            .expect("first task is still active");
        assert_eq!(other.id, first.id);
        // …and nothing for a key with a single live task.
        assert!(other_active_with_same_source(&db.conn, first.id, "github:github.com:acme/app:issue:999")
            .await
            .unwrap()
            .is_none());
    }

    /// A finished task is history, not a blocker: dedup only counts the
    /// ACTIVE set, so re-triggering a done issue creates a fresh card.
    #[tokio::test]
    async fn forge_dedup_ignores_terminal_tasks() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge-term").await;
        let key = "github:github.com:acme/app:issue:7";

        let first = match create_from_forge(&db.conn, draft(folder_id, "#7"), source(key), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected Created, got {other:?}"),
        };
        // Drive it to a terminal state through the plain status column.
        let mut active: work_task::ActiveModel = get_model(&db.conn, first.id)
            .await
            .unwrap()
            .into_active_model();
        active.status = Set(WorkTaskStatus::Canceled);
        active.update(&db.conn).await.unwrap();

        match create_from_forge(&db.conn, draft(folder_id, "#7 again"), source(key), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Created(t) => assert_ne!(t.id, first.id),
            other => panic!("terminal task must not block a re-trigger, got {other:?}"),
        }
    }

    /// Editing a forge task keeps its provenance intact and refuses a folder
    /// move — the folder was validated against the source repo at trigger
    /// time, and a move would silently void that check.
    #[tokio::test]
    async fn forge_task_update_keeps_source_and_pins_folder() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge-upd").await;
        let other_folder = seed_folder(&db, "/tmp/wt-forge-upd-2").await;
        let key = "github:github.com:acme/app:issue:55";

        let t = match create_from_forge(&db.conn, draft(folder_id, "#55"), source(key), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected Created, got {other:?}"),
        };

        // Title/config edits pass through and leave the source columns alone.
        let edited = update(&db.conn, t.id, draft(folder_id, "#55 · renamed"))
            .await
            .unwrap();
        assert_eq!(edited.title, "#55 · renamed");
        assert_eq!(edited.source_kind.as_deref(), Some("forge_issue"));
        assert_eq!(edited.source_key.as_deref(), Some(key));
        assert!(edited.source_meta.is_some());

        // A pristine PLAIN todo may still move (existing behaviour)…
        let plain = create(&db.conn, draft(folder_id, "movable")).await.unwrap();
        assert!(update(&db.conn, plain.id, draft(other_folder, "movable")).await.is_ok());
        // …but a forge todo may not.
        let err = update(&db.conn, t.id, draft(other_folder, "#55 · moved"))
            .await
            .expect_err("forge task folder move must be rejected");
        assert!(err.to_string().contains("forge-sourced"), "got: {err}");
    }

    /// `deliverable` is trigger-owned and no editor shows it, so an edit whose
    /// config OMITS the key must keep the stored value — dropping it would
    /// silently hand a report task the write licence back. An explicit null is
    /// a statement, not ignorance, and still clears it.
    #[tokio::test]
    async fn update_preserves_the_stored_deliverable_unless_explicitly_cleared() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-deliv").await;

        let mut with_report = draft(folder_id, "investigate #9");
        with_report.config["deliverable"] = serde_json::json!("report");
        let t = create(&db.conn, with_report).await.unwrap();

        // The dialog rebuilds the config from its own fields and never knew
        // the key: the stored marker survives the round trip, alongside the
        // fields the client DID send.
        let edited = update(&db.conn, t.id, draft(folder_id, "investigate #9 · renamed"))
            .await
            .unwrap();
        assert_eq!(edited.config["deliverable"], serde_json::json!("report"));
        assert_eq!(edited.config["display_text"], serde_json::json!("do the thing"));

        // An explicit null clears — the escape hatch stays open.
        let mut clearing = draft(folder_id, "investigate #9 · cleared");
        clearing.config["deliverable"] = serde_json::Value::Null;
        let cleared = update(&db.conn, t.id, clearing).await.unwrap();
        assert_eq!(cleared.config["deliverable"], serde_json::Value::Null);

        // And a task that never had one gains nothing.
        let plain = create(&db.conn, draft(folder_id, "plain")).await.unwrap();
        let edited = update(&db.conn, plain.id, draft(folder_id, "plain · renamed"))
            .await
            .unwrap();
        assert!(edited.config.get("deliverable").is_none());
    }

    fn ext_origin(instance: &str) -> WorkTaskExtOrigin {
        WorkTaskExtOrigin {
            instance: instance.to_string(),
            source: Some(crate::models::WorkTaskExtSource {
                label: "Jira".to_string(),
                key: "WEB-142".to_string(),
                url: Some("https://acme.atlassian.net/browse/WEB-142".to_string()),
            }),
        }
    }

    /// An extension's task carries the calling instance and its source from
    /// its first moment, says on the timeline who made it, and is otherwise a
    /// plain local task (no forge provenance). The public `create` never
    /// marks a task.
    #[tokio::test]
    async fn create_for_extension_records_the_instance_and_source() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-ext").await;

        let t = create_for_extension(
            &db.conn,
            draft(folder_id, "WEB-142 fix"),
            &ext_origin("dev:acme.jira"),
        )
        .await
        .unwrap();
        assert_eq!(t.ext_instance.as_deref(), Some("dev:acme.jira"));
        let source = t.ext_source.clone().expect("source");
        assert_eq!(source.label, "Jira");
        assert_eq!(source.key, "WEB-142");
        assert_eq!(
            source.url.as_deref(),
            Some("https://acme.atlassian.net/browse/WEB-142")
        );
        assert!(t.source_kind.is_none() && t.source_key.is_none() && t.source_meta.is_none());
        // Read back through `get`, not just the insert's echo.
        let got = get(&db.conn, t.id).await.unwrap();
        assert_eq!(got.ext_instance.as_deref(), Some("dev:acme.jira"));
        assert_eq!(got.ext_source, t.ext_source);
        let events = list_events(&db.conn, t.id, 10).await.unwrap();
        assert_eq!(events[0].kind, "created");
        assert_eq!(events[0].actor, "extension");
        assert_eq!(
            events[0].payload,
            Some(serde_json::json!({ "extension": "dev:acme.jira" }))
        );

        // No source: still the extension's.
        let bare = create_for_extension(
            &db.conn,
            draft(folder_id, "bare"),
            &WorkTaskExtOrigin {
                instance: "acme.jira".to_string(),
                source: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(bare.ext_instance.as_deref(), Some("acme.jira"));
        assert!(bare.ext_source.is_none());

        let plain = create(&db.conn, draft(folder_id, "plain")).await.unwrap();
        assert!(plain.ext_instance.is_none() && plain.ext_source.is_none());
    }

    /// A branch hint gets a fresh six-character suffix at creation (whatever
    /// the caller sent is replaced); none without a hint. An edit keeps both
    /// — an omitted hint is ignorance, like `deliverable` — and the suffix is
    /// never the client's to change.
    #[tokio::test]
    async fn create_for_extension_draws_a_branch_suffix_and_edits_keep_it() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-ext-branch").await;

        let mut hinted = draft(folder_id, "WEB-142 fix");
        hinted.config["branch_hint"] = serde_json::json!("WEB-142-fix-login");
        hinted.config["branch_suffix"] = serde_json::json!("caller");
        let t = create_for_extension(&db.conn, hinted, &ext_origin("acme.jira"))
            .await
            .unwrap();
        let suffix = t.config["branch_suffix"]
            .as_str()
            .expect("a suffix")
            .to_string();
        assert_eq!(suffix.len(), BRANCH_SUFFIX_LEN);
        assert!(suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        assert_ne!(suffix, "caller");
        let cfg: WorkTaskConfig = serde_json::from_value(t.config.clone()).unwrap();
        assert_eq!(
            cfg.work_branch_name(t.id),
            format!("WEB-142-fix-login-{suffix}")
        );

        // The board's editor rebuilds the config without either key.
        let edited = update(&db.conn, t.id, draft(folder_id, "WEB-142 fix · renamed"))
            .await
            .unwrap();
        assert_eq!(
            edited.config["branch_hint"],
            serde_json::json!("WEB-142-fix-login")
        );
        assert_eq!(edited.config["branch_suffix"], serde_json::json!(suffix));
        // A client cannot re-draw the suffix.
        let mut forged = draft(folder_id, "WEB-142 fix · again");
        forged.config["branch_suffix"] = serde_json::json!("zzzzzz");
        let edited = update(&db.conn, t.id, forged).await.unwrap();
        assert_eq!(edited.config["branch_suffix"], serde_json::json!(suffix));

        // No hint, no suffix: the branch stays `task/{id}`.
        let mut unhinted = draft(folder_id, "no hint");
        unhinted.config["branch_suffix"] = serde_json::json!("caller");
        let plain = create_for_extension(&db.conn, unhinted, &ext_origin("acme.jira"))
            .await
            .unwrap();
        assert!(plain.config.get("branch_suffix").is_none());
        let cfg: WorkTaskConfig = serde_json::from_value(plain.config.clone()).unwrap();
        assert_eq!(cfg.work_branch_name(plain.id), format!("task/{}", plain.id));
    }

    /// The write-first transaction shape under real concurrency: a file-backed
    /// WAL database (multi-connection pool, like production) and two
    /// simultaneous `force=false` triggers must yield exactly one `Created`
    /// and one `Duplicate` — never `database is locked`. This is the exact
    /// failure a dedup-SELECT-before-first-write shape produced (deferred
    /// read→write upgrade loses under WAL instead of waiting).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_forge_creates_yield_one_created_one_duplicate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::db::test_helpers::fresh_disk_db(dir.path()).await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge-race").await;
        let key = "github:github.com:acme/app:issue:900";

        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for n in 0..2 {
            let conn = db.conn.clone();
            let barrier = barrier.clone();
            let d = draft(folder_id, &format!("#900 · racer {n}"));
            let s = source(key);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                create_from_forge(&conn, d, s, false).await
            }));
        }
        let mut created = 0;
        let mut duplicate = 0;
        for handle in handles {
            match handle.await.expect("join").expect("no lock error") {
                ForgeCreateOutcome::Created(_) => created += 1,
                ForgeCreateOutcome::Duplicate(_) => duplicate += 1,
                other => panic!("not a dispatch's: {other:?}"),
            }
        }
        assert_eq!((created, duplicate), (1, 1));
    }

    /// A task made from several related issues: the lead first, then the rest.
    fn issues_source(keys: &[&str]) -> crate::models::WorkTaskSource {
        let mut source = source(keys[0]);
        source.extra_keys = keys[1..].iter().map(|k| k.to_string()).collect();
        source
    }

    const K3: &str = "github:github.com:acme/app:issue:3";
    const K5: &str = "github:github.com:acme/app:issue:5";
    const K9: &str = "github:github.com:acme/app:issue:9";
    const K12: &str = "github:github.com:acme/app:issue:12";

    /// Every item of a task made from several issues counts, not only the
    /// lead its own column names: a later trigger on ANY of them is a dedup
    /// hit naming each colliding item, the reverse lookup maps each of them
    /// to the task, and auto-processing's "ever had a task" knows them all —
    /// soft-deleted or not.
    #[tokio::test]
    async fn every_item_of_a_task_of_several_is_seen_by_dedup_lookup_and_scan() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge-several").await;

        let combined = match create_from_forge(
            &db.conn,
            draft(folder_id, "#3 #5 #9 · login"),
            issues_source(&[K3, K5, K9]),
            false,
        )
        .await
        .unwrap()
        {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected Created, got {other:?}"),
        };
        assert_eq!(combined.source_key.as_deref(), Some(K3), "the lead, for display");
        assert_eq!(
            task_source_keys(&db.conn, combined.id).await.unwrap(),
            vec![K3, K5, K9]
        );
        let events = list_events(&db.conn, combined.id, 100).await.unwrap();
        let linked = events
            .iter()
            .find(|e| e.kind == "forge_linked")
            .and_then(|e| e.payload.clone())
            .expect("forge_linked");
        assert_eq!(linked["source_key"], serde_json::json!(K3));
        assert_eq!(linked["source_keys"], serde_json::json!([K3, K5, K9]));

        // A one-issue trigger on an item that is NOT the lead.
        match create_from_forge(&db.conn, draft(folder_id, "#5"), source(K5), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Duplicate(conflicts) => {
                let hit: Vec<(&str, i32)> = conflicts
                    .iter()
                    .map(|c| (c.key.as_str(), c.existing.id))
                    .collect();
                assert_eq!(hit, vec![(K5, combined.id)]);
            }
            other => panic!("expected Duplicate, got {other:?}"),
        }
        // Another task of several overlapping two of them: both named, in the
        // new task's own order.
        match create_from_forge(
            &db.conn,
            draft(folder_id, "#9 #12 #5"),
            issues_source(&[K9, K12, K5]),
            false,
        )
        .await
        .unwrap()
        {
            ForgeCreateOutcome::Duplicate(conflicts) => {
                let keys: Vec<&str> = conflicts.iter().map(|c| c.key.as_str()).collect();
                assert_eq!(keys, vec![K9, K5]);
            }
            other => panic!("expected Duplicate, got {other:?}"),
        }
        // The refused attempts left no rows behind, item rows included.
        assert_eq!(list(&db.conn, Some(folder_id)).await.unwrap().len(), 1);
        assert_eq!(
            source_keys_ever_tasked(&db.conn, &[K12.to_string()]).await.unwrap().len(),
            0
        );

        let found = lookup_latest_by_source_keys(
            &db.conn,
            &[K5.to_string(), K9.to_string(), K12.to_string()],
        )
        .await
        .unwrap();
        let mapped: Vec<(&str, i32)> = found.iter().map(|(k, t)| (k.as_str(), t.id)).collect();
        assert_eq!(mapped.len(), 2, "{mapped:?}");
        assert!(mapped.contains(&(K5, combined.id)) && mapped.contains(&(K9, combined.id)));
        let items = source_keys_of_tasks(&db.conn, &[combined.id]).await.unwrap();
        assert_eq!(items.get(&combined.id), Some(&vec![K3.to_string(), K5.to_string(), K9.to_string()]));

        let wanted = [K3, K5, K9, K12].map(str::to_string);
        let ever = source_keys_ever_tasked(&db.conn, &wanted).await.unwrap();
        assert_eq!(ever.len(), 3);
        assert!(!ever.contains(K12));

        // Deleted: gone from the lookup, still "handled" for the scan.
        assert!(soft_delete(&db.conn, combined.id, WorkTaskStatus::Todo).await.unwrap());
        assert!(lookup_latest_by_source_keys(&db.conn, &[K5.to_string()])
            .await
            .unwrap()
            .is_empty());
        assert!(source_keys_ever_tasked(&db.conn, &wanted)
            .await
            .unwrap()
            .contains(K9));
        // …and no longer a dedup hit.
        assert!(matches!(
            create_from_forge(&db.conn, draft(folder_id, "#9"), source(K9), false)
                .await
                .unwrap(),
            ForgeCreateOutcome::Created(_)
        ));
    }

    /// The resurrection guards cover every item, both ways round: a failed
    /// task of several cannot come back while one of its issues has a live
    /// task of its own, and a failed one-issue task cannot come back while a
    /// live task of several holds its issue.
    #[tokio::test]
    async fn resurrection_guards_cover_every_item_of_a_task_of_several() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge-several-res").await;
        let set_status = |id: i32, status: WorkTaskStatus| {
            let conn = db.conn.clone();
            async move {
                let mut active: work_task::ActiveModel =
                    get_model(&conn, id).await.unwrap().into_active_model();
                active.status = Set(status);
                active.update(&conn).await.unwrap();
            }
        };
        let created = |outcome: ForgeCreateOutcome| match outcome {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected Created, got {other:?}"),
        };

        let combined = created(
            create_from_forge(&db.conn, draft(folder_id, "#3 #5"), issues_source(&[K3, K5]), false)
                .await
                .unwrap(),
        );
        set_status(combined.id, WorkTaskStatus::Failed).await;
        let single =
            created(create_from_forge(&db.conn, draft(folder_id, "#5"), source(K5), false).await.unwrap());

        let err = claim_for_run_with_action(
            &db.conn,
            combined.id,
            WorkTaskStatus::Failed,
            "user",
            None,
            false,
        )
        .await
        .expect_err("#5 is live elsewhere");
        assert!(err.to_string().contains("duplicate_active_source"), "{err}");
        assert!(err.to_string().contains(&format!("#{}", single.id)), "{err}");
        set_status(combined.id, WorkTaskStatus::Canceled).await;
        let err = requeue_canceled(&db.conn, combined.id, None, &[], false, false)
            .await
            .expect_err("requeue too");
        assert!(err.to_string().contains("duplicate_active_source"), "{err}");

        // The other way round.
        set_status(single.id, WorkTaskStatus::Failed).await;
        let _holder = created(
            create_from_forge(&db.conn, draft(folder_id, "#5 #9"), issues_source(&[K5, K9]), false)
                .await
                .unwrap(),
        );
        let err = claim_for_run_with_action(
            &db.conn,
            single.id,
            WorkTaskStatus::Failed,
            "user",
            None,
            false,
        )
        .await
        .expect_err("#5 is held by a task of several");
        assert!(err.to_string().contains("duplicate_active_source"), "{err}");
    }

    /// Resurrection guards on BOTH roads back into the active set: a failed
    /// retry claim and a canceled requeue must refuse while another active
    /// task holds the same source key — and the explicit override waives it.
    #[tokio::test]
    async fn resurrection_guards_block_and_override_waives() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-forge-res").await;
        let key = "github:github.com:acme/app:issue:70";

        let set_status = |id: i32, status: WorkTaskStatus| {
            let conn = db.conn.clone();
            async move {
                let mut active: work_task::ActiveModel =
                    get_model(&conn, id).await.unwrap().into_active_model();
                active.status = Set(status);
                active.update(&conn).await.unwrap();
            }
        };

        // Old task fails; a replacement is triggered (old is terminal, so the
        // create dedup rightly lets it through) and stays active.
        let old = match create_from_forge(&db.conn, draft(folder_id, "#70"), source(key), false)
            .await
            .unwrap()
        {
            ForgeCreateOutcome::Created(t) => t,
            other => panic!("expected Created, got {other:?}"),
        };
        set_status(old.id, WorkTaskStatus::Failed).await;
        let replacement =
            match create_from_forge(&db.conn, draft(folder_id, "#70 v2"), source(key), false)
                .await
                .unwrap()
            {
                ForgeCreateOutcome::Created(t) => t,
                other => panic!("expected Created, got {other:?}"),
            };

        // Retry road (failed → queued): blocked, then waived.
        let err = claim_for_run_with_action(
            &db.conn,
            old.id,
            WorkTaskStatus::Failed,
            "user",
            None,
            false,
        )
        .await
        .expect_err("retry must hit the resurrection guard");
        assert!(err.to_string().contains("duplicate_active_source"), "got: {err}");
        assert_eq!(
            get(&db.conn, old.id).await.unwrap().status,
            WorkTaskStatus::Failed,
            "the losing claim must roll back"
        );
        assert!(claim_for_run_with_action(
            &db.conn,
            old.id,
            WorkTaskStatus::Failed,
            "user",
            None,
            true,
        )
        .await
        .expect("override waives the guard")
        .is_some());

        // Requeue road (canceled → todo): same dance on a fresh terminal task.
        set_status(old.id, WorkTaskStatus::Canceled).await;
        let err = requeue_canceled(&db.conn, old.id, None, &[], false, false)
            .await
            .expect_err("requeue must hit the resurrection guard");
        assert!(err.to_string().contains("duplicate_active_source"), "got: {err}");
        assert_eq!(
            get(&db.conn, old.id).await.unwrap().status,
            WorkTaskStatus::Canceled,
            "the refused requeue must roll back"
        );
        assert!(requeue_canceled(&db.conn, old.id, None, &[], true, false).await.unwrap());
        assert_eq!(
            get(&db.conn, old.id).await.unwrap().status,
            WorkTaskStatus::Todo
        );

        // A plain (non-forge) failed task never trips the guard.
        let plain = create(&db.conn, draft(folder_id, "plain")).await.unwrap();
        set_status(plain.id, WorkTaskStatus::Failed).await;
        assert!(claim_for_run_with_action(
            &db.conn,
            plain.id,
            WorkTaskStatus::Failed,
            "user",
            None,
            false,
        )
        .await
        .unwrap()
        .is_some());
        let _ = replacement;
    }

    /// "Move to project" refuses a task's conversation whatever the task's
    /// status — a finished task still owns its session — but not once the task
    /// itself is deleted.
    #[tokio::test]
    async fn conversations_bound_to_tasks_ignores_status_but_not_deletion() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-bound-convs").await;
        let bind = |id: i32, conv: i32, status: WorkTaskStatus, deleted: bool| {
            let conn = db.conn.clone();
            async move {
                let mut q = work_task::Entity::update_many()
                    .col_expr(work_task::Column::ConversationId, Expr::value(Some(conv)))
                    .col_expr(work_task::Column::Status, Expr::value(status_str(status)));
                if deleted {
                    q = q.col_expr(work_task::Column::DeletedAt, Expr::value(Some(Utc::now())));
                }
                q.filter(work_task::Column::Id.eq(id))
                    .exec(&conn)
                    .await
                    .unwrap();
            }
        };
        let done = create(&db.conn, draft(folder_id, "done")).await.unwrap();
        let running = create(&db.conn, draft(folder_id, "running")).await.unwrap();
        let deleted = create(&db.conn, draft(folder_id, "deleted")).await.unwrap();
        bind(done.id, 11, WorkTaskStatus::Done, false).await;
        bind(running.id, 12, WorkTaskStatus::Running, false).await;
        bind(deleted.id, 13, WorkTaskStatus::Done, true).await;

        let bound = conversations_bound_to_tasks(&db.conn, &[11, 12, 13, 14])
            .await
            .unwrap();
        assert_eq!(bound, [11, 12].into_iter().collect());
        assert!(conversations_bound_to_tasks(&db.conn, &[])
            .await
            .unwrap()
            .is_empty());
    }

    // ── codeg#1179: frozen task configs and bound tasks ────────────────────

    async fn settings_with(db: &crate::db::AppDatabase, folder_id: i32, agent: &str, model: &str) {
        let mut st = WorkTaskFolderSettings {
            default_agent_type: Some(agent.to_string()),
            ..Default::default()
        };
        st.config_values.insert("model".into(), model.into());
        settings_set(&db.conn, folder_id, &st).await.unwrap();
    }

    /// A requeue that continues the session keeps the link, so the next start
    /// resumes the canceled run (`Retry`) with the note on top; and that
    /// run's `mark_running` resets the conversation's leftover `cancelled`, so
    /// the reconcile sweep cannot read it as the new generation's verdict.
    #[tokio::test]
    async fn a_requeue_that_continues_keeps_the_session_and_clears_its_cancel() {
        use crate::db::entities::conversation::{self, ConversationStatus};
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-requeue-continue").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let conv_id =
            bind_conversation(&db, t.id, folder_id, crate::models::AgentType::Codex).await;

        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, conv_id, "c1")
            .await
            .unwrap());
        assert!(cancel(&db.conn, t.id, None).await.unwrap());
        crate::db::service::conversation_service::update_status(
            &db.conn,
            conv_id,
            ConversationStatus::Cancelled,
        )
        .await
        .unwrap();

        assert!(
            requeue_canceled(&db.conn, t.id, Some("also cover the CLI"), &[], false, true)
                .await
                .unwrap()
        );
        let row = get_model(&db.conn, t.id).await.unwrap();
        assert_eq!(row.status, WorkTaskStatus::Todo);
        assert_eq!(
            row.conversation_id,
            Some(conv_id),
            "continuing keeps the canceled run's session for the next start"
        );
        let conv = conversation::Entity::find_by_id(conv_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert!(
            conv.selector_state.is_none(),
            "a kept conversation is still the task's own — nothing to freeze"
        );
        let events = list_events(&db.conn, t.id, 50).await.unwrap();
        assert!(
            events.iter().any(|e| e.kind == "user_action"
                && e.payload.as_ref().and_then(|p| p.get("note")?.as_str())
                    == Some("also cover the CLI")),
            "the note still reaches the next run"
        );

        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, conv_id, "c2")
            .await
            .unwrap());
        let conv = conversation::Entity::find_by_id(conv_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            conv.status,
            ConversationStatus::InProgress,
            "the new generation must not inherit the canceled run's status"
        );
    }

    /// A run that resumes a conversation whose last turn failed begins with
    /// neither its status nor its failure.
    #[tokio::test]
    async fn a_run_resuming_a_failed_conversation_starts_it_afresh() {
        use crate::db::entities::conversation::{self, ConversationStatus};
        use crate::db::service::conversation_service;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-resume-failed").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let conv_id =
            bind_conversation(&db, t.id, folder_id, crate::models::AgentType::Codex).await;
        conversation_service::fail_turn(&db.conn, conv_id).await.unwrap();

        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, conv_id, "c1").await.unwrap());
        let conv = conversation::Entity::find_by_id(conv_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(conv.status, ConversationStatus::InProgress);
        assert!(!conv.turn_failed);
    }

    /// The run a task resumes counts as started now, not when its conversation
    /// was last written: a runtime starting beside this one leaves it alone.
    #[tokio::test]
    async fn a_resumed_board_task_is_not_repaired() {
        use crate::db::entities::conversation::{self, ConversationStatus};
        use crate::db::service::conversation_service;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-resume-boot-repair").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let conv_id =
            bind_conversation(&db, t.id, folder_id, crate::models::AgentType::Codex).await;
        conversation::ActiveModel {
            id: Set(conv_id),
            status: Set(ConversationStatus::PendingReview),
            updated_at: Set(Utc::now() - chrono::Duration::hours(1)),
            ..Default::default()
        }
        .update(&db.conn)
        .await
        .unwrap();
        let started = Utc::now() - chrono::Duration::minutes(1);

        let seq = claim_for_run(&db.conn, t.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(start_running(&db.conn, t.id, seq, conv_id, "c1")
            .await
            .unwrap());
        let repaired = conversation_service::cancel_left_running(&db.conn, started)
            .await
            .unwrap();
        assert!(repaired.is_empty());
        let conv = conversation_service::get_by_id(&db.conn, conv_id)
            .await
            .unwrap();
        assert_eq!(conv.status, "in_progress");
    }

    /// A bound task's work-order edit leaves the marker a resumed retry reads
    /// to re-send the order; a no-op save, or a task with no session to
    /// resume, leaves none.
    #[tokio::test]
    async fn only_a_bound_task_s_work_order_edit_is_marked() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-edit-marker").await;
        let edits = |id: i32| {
            let conn = db.conn.clone();
            async move {
                list_events(&conn, id, 100)
                    .await
                    .unwrap()
                    .iter()
                    .filter(|e| {
                        e.kind == "user_action"
                            && e.payload.as_ref().and_then(|p| p.get("action")?.as_str())
                                == Some("edit")
                    })
                    .count()
            }
        };
        let mut rewritten = draft(folder_id, "t");
        rewritten.config["prompt_blocks"] =
            serde_json::json!([{ "type": "text", "text": "do the other thing" }]);

        let unbound = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        update(&db.conn, unbound.id, rewritten.clone())
            .await
            .unwrap();
        assert_eq!(
            edits(unbound.id).await,
            0,
            "a fresh run gets the whole order anyway"
        );

        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        bind_conversation(&db, t.id, folder_id, crate::models::AgentType::Codex).await;
        update(&db.conn, t.id, draft(folder_id, "t")).await.unwrap();
        assert_eq!(edits(t.id).await, 0, "saving it unchanged is not an edit");
        update(&db.conn, t.id, rewritten).await.unwrap();
        assert_eq!(edits(t.id).await, 1);
    }

    fn cfg_of(info: &WorkTaskInfo) -> WorkTaskConfig {
        serde_json::from_value(info.config.clone()).unwrap()
    }

    async fn bind_conversation(
        db: &crate::db::AppDatabase,
        task_id: i32,
        folder_id: i32,
        agent: crate::models::AgentType,
    ) -> i32 {
        let conv = crate::db::service::conversation_service::create(
            &db.conn, folder_id, agent, None, None,
        )
        .await
        .unwrap();
        work_task::Entity::update_many()
            .col_expr(work_task::Column::ConversationId, Expr::value(Some(conv.id)))
            .filter(work_task::Column::Id.eq(task_id))
            .exec(&db.conn)
            .await
            .unwrap();
        conv.id
    }

    #[tokio::test]
    async fn a_created_task_keeps_its_settings_when_they_change_later() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-freeze").await;
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let cfg = cfg_of(&t);
        assert!(cfg.agent_config_frozen);
        assert_eq!(cfg.agent_type.as_deref(), Some("codex"));
        assert_eq!(cfg.config_values.get("model").map(String::as_str), Some("gpt-a"));

        settings_with(&db, folder_id, "claude_code", "opus").await;
        let row = get_model(&db.conn, t.id).await.unwrap();
        let now = backfill_frozen_config(&db.conn, &row).await.unwrap().unwrap();
        assert_eq!(now.agent_type.as_deref(), Some("codex"));
        assert_eq!(now.config_values.get("model").map(String::as_str), Some("gpt-a"));
    }

    /// A task that inherits the folder's default agent is on that agent by the
    /// rules: a folder names no source.
    #[tokio::test]
    async fn an_inherited_folder_default_is_by_the_rules() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-folder-default").await;
        crate::db::service::folder_service::update_folder_default_agent(
            &db.conn,
            folder_id,
            Some(crate::models::AgentType::Codex),
        )
        .await
        .unwrap();
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let cfg = cfg_of(&t);
        assert!(cfg.agent_config_frozen);
        assert_eq!(cfg.agent_type.as_deref(), Some("codex"));
    }

    fn draft_on(folder_id: i32, title: &str, agent: &str) -> WorkTaskDraft {
        let mut d = draft(folder_id, title);
        d.config["agent_type"] = serde_json::json!(agent);
        d
    }

    /// The source travels with the agent through every place a task's pick
    /// comes from, and an edit moves it.
    #[tokio::test]
    async fn a_task_carries_the_source_its_pick_names() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-account").await;
        let picked = |info: &WorkTaskInfo| cfg_of(info).agent_type;

        // Its own pick, whether or not the source exists: the launch refuses
        // one that is gone.
        let own = create(&db.conn, draft_on(folder_id, "own", "codex@gone"))
            .await
            .unwrap();
        assert_eq!(picked(&own).as_deref(), Some("codex@gone"));

        // The folder's task settings.
        settings_with(&db, folder_id, "codex@work", "gpt-a").await;
        let inherited = create(&db.conn, draft(folder_id, "inherited")).await.unwrap();
        assert_eq!(picked(&inherited).as_deref(), Some("codex@work"));

        // An edit to another source, to the agent's own settings, and back to
        // the rules.
        for agent in ["codex@team", "codex@own", "codex"] {
            let edited = update(&db.conn, inherited.id, draft_on(folder_id, "inherited", agent))
                .await
                .unwrap();
            assert_eq!(picked(&edited).as_deref(), Some(agent));
        }

        // A template.
        let saved = template_save(
            &db.conn,
            &crate::models::WorkTaskTemplateDraft {
                name: "On work".into(),
                title: "t".into(),
                config: draft_on(folder_id, "t", "codex@work").config,
            },
        )
        .await
        .unwrap();
        let from_template = create(
            &db.conn,
            WorkTaskDraft {
                folder_id,
                title: saved.title,
                config: saved.config,
            },
        )
        .await
        .unwrap();
        assert_eq!(picked(&from_template).as_deref(), Some("codex@work"));
    }

    #[tokio::test]
    async fn a_pick_that_is_no_source_id_is_refused() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-account-bad").await;
        let bad = "codex@No Slug";
        let refused = |r: Result<(), DbError>| matches!(r, Err(DbError::Validation(_)));

        assert!(refused(create(&db.conn, draft_on(folder_id, "t", bad)).await.map(drop)));
        let t = create(&db.conn, draft_on(folder_id, "t", "codex")).await.unwrap();
        assert!(refused(update(&db.conn, t.id, draft_on(folder_id, "t", bad)).await.map(drop)));
        let settings = WorkTaskFolderSettings {
            default_agent_type: Some(bad.to_string()),
            ..Default::default()
        };
        assert!(refused(settings_set(&db.conn, folder_id, &settings).await));
        let template = crate::models::WorkTaskTemplateDraft {
            name: "Bad".into(),
            title: "t".into(),
            config: draft_on(folder_id, "t", bad).config,
        };
        assert!(refused(template_save(&db.conn, &template).await.map(drop)));
    }

    /// A task on a fixed source is not mistaken for one whose agent changed
    /// under its conversation; its source, like its model, is the
    /// conversation's once it has one.
    #[tokio::test]
    async fn a_bound_task_on_a_fixed_source_keeps_its_agent_and_tuple() {
        use crate::models::AgentType;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-account-bound").await;
        settings_with(&db, folder_id, "codex@work", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let conversation = bind_conversation(&db, t.id, folder_id, AgentType::Codex).await;

        // By the rules, or another of its sources: the same agent, kept.
        for agent in ["codex", "codex@own", "codex@team"] {
            let u = update(&db.conn, t.id, draft_on(folder_id, "t2", agent))
                .await
                .unwrap();
            assert_eq!(u.title, "t2");
            assert_eq!(cfg_of(&u).agent_type.as_deref(), Some("codex@work"));
        }
        assert!(update(&db.conn, t.id, draft_on(folder_id, "t", "claude_code@work"))
            .await
            .is_err());

        // Replaced, the conversation keeps the tuple it ran with.
        let row = get_model(&db.conn, t.id).await.unwrap();
        freeze_outgoing_task_conversation(&db.conn, &row, None)
            .await
            .unwrap();
        let kept = crate::db::service::conversation_service::get_selector_state(
            &db.conn,
            conversation,
        )
        .await
        .unwrap()
        .expect("frozen");
        assert_eq!(kept.config_values.get("model").map(String::as_str), Some("gpt-a"));
    }

    #[tokio::test]
    async fn nothing_resolvable_still_freezes_with_no_agent() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-none").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let cfg = cfg_of(&t);
        assert!(cfg.agent_config_frozen);
        assert_eq!(cfg.agent_type, None);
        // Settings added afterwards never configure it silently.
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let (agent, _, _) = resolve_agent_config(&db.conn, folder_id, &cfg).await.unwrap();
        assert_eq!(agent, None);
    }

    #[tokio::test]
    async fn a_legacy_task_is_frozen_at_launch_and_loses_to_a_concurrent_edit() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-legacy").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        // Make it look pre-upgrade: no tuple, no marker.
        work_task::Entity::update_many()
            .col_expr(
                work_task::Column::Config,
                Expr::value(
                    serde_json::json!({
                        "display_text": "do the thing",
                        "prompt_blocks": [{ "type": "text", "text": "do the thing" }],
                    })
                    .to_string(),
                ),
            )
            .filter(work_task::Column::Id.eq(t.id))
            .exec(&db.conn)
            .await
            .unwrap();
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let row = get_model(&db.conn, t.id).await.unwrap();

        // A concurrent edit changed the stored config: the write-back loses.
        let mut raced = row.clone();
        raced.config = "{}".into();
        assert!(backfill_frozen_config(&db.conn, &raced).await.unwrap().is_none());

        let frozen = backfill_frozen_config(&db.conn, &row).await.unwrap().unwrap();
        assert!(frozen.agent_config_frozen);
        assert_eq!(frozen.agent_type.as_deref(), Some("codex"));
        let stored: WorkTaskConfig =
            serde_json::from_str(&get_model(&db.conn, t.id).await.unwrap().config).unwrap();
        assert!(stored.agent_config_frozen);
    }

    #[tokio::test]
    async fn an_untouched_or_ambiguous_edit_keeps_the_current_tuple() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-untouched").await;
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();

        // Flagged untouched: the stale dialog's tuple is ignored.
        let mut stale = draft(folder_id, "renamed");
        stale.config["agent_type"] = serde_json::json!("claude_code");
        let flags = WorkTaskUpdateFlags {
            selection_untouched: true,
            selection_reset: false,
            ..Default::default()
        };
        let u = update_with(&db.conn, t.id, stale, flags).await.unwrap();
        assert_eq!(u.title, "renamed");
        assert_eq!(cfg_of(&u).agent_type.as_deref(), Some("codex"));
        assert!(cfg_of(&u).agent_config_frozen);

        // An old client's unflagged `agent_type: null` save: kept too.
        let u = update(&db.conn, t.id, draft(folder_id, "again")).await.unwrap();
        assert_eq!(cfg_of(&u).agent_type.as_deref(), Some("codex"));
        assert!(cfg_of(&u).agent_config_frozen);

        // An explicit other tuple is a change, saved frozen.
        let mut explicit = draft(folder_id, "again");
        explicit.config["agent_type"] = serde_json::json!("claude_code");
        let u = update(&db.conn, t.id, explicit).await.unwrap();
        assert_eq!(cfg_of(&u).agent_type.as_deref(), Some("claude_code"));
        assert!(cfg_of(&u).agent_config_frozen);

        // A reset resolves the folder's settings now.
        let reset = WorkTaskUpdateFlags {
            selection_untouched: false,
            selection_reset: true,
            ..Default::default()
        };
        let u = update_with(&db.conn, t.id, draft(folder_id, "again"), reset)
            .await
            .unwrap();
        assert_eq!(cfg_of(&u).agent_type.as_deref(), Some("codex"));
    }

    #[tokio::test]
    async fn a_bound_task_keeps_its_agent_and_tuple() {
        use crate::models::AgentType;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-bound").await;
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        bind_conversation(&db, t.id, folder_id, AgentType::Codex).await;

        let mut other_agent = draft(folder_id, "t");
        other_agent.config["agent_type"] = serde_json::json!("claude_code");
        assert!(matches!(
            update(&db.conn, t.id, other_agent).await,
            Err(DbError::Validation(_))
        ));

        // Same agent, other model: kept verbatim (changed in the conversation).
        let mut other_model = draft(folder_id, "t2");
        other_model.config["agent_type"] = serde_json::json!("codex");
        other_model.config["config_values"] = serde_json::json!({ "model": "gpt-b" });
        let u = update(&db.conn, t.id, other_model).await.unwrap();
        assert_eq!(u.title, "t2");
        assert_eq!(
            cfg_of(&u).config_values.get("model").map(String::as_str),
            Some("gpt-a")
        );

        // A reset resolving to another agent (or none) is refused.
        settings_with(&db, folder_id, "claude_code", "opus").await;
        let reset = WorkTaskUpdateFlags {
            selection_untouched: false,
            selection_reset: true,
            ..Default::default()
        };
        assert!(update_with(&db.conn, t.id, draft(folder_id, "t"), reset)
            .await
            .is_err());
    }

    /// A run whose moved conversation could not be resumed takes a new one on
    /// the agent it was moved to. The rerun after it goes on there, too.
    #[tokio::test]
    async fn a_new_conversation_on_the_agent_moved_to_stays_its_tasks() {
        use crate::db::entities::conversation;
        use crate::models::AgentType;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-moved-agent-anew").await;
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let new = bind_conversation(&db, t.id, folder_id, AgentType::ClaudeCode).await;
        let new = conversation::Entity::find_by_id(new)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        let named = |task: &WorkTaskInfo| cfg_of(task).agent_type.unwrap_or_default();
        assert!(!run_goes_on_in(&db.conn, &named(&t), &new).await.unwrap());

        let run_seq = get_model(&db.conn, t.id).await.unwrap().run_seq;
        let kept = |run_seq| keep_run_agent(&db.conn, t.id, run_seq, "claude_code");
        assert!(!kept(run_seq + 1).await.unwrap(), "another run's");
        assert!(kept(run_seq).await.unwrap());
        let task = get(&db.conn, t.id).await.unwrap();
        assert!(run_goes_on_in(&db.conn, &named(&task), &new).await.unwrap());
        let cfg = cfg_of(&task);
        assert!(cfg.agent_config_frozen);
        assert!(cfg.config_values.is_empty(), "the other agent's model");
        assert_eq!(cfg.display_text, cfg_of(&t).display_text);
    }

    /// A conversation moved to another agent stays its task's: a rerun goes on
    /// in it, and an edit still changes no agent. One that never ran on the
    /// task's agent is replaced.
    #[tokio::test]
    async fn a_conversation_moved_to_another_agent_stays_its_tasks() {
        use crate::db::entities::conversation;
        use crate::db::entities::conversation_instance_move::MoveStatus;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-moved-agent").await;
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let conv = bind_conversation(&db, t.id, folder_id, crate::models::AgentType::Codex).await;
        let row = conversation::ActiveModel {
            id: Set(conv),
            agent_type: Set("claude_code".into()),
            ..Default::default()
        }
        .update(&db.conn)
        .await
        .unwrap();
        assert!(run_goes_on_in(&db.conn, "claude_code", &row).await.unwrap());

        for (seq, status, goes_on) in [
            (1, MoveStatus::RolledBack, false),
            (2, MoveStatus::Committed, true),
        ] {
            conversation_instance_move::ActiveModel {
                conversation_id: Set(conv),
                seq: Set(seq),
                from_instance: Set("codex@work".into()),
                to_instance: Set("claude_code".into()),
                method: Set("fresh_with_handoff".into()),
                reason: Set("manual".into()),
                actor: Set("interactive".into()),
                status: Set(status),
                planned_files: Set("[]".into()),
                created_at: Set(Utc::now()),
                ..Default::default()
            }
            .insert(&db.conn)
            .await
            .unwrap();
            assert_eq!(run_goes_on_in(&db.conn, "codex", &row).await.unwrap(), goes_on);
        }
        assert!(!run_goes_on_in(&db.conn, "gemini", &row).await.unwrap());

        for (agent, taken) in [("codex", true), ("claude_code", true), ("gemini", false)] {
            let mut edit = draft(folder_id, "t2");
            edit.config["agent_type"] = serde_json::json!(agent);
            let updated = update(&db.conn, t.id, edit).await;
            assert_eq!(updated.is_ok(), taken, "{agent}");
        }
        let kept = get(&db.conn, t.id).await.unwrap();
        assert_eq!(kept.title, "t2");
        assert_eq!(kept.config["agent_type"], "codex");
    }

    #[tokio::test]
    async fn a_deleted_task_cannot_be_edited() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-deleted").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        assert!(soft_delete(&db.conn, t.id, WorkTaskStatus::Todo).await.unwrap());
        assert!(matches!(
            update(&db.conn, t.id, draft(folder_id, "x")).await,
            Err(DbError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_replaced_conversation_keeps_a_selection_of_its_own() {
        use crate::models::AgentType;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-1179-outgoing").await;
        settings_with(&db, folder_id, "codex", "gpt-a").await;
        let t = create(&db.conn, draft(folder_id, "t")).await.unwrap();
        let old = bind_conversation(&db, t.id, folder_id, AgentType::Codex).await;
        let row = get_model(&db.conn, t.id).await.unwrap();
        freeze_outgoing_task_conversation(&db.conn, &row, Some(old + 1000))
            .await
            .unwrap();
        let sel = crate::db::service::conversation_service::get_selector_state(&db.conn, old)
            .await
            .unwrap()
            .expect("frozen");
        assert_eq!(sel.config_values.get("model").map(String::as_str), Some("gpt-a"));

        // Another agent's conversation gets an empty one (replay nothing).
        let other = bind_conversation(&db, t.id, folder_id, AgentType::ClaudeCode).await;
        let row = get_model(&db.conn, t.id).await.unwrap();
        freeze_outgoing_task_conversation(&db.conn, &row, None).await.unwrap();
        let sel = crate::db::service::conversation_service::get_selector_state(&db.conn, other)
            .await
            .unwrap()
            .expect("frozen");
        assert_eq!(sel, crate::models::ConversationSelection::default());
    }
}
