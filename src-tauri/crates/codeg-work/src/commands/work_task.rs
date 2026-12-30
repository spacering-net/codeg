//! Work-task CRUD + engine-dispatched commands. The `*_core` fns are
//! mode-agnostic and shared by the Tauri wrappers and the Axum handlers.
//! Anything that launches, cancels, merges, or touches a worktree routes
//! through the process-global task engine (per-folder git mutex + run_seq
//! generations live there); a process that does not hold the engine lock gets
//! a clean "engine not running" error.

use codeg_protocol::agent::AgentInstanceId;

use crate::acp::chat_bridge::ChatChannelBridge;
use crate::app_error::AppCommandError;
use crate::commands::folders::get_folder_core;
use crate::db::entities::work_task::WorkTaskStatus;
use crate::db::error::DbError;
use crate::db::service::personal_agent_service::stored_instance;
use crate::db::service::{agent_instance_service, work_task_service};
use crate::db::AppDatabase;
use crate::models::{
    AgentPick, FollowUpIntent, WorkTaskChangedFile, WorkTaskDraft, WorkTaskEventInfo,
    WorkTaskExtOrigin, WorkTaskFolderSettings, WorkTaskInfo, WorkTaskTemplateDraft,
    WorkTaskTemplateInfo, WorkTaskUncommittedFile,
};
use crate::web::event_bridge::{
    emit_event, EventEmitter, WorkTaskChange, WORK_TASK_CHANGED_EVENT,
};

fn engine() -> Result<std::sync::Arc<crate::work_task::TaskEngine>, DbError> {
    crate::work_task::engine()
        .ok_or_else(|| DbError::Validation("task engine not running".to_string()))
}

/// Best-effort pump nudge so an auto_process folder reacts to creates, edits,
/// requeues and settings changes without waiting for the reconcile tick. A
/// process not holding the engine lock skips it — the owning process's tick
/// picks the change up from the DB.
pub fn nudge_pump(folder_id: i32) {
    if let Some(engine) = crate::work_task::engine() {
        tokio::spawn(async move { engine.pump_folder(folder_id).await });
    }
}

/// Best-effort sweep of planned starts, for the one case the 15s tick handles
/// visibly late: a time that is already in the past when it is set.
fn nudge_schedule() {
    if let Some(engine) = crate::work_task::engine() {
        tokio::spawn(async move { engine.claim_due_scheduled().await });
    }
}

/// Best-effort merge-pump nudge after a settings change: switching auto-merge
/// on should drain the review backlog now, not at the next reconcile tick.
/// Scope 0 is the global row, which any folder without its own row follows —
/// that one pumps every folder holding reviewed tasks.
fn nudge_merge_pump(folder_id: i32) {
    if let Some(engine) = crate::work_task::engine() {
        let scope = (folder_id != 0).then_some(folder_id);
        tokio::spawn(async move { engine.sweep_merge_backlog(scope).await });
    }
}

// ── shared business logic (both modes) ──────────────────────────────────────

#[codeg_macros::boxed_async]
pub async fn work_task_list_core(
    db: &AppDatabase,
    folder_id: Option<i32>,
    // Only these tasks (see `work_task_service::list_by_ids`); `None` = all.
    ids: Option<Vec<i32>>,
) -> Result<Vec<WorkTaskInfo>, DbError> {
    let mut infos = match ids {
        Some(ids) => work_task_service::list_by_ids(&db.conn, folder_id, &ids).await?,
        None => work_task_service::list(&db.conn, folder_id).await?,
    };
    annotate_worktree_missing(db, &mut infos).await?;
    annotate_agent_type(db, &mut infos).await?;
    if let Some(engine) = crate::work_task::engine() {
        engine.stamp_limit_waits(&mut infos).await;
    }
    Ok(infos)
}

/// One page of [`work_task_list_core`] for the extension gateway's
/// `tasks/list` (`work_task_service::list_page`: keyed on `(sort_order, id)`,
/// archived tasks only with `include_archived`), annotated like the list but
/// only for the page's rows.
#[codeg_macros::boxed_async]
pub async fn work_task_list_page_core(
    db: &AppDatabase,
    folder_id: Option<i32>,
    include_archived: bool,
    after: Option<(i32, i32)>,
    limit: u64,
) -> Result<Vec<WorkTaskInfo>, DbError> {
    let mut infos =
        work_task_service::list_page(&db.conn, folder_id, include_archived, after, limit).await?;
    annotate_worktree_missing(db, &mut infos).await?;
    annotate_agent_type(db, &mut infos).await?;
    Ok(infos)
}

#[codeg_macros::boxed_async]
pub async fn work_task_get_core(db: &AppDatabase, id: i32) -> Result<WorkTaskInfo, DbError> {
    let mut infos = vec![work_task_service::get(&db.conn, id).await?];
    annotate_worktree_missing(db, &mut infos).await?;
    annotate_agent_type(db, &mut infos).await?;
    let mut info = infos.pop().expect("annotated the one row");
    info.conversation_selection = conversation_selection_of(db, &info).await?;
    Ok(info)
}

/// The bound conversation's own model / options (codeg#1179), read
/// server-side for the task editor and detail sheet. A legacy conversation
/// with no stored selection reports the baseline its next connect replays:
/// the task's tuple when it names the conversation's agent, else nothing.
async fn conversation_selection_of(
    db: &AppDatabase,
    info: &WorkTaskInfo,
) -> Result<Option<crate::models::work_task::WorkTaskConversationSelection>, DbError> {
    use crate::db::entities::conversation;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let Some(cid) = info.conversation_id else {
        return Ok(None);
    };
    let Some(row) = conversation::Entity::find_by_id(cid)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(&db.conn)
        .await?
    else {
        return Ok(None);
    };
    let cfg: crate::models::WorkTaskConfig =
        serde_json::from_value(info.config.clone()).unwrap_or_default();
    let (task_agent, _, task_values) =
        work_task_service::resolve_agent_config(&db.conn, info.folder_id, &cfg).await?;
    // By agent alone: a rerun stays on the conversation's source.
    let task_agent = task_agent.as_deref().map(work_task_service::agent_pick_kind);
    let replaces_conversation = match task_agent {
        Some(agent) => !work_task_service::run_goes_on_in(&db.conn, agent, &row).await?,
        None => false,
    };
    let stored = crate::models::ConversationSelection::parse(row.selector_state.as_deref());
    let legacy = stored.is_none();
    let config_values = match stored {
        Some(sel) => sel.in_force().config_values,
        None if task_agent == Some(row.agent_type.as_str()) => task_values,
        None => Default::default(),
    };
    Ok(Some(crate::models::work_task::WorkTaskConversationSelection {
        conversation_id: cid,
        folder_id: row.folder_id,
        agent_instance: stored_instance(&row.agent_type, row.agent_instance.as_deref()),
        agent_type: row.agent_type,
        config_values,
        legacy,
        replaces_conversation,
    }))
}

/// Stamp `worktree_missing` on every row whose recorded worktree can no longer
/// serve a merge: its folder row was removed, or its directory is gone from
/// disk. One batched folder query plus a stat per distinct worktree — cheap
/// enough for every list, and the board needs it live: a reviewed task whose
/// worktree vanished must offer "complete" instead of a merge that can only
/// fail. The stats run on the blocking pool: a slow or hung disk (a network
/// mount) must not stall a runtime thread.
async fn annotate_worktree_missing(
    db: &AppDatabase,
    infos: &mut [WorkTaskInfo],
) -> Result<(), DbError> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let ids: std::collections::BTreeSet<i32> =
        infos.iter().filter_map(|t| t.worktree_folder_id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let live_paths: std::collections::HashMap<i32, String> =
        crate::db::entities::folder::Entity::find()
            .filter(crate::db::entities::folder::Column::Id.is_in(ids.iter().copied()))
            .filter(crate::db::entities::folder::Column::DeletedAt.is_null())
            .all(&db.conn)
            .await?
            .into_iter()
            .map(|f| (f.id, f.path))
            .collect();
    let on_disk: std::collections::HashMap<i32, bool> = tokio::task::spawn_blocking(move || {
        ids.iter()
            .map(|id| {
                let present = live_paths
                    .get(id)
                    .is_some_and(|path| std::path::Path::new(path).exists());
                (*id, present)
            })
            .collect()
    })
    .await
    .map_err(|e| DbError::Io(std::io::Error::other(e)))?;
    for info in infos.iter_mut() {
        if let Some(wt_id) = info.worktree_folder_id {
            info.worktree_missing = !on_disk.get(&wt_id).copied().unwrap_or(false);
        }
    }
    Ok(())
}

/// Stamp `agent_type` and its source (`agent_instance`) on every row: the
/// agent that runs — or ran — this task, which both task views draw beside
/// the title. The client cannot resolve it
/// itself, because an inheriting task's agent lives in the folder's settings
/// rather than on the row, so the whole list is resolved here in three batched
/// queries instead of a lookup per card.
///
/// The engine's own layering (`effective_agent_config`) with the conversation
/// in front: a task that already ran is named by the agent that actually ran
/// it, then by its own override, then by the folder's task settings (its own
/// row wholesale, else the global one — `settings_get_effective`'s rule), then
/// by the folder's default agent. All four empty leaves `None`, which is
/// exactly the state the engine refuses to launch.
async fn annotate_agent_type(db: &AppDatabase, infos: &mut [WorkTaskInfo]) -> Result<(), DbError> {
    use crate::db::entities::{conversation, folder, work_task_settings};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use std::collections::{BTreeSet, HashMap};
    use work_task_service::GLOBAL_SETTINGS_FOLDER_ID;

    if infos.is_empty() {
        return Ok(());
    }

    let conv_ids: BTreeSet<i32> = infos.iter().filter_map(|t| t.conversation_id).collect();
    let conv_agents: HashMap<i32, (String, Option<AgentInstanceId>)> = if conv_ids.is_empty() {
        HashMap::new()
    } else {
        conversation::Entity::find()
            .filter(conversation::Column::Id.is_in(conv_ids.iter().copied()))
            .all(&db.conn)
            .await?
            .into_iter()
            .map(|c| {
                let ran_on = stored_instance(&c.agent_type, c.agent_instance.as_deref());
                (c.id, (c.agent_type, ran_on))
            })
            .collect()
    };

    let folder_ids: BTreeSet<i32> = infos.iter().map(|t| t.folder_id).collect();
    let folder_defaults: HashMap<i32, String> = folder::Entity::find()
        .filter(folder::Column::Id.is_in(folder_ids.iter().copied()))
        .all(&db.conn)
        .await?
        .into_iter()
        .filter_map(|f| f.default_agent_type.map(|agent| (f.id, agent)))
        .collect();

    // Every settings row the list can consult, in one query: the folders it
    // spans plus the global row they fall back to. An unparseable row is
    // dropped rather than defaulted, so it falls through to the global one
    // exactly as `settings_get_effective` would.
    let settings_ids: BTreeSet<i32> = folder_ids
        .iter()
        .copied()
        .chain(std::iter::once(GLOBAL_SETTINGS_FOLDER_ID))
        .collect();
    let settings_agents: HashMap<i32, Option<String>> = work_task_settings::Entity::find()
        .filter(work_task_settings::Column::FolderId.is_in(settings_ids))
        .all(&db.conn)
        .await?
        .into_iter()
        .filter_map(|row| {
            serde_json::from_str::<WorkTaskFolderSettings>(&row.config)
                .ok()
                .map(|settings| (row.folder_id, settings.default_agent_type))
        })
        .collect();

    for info in infos.iter_mut() {
        if let Some((agent, ran_on)) = info.conversation_id.and_then(|id| conv_agents.get(&id)) {
            info.agent_type = Some(agent.clone());
            info.agent_instance = ran_on.clone();
            continue;
        }
        // The other layers name a pick: the agent's wire name ("claude_code",
        // "custom:<id>"), with a source fixed for it (`@slug`) or not.
        let own_override = info
            .config
            .get("agent_type")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        // A folder that saved settings of its own detaches from the global row
        // wholesale — including when its agent field is the empty one.
        let from_settings = settings_agents
            .get(&info.folder_id)
            .or_else(|| settings_agents.get(&GLOBAL_SETTINGS_FOLDER_ID))
            .cloned()
            .flatten();
        // A frozen task runs its own tuple (or none) — never the folder's
        // settings; only a legacy task still resolves them at its launch.
        let frozen = info
            .config
            .get("agent_config_frozen")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let pick = if frozen {
            own_override
        } else {
            own_override
                .or(from_settings)
                .or_else(|| folder_defaults.get(&info.folder_id).cloned())
        };
        info.agent_instance = pick
            .as_deref()
            .and_then(|pick| pick.parse::<AgentPick>().ok())
            .and_then(|pick| pick.fixed);
        // The client keys its icon map on the agent alone.
        info.agent_type = pick.map(|pick| work_task_service::agent_pick_kind(&pick).to_owned());
    }
    Ok(())
}

pub async fn work_task_events_core(
    db: &AppDatabase,
    task_id: i32,
    limit: u64,
) -> Result<Vec<WorkTaskEventInfo>, DbError> {
    work_task_service::list_events(&db.conn, task_id, limit).await
}

#[codeg_macros::boxed_async]
pub async fn work_task_attention_count_core(db: &AppDatabase) -> Result<u64, DbError> {
    work_task_service::attention_count(&db.conn).await
}

/// A task or template names its agent in its config.
async fn let_go_in_config(
    db: &AppDatabase,
    config: &mut serde_json::Value,
) -> Result<(), DbError> {
    match config.get_mut("agent_type") {
        Some(serde_json::Value::String(pick)) => {
            agent_instance_service::let_go_in_pick(&db.conn, pick).await
        }
        _ => Ok(()),
    }
}

#[codeg_macros::boxed_async]
pub async fn work_task_create_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    mut draft: WorkTaskDraft,
) -> Result<WorkTaskInfo, DbError> {
    let_go_in_config(db, &mut draft.config).await?;
    let info = work_task_service::create(&db.conn, draft).await?;
    announce_created(emitter, &info);
    Ok(info)
}

/// `tasks/create` from an extension: the task carries the calling instance
/// (and the source it named) from its insert on — see
/// [`work_task_service::create_for_extension`].
#[codeg_macros::boxed_async]
pub async fn work_task_create_for_extension_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    draft: WorkTaskDraft,
    origin: WorkTaskExtOrigin,
) -> Result<WorkTaskInfo, DbError> {
    let info = work_task_service::create_for_extension(&db.conn, draft, &origin).await?;
    announce_created(emitter, &info);
    Ok(info)
}

/// What every create tells the rest of the app: extensions, the board, and
/// the folder's pump (an auto-processing folder may claim the task at once).
fn announce_created(emitter: &EventEmitter, info: &WorkTaskInfo) {
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: info.id,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id: info.id },
    );
    nudge_pump(info.folder_id);
}

#[codeg_macros::boxed_async]
pub async fn work_task_update_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    chat_channel: &dyn ChatChannelBridge,
    id: i32,
    mut draft: WorkTaskDraft,
    flags: work_task_service::WorkTaskUpdateFlags,
) -> Result<WorkTaskInfo, DbError> {
    let_go_in_config(db, &mut draft.config).await?;
    // Read the pre-edit name first: a session this card already produced was
    // named after it (and locked), so a rename here should carry over — but only
    // while the two are still in sync, which only the OLD name can attest.
    let before = work_task_service::get_model(&db.conn, id).await.ok();

    let info = work_task_service::update_with(&db.conn, id, draft, flags).await?;
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            status: None,
            // An edit never writes the status.
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    if let Some(before) = before {
        rename_task_conversation(emitter, db, chat_channel, &before, &info.title).await;
    }
    nudge_pump(info.folder_id);
    Ok(info)
}

/// Carry a card's rename over to the session it produced. Only reachable from
/// the editable statuses (`todo` / `failed` / `canceled`), so in practice this
/// fires for a task the user is re-shaping after a failed or canceled run.
///
/// Best-effort and deliberately narrow: `retitle_if_unchanged` writes only if
/// the conversation still carries the card's PREVIOUS name, so a session the
/// user renamed by hand keeps the name they chose. A skipped or failed write
/// costs a stale title, never the edit itself.
///
/// A written title is pushed on to the chat channels exactly as
/// `update_conversation_title` does. Engine-minted rows are not off-limits to
/// bindings: Telegram's `/resume <id>` takes ANY conversation id and binds it to
/// the forum topic it was typed in, so a task's session can own a topic whose
/// name would otherwise go stale forever — locked titles never pass through the
/// auto-title path that would re-sync it.
///
/// Known limitation (deliberate): the guard is a VALUE, not provenance, and the
/// card's own edit path is last-writer-wins with no CAS. Two clients editing the
/// same card at the same instant can therefore leave the session on the losing
/// name, and it will not re-sync — the next edit compares against a name the row
/// no longer carries. The cost is a stale display title on a failed/canceled
/// card; telling "the card named this" from "the user named this" apart for real
/// needs a provenance column on `conversation`, which is not worth it here.
async fn rename_task_conversation(
    emitter: &EventEmitter,
    db: &AppDatabase,
    chat_channel: &dyn ChatChannelBridge,
    before: &crate::db::entities::work_task::Model,
    new_title: &str,
) {
    use crate::work_task::engine::conversation_title_for_task;

    let Some(conversation_id) = before.conversation_id else {
        return;
    };
    let (old, new) = (
        conversation_title_for_task(&before.title),
        conversation_title_for_task(new_title),
    );
    if old == new {
        return;
    }
    match crate::db::service::conversation_service::retitle_if_unchanged(
        &db.conn,
        conversation_id,
        &old,
        &new,
    )
    .await
    {
        Ok(true) => {
            crate::commands::conversation_ops::emit_conversation_upsert(
                emitter,
                &db.conn,
                conversation_id,
            )
            .await;
            chat_channel
                .sync_conversation_title_to_channels(&db.conn, conversation_id)
                .await;
        }
        Ok(false) => {}
        Err(e) => tracing::warn!(target: "codeg_lib::commands::work_task", 
            "[work_task] task {}: could not retitle conversation {conversation_id}: {e}",
            before.id
        ),
    }
}

/// How many times a delete re-reads before giving up. A retry only happens when
/// something claimed the task mid-delete; more than a couple in a row means the
/// board is fighting the user, and an error is a better answer than a loop.
const DELETE_ATTEMPTS: usize = 4;

/// Delete a task. An active run is canceled first; `delete_worktree` also
/// removes its worktree (best-effort — a cleanup failure does not block the
/// delete, the worktree just stays on disk). Refused while merging.
///
/// The whole thing runs as converge-then-tombstone rather than
/// decide-once-then-write: three arms can claim a `todo` task out from under
/// this call (the user, the folder's auto-processor, a planned start coming
/// due), and a tombstone written over a generation that just started would
/// leave its freshly minted worktree — and possibly its agent process — behind,
/// with the row that knows about them gone. So the final `soft_delete` is
/// guarded on the status we validated, and losing that guard sends us round
/// again to cancel whatever claimed it.
#[codeg_macros::boxed_async]
pub async fn work_task_delete_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
    delete_worktree: bool,
) -> Result<(), DbError> {
    // Kept only to report the reason if we run out of attempts.
    let mut last_conflict: Option<String> = None;
    for _ in 0..DELETE_ATTEMPTS {
        let task = work_task_service::get_model(&db.conn, id).await?;
        if task.status == WorkTaskStatus::Merging {
            return Err(DbError::Validation(
                "task is merging — wait for it to finish".to_string(),
            ));
        }
        if matches!(
            task.status,
            WorkTaskStatus::Queued
                | WorkTaskStatus::Preparing
                | WorkTaskStatus::Running
                | WorkTaskStatus::AwaitingInput
        ) {
            // `cancel` waits on the engine's per-task lock, which a launch holds
            // across its whole setup — so when it returns, that generation has
            // stopped touching the worktree. A cancel that loses its own CAS
            // just means the task settled by itself; re-read and decide again
            // instead of failing the delete.
            if let Err(e) = engine()?.cancel(id, None).await {
                last_conflict = Some(e);
            }
            continue;
        }
        // Read from THIS pass, not from a stale first look: a run that started
        // and was cancelled above has a worktree the first snapshot never saw.
        if delete_worktree && task.worktree_folder_id.is_some() {
            if let Err(blocked) = engine()?.cleanup_task(id).await {
                if blocked.holds_work {
                    // STOP, rather than the `warn!` a mere failure gets. The
                    // tombstone below is what makes this different from every
                    // other swallowed cleanup: it takes the card, its
                    // `cleanup_state` and its retry entry in one write, so the
                    // worktree the user was told would be deleted would be left
                    // on disk with nothing anywhere left to say why. Refusing
                    // the delete keeps both the files and the way out.
                    return Err(DbError::Validation(crate::work_task::worktree_kept(
                        "Remove them, or clear \"also delete its worktree\" to delete just the \
                         task.",
                    )));
                }
                tracing::warn!(target: "codeg_lib::commands::work_task", 
                    "[work_task] cleanup during delete of task {id}: {}",
                    blocked.message
                );
            }
        }
        if work_task_service::soft_delete(&db.conn, id, task.status).await? {
            codeg_extension::events::emit_backend_event(
                codeg_extension::events::BackendEvent::TaskChanged {
                    task_id: id,
                    folder_id: Some(task.folder_id),
                    status: Some(sea_orm::ActiveEnum::to_value(&task.status)),
                    previous_status: None,
                    deleted: true,
                },
            );
            emit_event(
                emitter,
                WORK_TASK_CHANGED_EVENT,
                WorkTaskChange::Deleted { id },
            );
            return Ok(());
        }
        last_conflict = Some("task was claimed while being deleted".to_string());
    }
    Err(DbError::Validation(last_conflict.unwrap_or_else(|| {
        "task kept changing while being deleted — try again".to_string()
    })))
}

/// Persist the pending column's drag order. `sort_order` also drives the
/// engine's claim/launch order, so reordering queued tasks re-prioritizes them.
pub async fn work_task_reorder_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    folder_id: i32,
    ordered_ids: Vec<i32>,
) -> Result<(), DbError> {
    work_task_service::reorder(&db.conn, folder_id, &ordered_ids).await?;
    emit_event(emitter, WORK_TASK_CHANGED_EVENT, WorkTaskChange::Refresh);
    nudge_pump(folder_id);
    Ok(())
}

#[codeg_macros::boxed_async]
pub async fn work_task_start_core(id: i32) -> Result<(), DbError> {
    engine()?.start(id).await.map_err(DbError::Validation)
}

/// `folder_id: None` = the global sweep — every folder holding todos.
#[codeg_macros::boxed_async]
pub async fn work_task_start_all_core(folder_id: Option<i32>) -> Result<u32, DbError> {
    engine()?
        .start_all(folder_id)
        .await
        .map_err(DbError::Validation)
}

/// failed → queued, optionally with a note explaining what to do differently.
/// `blocks` carries whatever the note box attached out of band (images, pasted
/// bytes) as raw prompt blocks.
#[codeg_macros::boxed_async]
pub async fn work_task_retry_core(
    id: i32,
    note: Option<String>,
    blocks: Vec<serde_json::Value>,
    allow_duplicate_source: bool,
) -> Result<(), DbError> {
    engine()?
        .retry(id, note, blocks, allow_duplicate_source)
        .await
        .map_err(DbError::Validation)
}

/// canceled → todo. Pure DB (no engine needed) — the user starts it again
/// explicitly. A cancel usually had a reason; the optional note carries it into
/// the next run's prompt. `continue_session` picks whether that run resumes the
/// canceled session or starts over in a new one (see `requeue_canceled`).
#[codeg_macros::boxed_async]
pub async fn work_task_requeue_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
    note: Option<String>,
    blocks: Vec<serde_json::Value>,
    allow_duplicate_source: bool,
    continue_session: bool,
) -> Result<(), DbError> {
    if !work_task_service::requeue_canceled(
        &db.conn,
        id,
        note.as_deref(),
        &blocks,
        allow_duplicate_source,
        continue_session,
    )
    .await?
    {
        return Err(DbError::Validation("task is not canceled".to_string()));
    }
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            // Read from the row when projected: the engine may already have
            // moved it on, and an older status sent after a newer one would
            // leave subscribers behind.
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    if let Ok(task) = work_task_service::get_model(&db.conn, id).await {
        nudge_pump(task.folder_id);
    }
    Ok(())
}

/// Plan when a to-do task starts. `scheduled_at` is an RFC 3339 instant (the
/// client sends the time the user picked, converted from its own zone);
/// `None` clears the plan. Pure DB — the engine's schedule tick claims the task
/// when its time comes, and the nudge below covers a time already in the past.
#[codeg_macros::boxed_async]
pub async fn work_task_schedule_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
    scheduled_at: Option<String>,
) -> Result<(), DbError> {
    let at = match scheduled_at.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            chrono::DateTime::parse_from_rfc3339(raw)
                .map_err(|e| DbError::Validation(format!("invalid scheduled_at: {e}")))?
                .with_timezone(&chrono::Utc),
        ),
        None => None,
    };
    if !work_task_service::set_schedule(&db.conn, id, at).await? {
        return Err(DbError::Validation(
            "only to-do tasks can be scheduled".to_string(),
        ));
    }
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    if at.is_some() {
        nudge_schedule();
    }
    Ok(())
}

/// Follow up on a reviewed task. `intent` picks the wording the agent receives;
/// absent means `revise`, the historical "returned with feedback" behaviour.
#[codeg_macros::boxed_async]
pub async fn work_task_return_core(
    id: i32,
    feedback: String,
    intent: Option<String>,
    blocks: Vec<serde_json::Value>,
) -> Result<(), DbError> {
    let intent = FollowUpIntent::from_wire(intent.as_deref()).map_err(DbError::Validation)?;
    let feedback = feedback.trim().to_string();
    // A self-check is a complete instruction on its own, and so is an attached
    // screenshot; everything else is only as good as what the user typed.
    if feedback.is_empty() && blocks.is_empty() && !intent.allows_empty() {
        return Err(DbError::Validation("feedback is required".to_string()));
    }
    engine()?
        .return_task(id, intent, feedback, blocks)
        .await
        .map_err(DbError::Validation)
}

/// Stop a task. `reason` is the user's optional note about WHY — it lands on
/// the `canceled` entry of the progress timeline and nowhere else.
///
/// `delete_worktree` takes the checkout along, the same offer the acceptances
/// make — except here it also destroys the work branch (`cleanup_task` deletes
/// it outright), so a canceled task that was cleaned up has nothing left to
/// requeue INTO; the requeued run starts from a fresh worktree. The dialog
/// defaults the box to off for exactly that reason.
///
/// Cleanup runs AFTER the cancel returns, not inside it: the removal refuses
/// while the task still has a live agent connection, and shedding that
/// connection is the last thing [`Engine::cancel`] does. The gap that opens
/// between the two calls is `cleanup_task`'s own problem, not this one's — it
/// re-reads the row under the task lock precisely so a requeue landing in here
/// cannot have its fresh checkout deleted.
///
/// Best-effort, like the delete path — a git failure flags a retryable
/// `cleanup_state` on the card rather than turning a stop that already happened
/// into an error. Refusals are swallowed here too, and both of them leave the
/// worktree standing (fail-safe) with the reason visible on the board rather
/// than in this return value: either the task was re-claimed while we were
/// stopping it — the requeue that saved the checkout is itself on the board —
/// or it still holds uncommitted files, which `cleanup_task` flags as a
/// retryable `cleanup_state`. A stop interrupts a working agent, so the second
/// is the common one, and turning it into an error would report the stop that
/// already happened as failed.
/// `expect_run_seq`: the run the dialog asking showed — one run again since
/// is left running (`None`: whatever runs now).
#[codeg_macros::boxed_async]
pub async fn work_task_cancel_core(
    id: i32,
    reason: Option<String>,
    delete_worktree: bool,
    expect_run_seq: Option<i32>,
) -> Result<(), DbError> {
    let engine = engine()?;
    let run = engine
        .cancel_seen(id, expect_run_seq, reason)
        .await
        .map_err(DbError::Validation)?;
    // The worktree of the run it canceled: one run again since is the new
    // run's.
    if delete_worktree {
        if let Err(blocked) = engine.cleanup_task_of_run(id, Some(run)).await {
            tracing::warn!(target: "codeg_lib::commands::work_task", 
                "[work_task] cleanup during cancel of task {id}: {}",
                blocked.message
            );
        }
    }
    Ok(())
}

/// Stop waiting for the background work a running task's agent left going
/// when its turn ended, and settle the task now: the engine holds such a run
/// open until that work (and the agent's own follow-up to it) finishes, and
/// this is the way out when it never will — a dev server, a watcher. The work
/// still running ends with the agent's connection.
pub async fn work_task_stop_background_wait_core(id: i32) -> Result<(), DbError> {
    engine()?
        .stop_background_wait(id)
        .await
        .map_err(DbError::Validation)
}

/// Send guidance ("引导") to a running task's agent, into its own live
/// session, at once: into the running turn where the agent can take it, else
/// as a new turn — the running one stopped for it. The run carries on either
/// way, with no cancel and re-queue. `blocks` are out-of-band attachments
/// (images, pasted bytes) riding beside `text`. Returns how it was delivered.
///
/// `expect_run_seq`: the run the user wrote it for — a task run again since
/// is refused, never guided with words meant for an earlier run.
#[codeg_macros::boxed_async]
pub async fn work_task_guide_core(
    id: i32,
    text: String,
    blocks: Vec<serde_json::Value>,
    expect_run_seq: Option<i32>,
) -> Result<crate::work_task::GuideDelivery, DbError> {
    // Detached, so a caller that goes away (an HTTP client disconnecting)
    // cannot cut a guidance off halfway — between stopping the agent's turn,
    // or taking a held run's wait, and sending the turn that follows.
    let engine = engine()?;
    tokio::spawn(async move { engine.guide(id, text, blocks, expect_run_seq).await })
        .await
        .map_err(|e| DbError::Validation(format!("guidance task failed: {e}")))?
        .map_err(DbError::Validation)
}

/// Add a note for the next run of a task waiting to run again (to do, or
/// queued) — guidance that found the run already over and the task
/// re-queued. The next launch gives it to the agent after the note the task
/// was re-queued with.
#[codeg_macros::boxed_async]
pub async fn work_task_add_note_core(
    id: i32,
    text: String,
    blocks: Vec<serde_json::Value>,
) -> Result<(), DbError> {
    engine()?
        .add_run_note(id, text, blocks)
        .await
        .map_err(DbError::Validation)
}

/// Dispatch the merge generation: the agent lands the task in its session and
/// the outcome rides the `task://changed` events (merging → done, or back to
/// review with a readable error). This awaits only the dispatch (validation +
/// agent spawn), so refused merges surface directly in the dialog.
/// `message: None` = the agent writes the commit message itself;
/// `instructions: None` = the user added nothing beyond the standing recipe.
///
/// Returns `true` when the merge was QUEUED instead of started — the folder was
/// already landing another task, and this one goes in as soon as that finishes.
///
/// `expect_run_seq`: the run the dialog asking showed — a task run again
/// since is refused (`None`: the run in review now).
#[codeg_macros::boxed_async]
pub async fn work_task_merge_core(
    id: i32,
    message: Option<String>,
    delete_worktree: bool,
    instructions: Option<String>,
    expect_run_seq: Option<i32>,
) -> Result<bool, DbError> {
    engine()?
        .merge_task_seen(id, expect_run_seq, message, delete_worktree, instructions)
        .await
        .map(|dispatch| dispatch.is_queued())
        .map_err(DbError::Validation)
}

/// Withdraw a merge that is waiting in the folder's queue (the task stays in
/// review, untouched). Pure DB — no engine needed: the pump only ever reads
/// intents that are still on the row.
pub async fn work_task_merge_unqueue_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
) -> Result<(), DbError> {
    if !work_task_service::unqueue_merge(&db.conn, id).await? {
        return Err(DbError::Validation(
            "this task is not waiting to merge".to_string(),
        ));
    }
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    Ok(())
}

/// Accept a reviewed task by delivering it to a forge: an issue's task opens
/// (or adopts) a pull request for its own branch, a pull request's task pushes
/// onto that pull request's branch, and a task without forge provenance opens
/// one on the repository its project's `origin` names. Returns the pull
/// request URL.
///
/// Unlike the merge dispatch this awaits the WHOLE operation — a push plus two
/// REST calls, no agent — so both success and failure land in the caller's
/// dialog. Every gate is inside the engine, where a direct API call cannot
/// route around it.
///
/// `mark_done` (default `true`: what every delivery did before the choice
/// existed) finishes the task; `false` keeps it in review with the pull
/// request recorded, for another round that pushes into the same pull request.
///
/// `delete_worktree` takes the checkout along once a delivery that finishes
/// the task lands, the same offer the merge and complete acceptances make. It
/// never changes the result: a removal that fails leaves a retryable
/// `cleanup_state` on the card and the delivered URL still comes back.
///
/// `closes` is which issues the pull request closes, for a task made from
/// several related issues only — chosen at its first delivery and fixed from
/// then on (see `engine::closing_list`). `None` keeps the list already fixed,
/// or closes them all on a first delivery.
///
/// `commit_message` commits what the agent left uncommitted in the worktree
/// (see [`work_task_uncommitted_files_core`]) before the push; `None` refuses
/// a dirty worktree, which is what every client did before the choice existed.
///
/// `pr_body` is the description the user approved in the delivery dialog; the
/// engine puts its own closing references and provenance line after it. `None`
/// (or blank) opens the pull request with the fixed body every delivery had
/// before the field existed.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn work_task_deliver_pr_core(
    id: i32,
    pr_title: Option<String>,
    draft: bool,
    delete_worktree: bool,
    mark_done: Option<bool>,
    closes: Option<Vec<i64>>,
    commit_message: Option<String>,
    expect_run_seq: Option<i32>,
    pr_body: Option<String>,
) -> Result<String, DbError> {
    engine()?
        .deliver_pr_seen(
            id,
            expect_run_seq,
            crate::work_task::engine::PrText {
                title: pr_title,
                body: pr_body,
            },
            draft,
            delete_worktree,
            mark_done.unwrap_or(true),
            closes,
            commit_message,
        )
        .await
        .map_err(DbError::Validation)
}

/// Finish a reviewed task that has nothing to land (review → done, no merge),
/// optionally removing its worktree. Refused when the worktree turns out to
/// hold changes after all — that task belongs on the merge path.
#[codeg_macros::boxed_async]
pub async fn work_task_complete_core(id: i32, delete_worktree: bool) -> Result<(), DbError> {
    engine()?
        .complete_task(id, delete_worktree)
        .await
        .map_err(DbError::Validation)
}

/// The user's answer about the thread comment of a forge-sourced task in
/// review, given in the acceptance dialog right before the acceptance itself:
/// whether a comment is posted when the task finishes, and the reply it
/// carries for each of the task's items (an item left out, or left blank,
/// gets the outcome line alone). Pure DB, like the trigger dialog's own
/// switch it overrides.
///
/// The text is the user's: kept as typed (normalized and capped, see
/// `forge::thread_reply::normalize_user_reply`), never re-sanitized — what they
/// see in the dialog is what gets posted. Replies for numbers the task does not
/// handle are dropped.
///
/// `run_seq` is the generation the dialog was showing. The dialogs send their
/// answer before EVERY acceptance, changed or not, so this is also what binds
/// an acceptance to the reply on screen: a task sent back and reviewed again
/// meanwhile has a newer draft, and the answer is refused rather than letting
/// the acceptance post a reply nobody read.
#[codeg_macros::boxed_async]
pub async fn work_task_set_writeback_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
    run_seq: i32,
    writeback: bool,
    drafts: std::collections::BTreeMap<i64, String>,
) -> Result<(), DbError> {
    let task = work_task_service::get_model(&db.conn, id).await?;
    let items = task
        .source_meta
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::forge::ForgeSourceMeta>(s).ok())
        .map(|meta| meta.item_numbers())
        .ok_or_else(|| {
            DbError::Validation("this task did not come from an issue or pull request".to_string())
        })?;
    let drafts = crate::forge::thread_reply::drafts_json(
        drafts,
        &items,
        crate::forge::thread_reply::normalize_user_reply,
    );
    if !work_task_service::set_writeback(&db.conn, id, run_seq, writeback, drafts.as_deref())
        .await?
    {
        return Err(DbError::Validation(
            "the task changed since this dialog opened (it left review or ran again) — \
             nothing was accepted; reopen it to see the current reply"
                .to_string(),
        ));
    }
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    Ok(())
}

/// Archive / unarchive a terminal task (pure DB; no engine needed). Archived
/// tasks leave the default board view and the attention badge.
#[codeg_macros::boxed_async]
pub async fn work_task_archive_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
    archived: bool,
) -> Result<(), DbError> {
    if !work_task_service::set_archived(&db.conn, id, archived).await? {
        return Err(DbError::Validation(if archived {
            "only finished tasks can be archived".to_string()
        } else {
            "task is not archived".to_string()
        }));
    }
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    Ok(())
}

/// Put a reviewed / failed task aside to handle later (`deferred = true`), or
/// bring it back to "needs you" (pure DB; no engine needed). A deferred task
/// waits under Done and leaves the attention badge, but stays resumable as it
/// was: its follow-up, retry or merge picks it back up and clears the mark.
#[codeg_macros::boxed_async]
pub async fn work_task_defer_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    id: i32,
    deferred: bool,
) -> Result<(), DbError> {
    if !work_task_service::set_deferred(&db.conn, id, deferred).await? {
        return Err(DbError::Validation(if deferred {
            "only a reviewed or failed task can be put aside — and not while it is archived or \
             waiting to merge"
                .to_string()
        } else {
            "task is not put aside".to_string()
        }));
    }
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::TaskChanged {
            task_id: id,
            folder_id: None,
            status: None,
            previous_status: None,
            deleted: false,
        },
    );
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Upsert { id },
    );
    Ok(())
}

pub async fn work_task_cleanup_core(id: i32) -> Result<(), DbError> {
    engine()?
        .cleanup_task(id)
        .await
        .map_err(|blocked| DbError::Validation(blocked.message))
}

/// Diff of the task worktree vs. the base its branch sits on
/// ([`crate::work_task::engine::branch_base`]: the recorded `base_sha`, moved
/// forward only once the branch absorbed base content — so the view stays put
/// while the base branch advances, and base content the agent merged in is not
/// shown as the task's change). `file = None` → full patch.
///
/// Uncommitted work is part of it: the agent is told to commit, but nothing
/// enforces that before the task reaches review (the merge generation and the
/// delivery dialog commit the leftovers themselves), so a review that showed
/// only committed work would be reviewing half the task.
/// New files therefore render as `new file mode` hunks rather than as an empty
/// diff — see [`crate::work_task::git::diff_patch_with_untracked`].
#[codeg_macros::boxed_async]
pub async fn work_task_diff_core(
    db: &AppDatabase,
    id: i32,
    file: Option<String>,
) -> Result<String, AppCommandError> {
    let task = work_task_service::get_model(&db.conn, id)
        .await
        .map_err(AppCommandError::from)?;
    let wt_id = task
        .worktree_folder_id
        .ok_or_else(|| AppCommandError::not_found("task has no worktree"))?;
    let wt = get_folder_core(db, wt_id)
        .await
        .map_err(AppCommandError::from)?;
    let base = crate::work_task::engine::branch_base(&wt.path, &task)
        .await
        .ok_or_else(|| AppCommandError::not_found("task has no recorded base"))?;
    crate::work_task::git::diff_patch_with_untracked(&wt.path, &base, file.as_deref()).await
}

/// The file list behind that diff — same base, same "uncommitted work counts"
/// rule, so the drawer's list and the row's counters cannot tell two different
/// stories about the same task.
pub async fn work_task_changed_files_core(
    db: &AppDatabase,
    id: i32,
) -> Result<Vec<WorkTaskChangedFile>, AppCommandError> {
    let task = work_task_service::get_model(&db.conn, id)
        .await
        .map_err(AppCommandError::from)?;
    let Some(wt_id) = task.worktree_folder_id else {
        return Ok(vec![]);
    };
    if task.base_sha.is_none() && task.base_branch.is_none() {
        return Ok(vec![]);
    }
    let wt = get_folder_core(db, wt_id)
        .await
        .map_err(AppCommandError::from)?;
    let Some(base) = crate::work_task::engine::branch_base(&wt.path, &task).await else {
        return Ok(vec![]);
    };
    crate::work_task::git::diff_numstat_with_untracked(&wt.path, &base).await
}

/// What the task's worktree holds uncommitted — the files a delivery would
/// commit first (see [`work_task_deliver_pr_core`]). Empty when the task has
/// no worktree; a git error is an error, so the dialog never reads a question
/// git refused to answer as "clean".
pub async fn work_task_uncommitted_files_core(
    db: &AppDatabase,
    id: i32,
) -> Result<Vec<WorkTaskUncommittedFile>, AppCommandError> {
    let task = work_task_service::get_model(&db.conn, id)
        .await
        .map_err(AppCommandError::from)?;
    let Some(wt_id) = task.worktree_folder_id else {
        return Ok(vec![]);
    };
    let wt = get_folder_core(db, wt_id)
        .await
        .map_err(AppCommandError::from)?;
    crate::work_task::git::uncommitted_files(&wt.path).await
}

#[codeg_macros::boxed_async]
pub async fn work_task_settings_get_core(
    db: &AppDatabase,
    folder_id: i32,
) -> Result<WorkTaskFolderSettings, DbError> {
    work_task_service::settings_get(&db.conn, folder_id).await
}

/// Effective settings after the folder → global → built-in fallback — what
/// the engine will actually use for this folder (editor prefill, merge dialog
/// seeding).
pub async fn work_task_settings_effective_core(
    db: &AppDatabase,
    folder_id: i32,
) -> Result<WorkTaskFolderSettings, DbError> {
    work_task_service::settings_get_effective(&db.conn, folder_id).await
}

/// The folder's own settings row, or `None` when it follows the global
/// defaults — the settings dialog's source-of-truth probe.
pub async fn work_task_settings_get_own_core(
    db: &AppDatabase,
    folder_id: i32,
) -> Result<Option<WorkTaskFolderSettings>, DbError> {
    work_task_service::settings_get_own(&db.conn, folder_id).await
}

#[codeg_macros::boxed_async]
pub async fn work_task_settings_set_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    folder_id: i32,
    mut settings: WorkTaskFolderSettings,
) -> Result<(), DbError> {
    if let Some(pick) = settings.default_agent_type.as_mut() {
        agent_instance_service::let_go_in_pick(&db.conn, pick).await?;
    }
    work_task_service::settings_set(&db.conn, folder_id, &settings).await?;
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Settings { folder_id },
    );
    nudge_pump(folder_id);
    nudge_merge_pump(folder_id);
    Ok(())
}

/// Remove the folder's own settings row — it reverts to the global defaults.
/// Same nudges as a set: auto-process/concurrency may effectively change.
pub async fn work_task_settings_delete_core(
    emitter: &EventEmitter,
    db: &AppDatabase,
    folder_id: i32,
) -> Result<(), DbError> {
    work_task_service::settings_delete(&db.conn, folder_id).await?;
    emit_event(
        emitter,
        WORK_TASK_CHANGED_EVENT,
        WorkTaskChange::Settings { folder_id },
    );
    nudge_pump(folder_id);
    // Reverting to the global row can also switch auto-merge ON for this
    // folder (the global row may carry it) — same drain-now semantics.
    nudge_merge_pump(folder_id);
    Ok(())
}

pub async fn work_task_template_list_core(
    db: &AppDatabase,
) -> Result<Vec<WorkTaskTemplateInfo>, DbError> {
    work_task_service::template_list(&db.conn).await
}

#[codeg_macros::boxed_async]
pub async fn work_task_template_save_core(
    db: &AppDatabase,
    mut draft: WorkTaskTemplateDraft,
) -> Result<WorkTaskTemplateInfo, DbError> {
    let_go_in_config(db, &mut draft.config).await?;
    work_task_service::template_save(&db.conn, &draft).await
}

pub async fn work_task_template_delete_core(db: &AppDatabase, id: i32) -> Result<(), DbError> {
    work_task_service::template_delete(&db.conn, id).await
}

// ── Tauri command wrappers (desktop only) ───────────────────────────────────

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_list(
    db: tauri::State<'_, AppDatabase>,
    folder_id: Option<i32>,
    ids: Option<Vec<i32>>,
) -> Result<Vec<WorkTaskInfo>, DbError> {
    work_task_list_core(&db, folder_id, ids).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_get(
    db: tauri::State<'_, AppDatabase>,
    id: i32,
) -> Result<WorkTaskInfo, DbError> {
    work_task_get_core(&db, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_events(
    db: tauri::State<'_, AppDatabase>,
    task_id: i32,
    limit: Option<u64>,
) -> Result<Vec<WorkTaskEventInfo>, DbError> {
    work_task_events_core(&db, task_id, limit.unwrap_or(500)).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_attention_count(
    db: tauri::State<'_, AppDatabase>,
) -> Result<u64, DbError> {
    work_task_attention_count_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_create(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    draft: WorkTaskDraft,
) -> Result<WorkTaskInfo, DbError> {
    work_task_create_core(&EventEmitter::from_app(&app), &db, draft).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_reorder(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
    ordered_ids: Vec<i32>,
) -> Result<(), DbError> {
    work_task_reorder_core(&EventEmitter::from_app(&app), &db, folder_id, ordered_ids).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_delete(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    delete_worktree: Option<bool>,
) -> Result<(), DbError> {
    work_task_delete_core(
        &EventEmitter::from_app(&app),
        &db,
        id,
        delete_worktree.unwrap_or(false),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_start(id: i32) -> Result<(), DbError> {
    work_task_start_core(id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_start_all(folder_id: Option<i32>) -> Result<u32, DbError> {
    work_task_start_all_core(folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_retry(
    id: i32,
    note: Option<String>,
    blocks: Option<Vec<serde_json::Value>>,
    allow_duplicate_source: Option<bool>,
) -> Result<(), DbError> {
    work_task_retry_core(
        id,
        note,
        blocks.unwrap_or_default(),
        allow_duplicate_source.unwrap_or(false),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_requeue(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    note: Option<String>,
    blocks: Option<Vec<serde_json::Value>>,
    allow_duplicate_source: Option<bool>,
    continue_session: Option<bool>,
) -> Result<(), DbError> {
    work_task_requeue_core(
        &EventEmitter::from_app(&app),
        &db,
        id,
        note,
        blocks.unwrap_or_default(),
        allow_duplicate_source.unwrap_or(false),
        continue_session.unwrap_or(false),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_schedule(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    scheduled_at: Option<String>,
) -> Result<(), DbError> {
    work_task_schedule_core(&EventEmitter::from_app(&app), &db, id, scheduled_at).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_return(
    id: i32,
    feedback: String,
    intent: Option<String>,
    blocks: Option<Vec<serde_json::Value>>,
) -> Result<(), DbError> {
    work_task_return_core(id, feedback, intent, blocks.unwrap_or_default()).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_cancel(
    id: i32,
    reason: Option<String>,
    delete_worktree: Option<bool>,
    expect_run_seq: Option<i32>,
) -> Result<(), DbError> {
    work_task_cancel_core(id, reason, delete_worktree.unwrap_or(false), expect_run_seq).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_stop_background_wait(id: i32) -> Result<(), DbError> {
    work_task_stop_background_wait_core(id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_guide(
    id: i32,
    text: String,
    blocks: Option<Vec<serde_json::Value>>,
    expect_run_seq: Option<i32>,
) -> Result<crate::work_task::GuideDelivery, DbError> {
    work_task_guide_core(id, text, blocks.unwrap_or_default(), expect_run_seq).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_add_note(
    id: i32,
    text: String,
    blocks: Option<Vec<serde_json::Value>>,
) -> Result<(), DbError> {
    work_task_add_note_core(id, text, blocks.unwrap_or_default()).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_merge(
    id: i32,
    message: Option<String>,
    delete_worktree: bool,
    instructions: Option<String>,
    expect_run_seq: Option<i32>,
) -> Result<bool, DbError> {
    work_task_merge_core(id, message, delete_worktree, instructions, expect_run_seq).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_merge_unqueue(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
) -> Result<(), DbError> {
    work_task_merge_unqueue_core(&EventEmitter::from_app(&app), &db, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn work_task_deliver_pr(
    id: i32,
    pr_title: Option<String>,
    draft: bool,
    delete_worktree: bool,
    mark_done: Option<bool>,
    closes: Option<Vec<i64>>,
    commit_message: Option<String>,
    expect_run_seq: Option<i32>,
    pr_body: Option<String>,
) -> Result<String, DbError> {
    work_task_deliver_pr_core(
        id,
        pr_title,
        draft,
        delete_worktree,
        mark_done,
        closes,
        commit_message,
        expect_run_seq,
        pr_body,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_complete(id: i32, delete_worktree: bool) -> Result<(), DbError> {
    work_task_complete_core(id, delete_worktree).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_set_writeback(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    run_seq: i32,
    writeback: bool,
    drafts: std::collections::BTreeMap<i64, String>,
) -> Result<(), DbError> {
    work_task_set_writeback_core(&EventEmitter::from_app(&app), &db, id, run_seq, writeback, drafts)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_archive(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    archived: bool,
) -> Result<(), DbError> {
    work_task_archive_core(&EventEmitter::from_app(&app), &db, id, archived).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_defer(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    deferred: bool,
) -> Result<(), DbError> {
    work_task_defer_core(&EventEmitter::from_app(&app), &db, id, deferred).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_cleanup(id: i32) -> Result<(), DbError> {
    work_task_cleanup_core(id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_diff(
    db: tauri::State<'_, AppDatabase>,
    id: i32,
    file: Option<String>,
) -> Result<String, AppCommandError> {
    work_task_diff_core(&db, id, file).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_changed_files(
    db: tauri::State<'_, AppDatabase>,
    id: i32,
) -> Result<Vec<WorkTaskChangedFile>, AppCommandError> {
    work_task_changed_files_core(&db, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_uncommitted_files(
    db: tauri::State<'_, AppDatabase>,
    id: i32,
) -> Result<Vec<WorkTaskUncommittedFile>, AppCommandError> {
    work_task_uncommitted_files_core(&db, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_settings_get(
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
) -> Result<WorkTaskFolderSettings, DbError> {
    work_task_settings_get_core(&db, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_settings_effective(
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
) -> Result<WorkTaskFolderSettings, DbError> {
    work_task_settings_effective_core(&db, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_settings_get_own(
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
) -> Result<Option<WorkTaskFolderSettings>, DbError> {
    work_task_settings_get_own_core(&db, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_settings_set(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
    settings: WorkTaskFolderSettings,
) -> Result<(), DbError> {
    work_task_settings_set_core(&EventEmitter::from_app(&app), &db, folder_id, settings).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_settings_delete(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
) -> Result<(), DbError> {
    work_task_settings_delete_core(&EventEmitter::from_app(&app), &db, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_template_list(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<WorkTaskTemplateInfo>, DbError> {
    work_task_template_list_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_template_save(
    db: tauri::State<'_, AppDatabase>,
    draft: WorkTaskTemplateDraft,
) -> Result<WorkTaskTemplateInfo, DbError> {
    work_task_template_save_core(&db, draft).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_template_delete(
    db: tauri::State<'_, AppDatabase>,
    id: i32,
) -> Result<(), DbError> {
    work_task_template_delete_core(&db, id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::folder_service;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::agent::AgentType;

    fn draft(folder_id: i32, title: &str, agent: Option<&str>) -> WorkTaskDraft {
        WorkTaskDraft {
            folder_id,
            title: title.to_string(),
            config: serde_json::json!({
                "display_text": "do the thing",
                "prompt_blocks": [{ "type": "text", "text": "do the thing" }],
                "agent_type": agent,
            }),
        }
    }

    async fn agent_of(db: &AppDatabase, task_id: i32) -> Option<String> {
        work_task_get_core(db, task_id).await.unwrap().agent_type
    }

    /// The list must name each task's agent the way the ENGINE would pick it
    /// (`effective_agent_config`), or the views draw a mark for an agent that
    /// never runs. A task keeps the agent it was created with (codeg#1179):
    /// later task settings never move it.
    #[tokio::test]
    async fn agent_type_is_stamped_with_the_engines_own_layering() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-agent").await;
        folder_service::update_folder_default_agent(
            &db.conn,
            folder_id,
            Some(AgentType::ClaudeCode),
        )
        .await
        .unwrap();

        let overridden = work_task_service::create(&db.conn, draft(folder_id, "a", Some("codex")))
            .await
            .unwrap();
        let inheriting = work_task_service::create(&db.conn, draft(folder_id, "b", None))
            .await
            .unwrap();

        // Nothing between the task and its folder yet.
        assert_eq!(agent_of(&db, overridden.id).await.as_deref(), Some("codex"));
        assert_eq!(
            agent_of(&db, inheriting.id).await.as_deref(),
            Some("claude_code")
        );

        // Task settings saved afterwards move neither: both were frozen with
        // what they were created with.
        let settings = WorkTaskFolderSettings {
            default_agent_type: Some("grok".to_string()),
            ..Default::default()
        };
        work_task_service::settings_set(&db.conn, folder_id, &settings)
            .await
            .unwrap();
        assert_eq!(agent_of(&db, overridden.id).await.as_deref(), Some("codex"));
        assert_eq!(
            agent_of(&db, inheriting.id).await.as_deref(),
            Some("claude_code")
        );
        // A task created now takes them.
        let later = work_task_service::create(&db.conn, draft(folder_id, "c", None))
            .await
            .unwrap();
        assert_eq!(agent_of(&db, later.id).await.as_deref(), Some("grok"));

        // Once the task has actually run, the agent that ran it wins over
        // every configured layer — including the task's own override.
        let conversation_id = seed_conversation(&db, folder_id, AgentType::Gemini).await;
        let run_seq =
            work_task_service::claim_for_run(&db.conn, overridden.id, WorkTaskStatus::Todo, "user")
                .await
                .unwrap()
                .unwrap();
        assert!(work_task_service::begin_setup(&db.conn, overridden.id, run_seq)
            .await
            .unwrap());
        assert!(
            work_task_service::mark_running(&db.conn, overridden.id, run_seq, conversation_id, "c1")
                .await
                .unwrap()
        );
        assert_eq!(agent_of(&db, overridden.id).await.as_deref(), Some("gemini"));

        // A list stamps every row the same way a get does.
        let listed = work_task_list_core(&db, Some(folder_id), None).await.unwrap();
        let stamped: Vec<Option<String>> = listed.into_iter().map(|t| t.agent_type).collect();
        assert!(stamped.iter().all(|a| a.is_some()), "{stamped:?}");
    }

    /// A task's source is stamped beside its agent, never inside it: the one
    /// its pick fixes until it runs, then its conversation's — which a rerun
    /// stays on, so a different one never reads as a changed agent.
    #[tokio::test]
    async fn the_source_is_stamped_beside_the_agent() {
        use crate::db::entities::conversation;
        use sea_orm::{ActiveModelTrait, EntityTrait, Set};

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-agent-source").await;
        folder_service::update_folder_default_agent(
            &db.conn,
            folder_id,
            Some(AgentType::ClaudeCode),
        )
        .await
        .unwrap();
        let stamped = |info: &WorkTaskInfo| {
            (
                info.agent_type.clone().unwrap(),
                info.agent_instance.as_ref().map(ToString::to_string),
            )
        };
        let pair = |agent: &str, source: Option<&str>| {
            (agent.to_string(), source.map(str::to_string))
        };

        let own_settings =
            work_task_service::create(&db.conn, draft(folder_id, "d", Some("codex@own")))
                .await
                .unwrap();
        let own = work_task_service::create(&db.conn, draft(folder_id, "a", Some("codex@work")))
            .await
            .unwrap();
        let plain = work_task_service::create(&db.conn, draft(folder_id, "b", Some("codex")))
            .await
            .unwrap();
        let inheriting = work_task_service::create(&db.conn, draft(folder_id, "c", None))
            .await
            .unwrap();
        for (id, expected) in [
            (own.id, pair("codex", Some("codex@work"))),
            (own_settings.id, pair("codex", Some("codex"))),
            (plain.id, pair("codex", None)),
            (inheriting.id, pair("claude_code", None)),
        ] {
            assert_eq!(stamped(&work_task_get_core(&db, id).await.unwrap()), expected);
        }

        // Its conversation runs on another source of the same agent.
        let conversation_id = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let mut row: conversation::ActiveModel = conversation::Entity::find_by_id(conversation_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.agent_instance = Set(Some("codex@home".to_owned()));
        row.update(&db.conn).await.unwrap();
        let run_seq =
            work_task_service::claim_for_run(&db.conn, own.id, WorkTaskStatus::Todo, "user")
                .await
                .unwrap()
                .unwrap();
        assert!(work_task_service::begin_setup(&db.conn, own.id, run_seq)
            .await
            .unwrap());
        assert!(
            work_task_service::mark_running(&db.conn, own.id, run_seq, conversation_id, "c1")
                .await
                .unwrap()
        );
        let ran = work_task_get_core(&db, own.id).await.unwrap();
        assert_eq!(stamped(&ran), pair("codex", Some("codex@home")));
        let selection = ran.conversation_selection.unwrap();
        assert_eq!(selection.agent_type, "codex");
        assert_eq!(selection.agent_instance.unwrap().to_string(), "codex@home");
        assert!(!selection.replaces_conversation);
    }

    /// A list narrowed to some ids says of them what the whole list does, and
    /// leaves out what the whole list leaves out — which is how a client
    /// learns a task it asked about is gone.
    #[tokio::test]
    async fn a_list_of_ids_is_those_rows_of_the_whole_list() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-list-ids").await;
        let mut ids = Vec::new();
        for title in ["a", "b", "c"] {
            let task = work_task_service::create(&db.conn, draft(folder_id, title, Some("codex")))
                .await
                .unwrap();
            ids.push(task.id);
        }
        assert!(
            work_task_service::soft_delete(&db.conn, ids[1], WorkTaskStatus::Todo)
                .await
                .unwrap()
        );

        let whole = work_task_list_core(&db, None, None).await.unwrap();
        assert_eq!(whole.iter().map(|t| t.id).collect::<Vec<_>>(), [ids[0], ids[2]]);

        let some = work_task_list_core(&db, None, Some(vec![ids[1], ids[2], 9999]))
            .await
            .unwrap();
        assert_eq!(some.iter().map(|t| t.id).collect::<Vec<_>>(), [ids[2]]);
        assert_eq!(
            serde_json::to_value(&some[0]).unwrap(),
            serde_json::to_value(&whole[1]).unwrap()
        );

        let none = work_task_list_core(&db, None, Some(Vec::new())).await.unwrap();
        assert!(none.is_empty());
    }

    /// A folder with no default and no settings anywhere leaves the field
    /// empty rather than guessing — the same state the engine refuses to
    /// launch, which both views draw as a placeholder. Settings added later
    /// do not configure it silently (it was frozen with no agent).
    #[tokio::test]
    async fn agent_type_is_none_when_nothing_is_configured() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-agent-none").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "a", None))
            .await
            .unwrap();
        assert_eq!(agent_of(&db, task.id).await, None);

        // The global settings row is what a folder without its own follows.
        let settings = WorkTaskFolderSettings {
            default_agent_type: Some("cursor".to_string()),
            ..Default::default()
        };
        work_task_service::settings_set(
            &db.conn,
            work_task_service::GLOBAL_SETTINGS_FOLDER_ID,
            &settings,
        )
        .await
        .unwrap();
        assert_eq!(agent_of(&db, task.id).await, None);
        let later = work_task_service::create(&db.conn, draft(folder_id, "b", None))
            .await
            .unwrap();
        assert_eq!(agent_of(&db, later.id).await.as_deref(), Some("cursor"));
    }

    fn test_emitter() -> EventEmitter {
        EventEmitter::test_web_only(std::sync::Arc::new(
            crate::web::event_bridge::WebEventBroadcaster::new(),
        ))
    }

    /// Stands in for the root package's chat channels: records the
    /// conversations whose title a task edit hands on, and syncs nothing — no
    /// network, no waiting.
    #[derive(Default)]
    struct TestChannels {
        spawned: std::sync::Mutex<Vec<i32>>,
        synced: std::sync::Mutex<Vec<i32>>,
    }

    #[async_trait::async_trait]
    impl ChatChannelBridge for TestChannels {
        fn spawn_sync_conversation_title_until_current(
            &self,
            _conn: sea_orm::DatabaseConnection,
            conversation_id: i32,
        ) {
            self.spawned.lock().unwrap().push(conversation_id);
        }

        async fn sync_conversation_title_to_channels(
            &self,
            _conn: &sea_orm::DatabaseConnection,
            conversation_id: i32,
        ) {
            self.synced.lock().unwrap().push(conversation_id);
        }
    }

    fn test_channels() -> TestChannels {
        TestChannels::default()
    }

    /// The state the engine leaves behind once a card has produced a session.
    async fn bind_conversation(db: &AppDatabase, task_id: i32, conversation_id: i32) {
        use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};
        let row = crate::db::entities::work_task::Entity::find_by_id(task_id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("task row");
        let mut active = row.into_active_model();
        active.conversation_id = Set(Some(conversation_id));
        active.update(&db.conn).await.unwrap();
    }

    async fn conversation_title(db: &AppDatabase, id: i32) -> Option<String> {
        crate::db::service::conversation_service::get_by_id(&db.conn, id)
            .await
            .unwrap()
            .title
    }

    /// Renaming a card renames the session it produced: the two must not drift
    /// apart, or the sidebar goes back to showing a name nothing on the board
    /// answers to (issue #495).
    #[tokio::test]
    async fn renaming_a_task_renames_the_session_it_produced() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-retitle").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "Fix login", None))
            .await
            .unwrap();
        let conv = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        crate::db::service::conversation_service::update_title(
            &db.conn,
            conv,
            "Fix login".to_string(),
        )
        .await
        .unwrap();
        bind_conversation(&db, task.id, conv).await;

        work_task_update_core(
            &test_emitter(),
            &db,
            &test_channels(),
            task.id,
            draft(folder_id, "Fix logout too", None),
            Default::default(),
        )
        .await
        .unwrap();

        assert_eq!(
            conversation_title(&db, conv).await.as_deref(),
            Some("Fix logout too")
        );
    }

    /// …but a session the user named themselves keeps that name. Both titles
    /// are `title_locked`, so only the card's PREVIOUS name can tell "still in
    /// sync" from "the user picked this".
    #[tokio::test]
    async fn renaming_a_task_leaves_a_hand_named_session_alone() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-retitle-manual").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "Fix login", None))
            .await
            .unwrap();
        let conv = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        crate::db::service::conversation_service::update_title(
            &db.conn,
            conv,
            "My own name".to_string(),
        )
        .await
        .unwrap();
        bind_conversation(&db, task.id, conv).await;

        work_task_update_core(
            &test_emitter(),
            &db,
            &test_channels(),
            task.id,
            draft(folder_id, "Fix logout too", None),
            Default::default(),
        )
        .await
        .unwrap();

        assert_eq!(
            conversation_title(&db, conv).await.as_deref(),
            Some("My own name"),
            "a hand-picked session name outranks the card it came from"
        );
    }

    /// A task's session CAN own a chat-channel thread: Telegram's `/resume <id>`
    /// takes any conversation id and binds it to the forum topic it was typed
    /// in (`chat_channel/session_commands.rs::handle_resume`). So the rename has
    /// to walk the same channel-sync path a manual rename does — a locked title
    /// never passes through the auto-title backfill that would otherwise
    /// re-sync the topic, so skipping it here would strand the topic name
    /// forever.
    ///
    /// The remote edit itself is not observable here (the chat channels are a
    /// test double); what this pins is that the path is wired, reached inline
    /// with a real binding in place, and leaves the binding row intact.
    #[tokio::test]
    async fn renaming_a_task_syncs_a_bound_session_through_the_channel_path() {
        use crate::chat_channel::types::{ChannelMessageTarget, TELEGRAM_FORUM_THREAD_KIND};
        use crate::db::service::thread_binding_service;

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-retitle-bound").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "Fix login", None))
            .await
            .unwrap();
        let conv = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        crate::db::service::conversation_service::update_title(
            &db.conn,
            conv,
            "Fix login".to_string(),
        )
        .await
        .unwrap();
        bind_conversation(&db, task.id, conv).await;

        // The binding is FK-constrained to a real channel row.
        let channel = {
            use sea_orm::{ActiveModelTrait, NotSet, Set};
            let now = chrono::Utc::now();
            crate::db::entities::chat_channel::ActiveModel {
                id: NotSet,
                name: Set("tg".to_string()),
                channel_type: Set("telegram".to_string()),
                enabled: Set(true),
                config_json: Set("{}".to_string()),
                event_filter_json: Set(None),
                daily_report_enabled: Set(false),
                daily_report_time: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
            }
            .insert(&db.conn)
            .await
            .expect("seed channel")
            .id
        };
        let target = ChannelMessageTarget {
            channel_id: channel,
            chat_id: Some("-100123".to_string()),
            thread_key: Some("42".to_string()),
            thread_kind: Some(TELEGRAM_FORUM_THREAD_KIND.to_string()),
            provider_payload: None,
        };
        thread_binding_service::upsert_for_target(
            &db.conn,
            &target,
            "telegram",
            conv,
            None,
            "sender",
            Some("Fix login".to_string()),
        )
        .await
        .expect("bind topic");

        let channels = test_channels();
        work_task_update_core(
            &test_emitter(),
            &db,
            &channels,
            task.id,
            draft(folder_id, "Fix logout too", None),
            Default::default(),
        )
        .await
        .unwrap();

        assert_eq!(
            conversation_title(&db, conv).await.as_deref(),
            Some("Fix logout too")
        );
        assert_eq!(*channels.synced.lock().unwrap(), vec![conv]);
        assert!(channels.spawned.lock().unwrap().is_empty());
        let bindings = thread_binding_service::list_by_conversation(&db.conn, conv)
            .await
            .expect("bindings");
        assert_eq!(bindings.len(), 1, "the binding must survive the rename");
        assert!(
            bindings[0].title_sync_enabled,
            "the rename must not disable title sync on the topic"
        );
    }

    /// A card that never ran has no session to follow it — the edit must still
    /// succeed, untouched by the propagation path.
    #[tokio::test]
    async fn renaming_a_task_without_a_session_is_harmless() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-retitle-none").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "Fix login", None))
            .await
            .unwrap();

        let info = work_task_update_core(
            &test_emitter(),
            &db,
            &test_channels(),
            task.id,
            draft(folder_id, "Renamed", None),
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(info.title, "Renamed");
    }

    /// "Handle later" from the board: the row moves (the change broadcast
    /// is what re-files the card under Done on every open client), and a
    /// refusal says which way it was refused without broadcasting anything.
    #[tokio::test]
    async fn deferring_broadcasts_the_row_and_refusals_stay_quiet() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-defer-core").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "Fix login", None))
            .await
            .unwrap();
        let broadcaster = std::sync::Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());

        // A to-do task has nothing to put aside yet.
        let refused = work_task_defer_core(&emitter, &db, task.id, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("reviewed or failed"), "{refused}");
        let not_deferred = work_task_defer_core(&emitter, &db, task.id, false)
            .await
            .unwrap_err()
            .to_string();
        assert!(not_deferred.contains("not put aside"), "{not_deferred}");
        assert!(rx.try_recv().is_err(), "a refusal must not broadcast");

        // Drive it to review, the way the engine does.
        let seq = work_task_service::claim_for_run(&db.conn, task.id, WorkTaskStatus::Todo, "user")
            .await
            .unwrap()
            .unwrap();
        assert!(work_task_service::begin_setup(&db.conn, task.id, seq)
            .await
            .unwrap());
        assert!(
            work_task_service::mark_running(&db.conn, task.id, seq, 1, "c")
                .await
                .unwrap()
        );
        assert!(
            work_task_service::settle_review(&db.conn, task.id, seq, None, None)
                .await
                .unwrap()
        );

        for deferred in [true, false] {
            work_task_defer_core(&emitter, &db, task.id, deferred)
                .await
                .unwrap();
            let event = rx.try_recv().expect("the moved row should broadcast");
            assert_eq!(event.channel, WORK_TASK_CHANGED_EVENT);
            assert_eq!(event.payload["kind"], "upsert");
            assert_eq!(event.payload["id"], task.id);
            assert_eq!(
                work_task_get_core(&db, task.id)
                    .await
                    .unwrap()
                    .deferred_at
                    .is_some(),
                deferred
            );
        }
        assert_eq!(work_task_attention_count_core(&db).await.unwrap(), 1);
    }

    /// A delete also reports extensions' `task.changed` (stream EV) with the
    /// last status; the client event is unchanged.
    #[tokio::test]
    async fn work_task_delete_core_emits_a_deleted_backend_event() {
        use codeg_extension::events::{capture, BackendEvent};

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/wt-ev-delete").await;
        let task = work_task_service::create(&db.conn, draft(folder_id, "drop me", None))
            .await
            .unwrap();
        let broadcaster = std::sync::Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());
        let (recorder, _guard) = capture::record();

        work_task_delete_core(&emitter, &db, task.id, false)
            .await
            .unwrap();

        let event = rx.try_recv().expect("the client event still goes out");
        assert_eq!(event.channel, WORK_TASK_CHANGED_EVENT);
        assert_eq!(
            *event.payload,
            serde_json::json!({ "kind": "deleted", "id": task.id })
        );
        assert_eq!(
            recorder.take(),
            vec![BackendEvent::TaskChanged {
                task_id: task.id,
                folder_id: Some(folder_id),
                status: Some("todo".to_string()),
                previous_status: None,
                deleted: true,
            }]
        );
    }
}
