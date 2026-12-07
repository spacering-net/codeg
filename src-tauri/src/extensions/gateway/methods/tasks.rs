//! Board tasks (plan §6.2 `tasks:*`).
//!
//! Owner after wave 0: M2. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! Every method calls `codeg-work`'s `work_task_*_core` directly, not a
//! frontend command's wrapper. `tasks/list` and `tasks/get` only read (the
//! database, and a `stat` of each worktree directory) and may be called in a
//! hook; the gateway refuses the other four there before they reach this
//! file (plan §6.3). Nothing here emits an event: `task.changed` is projected
//! where the board already emits `task://changed` (stream EV).
//!
//! The `_core` functions answer with a `DbError` whose variant says little
//! (every engine refusal is a `Validation`), so each failure is classified
//! here: no such task or folder → `not_found`; bad input → `invalid_params`;
//! no task engine in this process → `unavailable`; the task is not in a state
//! that allows it → `invalid_state`; anything else → `internal`.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use codeg_extension::api::tasks::{
    AddTaskNoteParams, CancelTaskParams, CreateTaskParams, GetTaskParams, ListTasksParams,
    StartTaskParams, Task, TaskList, TaskStatus,
};
use codeg_extension::api::EmptyResult;
use codeg_extension::gate::InFlightKind;
use codeg_extension::{ExtError, ExtResult};

use crate::acp::types::PromptInputBlock;
use crate::commands::work_task::{
    work_task_add_note_core, work_task_cancel_core, work_task_create_core, work_task_get_core,
    work_task_list_core, work_task_start_core,
};
use crate::db::error::DbError;
use crate::db::service::{folder_service, work_task_service};
use crate::extensions::gateway::MethodContext;
use crate::models::{AgentType, WorkTaskConfig, WorkTaskDraft, WorkTaskInfo, WorkTaskStatus};

/// `tasks/list` page size when the caller names none.
const DEFAULT_LIMIT: u32 = 50;
/// The largest `tasks/list` page; a larger `limit` is cut to it.
const MAX_LIMIT: u32 = 200;
/// The prefix of a `tasks/list` cursor (the rest is the offset of the next
/// page). The cursor is opaque to extensions.
const CURSOR_PREFIX: &str = "o:";

/// The `config_values` key the board (and every agent's option list) keeps
/// the model under.
const MODEL_OPTION: &str = "model";

/// What `codeg-work` says when this process does not hold the task engine.
const ENGINE_NOT_RUNNING: &str = "task engine not running";
/// The engine's refusals that mean "not in this task's current state".
const STATE_REFUSALS: &[&str] = &[
    "task is not in todo",
    "task cannot be canceled in its current state",
    "the task is no longer waiting to run",
    "tasks must run from a project folder, not a worktree",
    "the task ran again since this was opened — nothing was done; look at it again",
];

/// `tasks/list`. Lists board tasks (`codeg-work` commands, read-only).
///
/// In the board's order; archived tasks only with `includeArchived`. Pages of
/// `limit` (1–200, default 50; more is cut to 200, 0 reads as 1). Errors:
/// `invalid_params` (a non-decimal `folderId`, a cursor this method did not
/// hand out), `internal`.
pub async fn list(cx: &MethodContext<'_>, params: ListTasksParams) -> ExtResult<TaskList> {
    let folder_id = params
        .folder_id
        .as_deref()
        .map(|raw| parse_id(raw, "folderId"))
        .transpose()?;
    let limit = page_limit(params.limit);
    let offset = match params.cursor.as_deref() {
        Some(cursor) => parse_cursor(cursor)?,
        None => 0,
    };

    let infos = work_task_list_core(&cx.deps.services.db, folder_id)
        .await
        .map_err(db_error)?;
    let shown: Vec<WorkTaskInfo> = infos
        .into_iter()
        .filter(|info| params.include_archived || info.archived_at.is_none())
        .collect();
    let total = shown.len();
    let tasks: Vec<Task> = shown
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(to_task)
        .collect();
    let end = offset.saturating_add(tasks.len());
    let next_cursor = (end < total).then(|| format!("{CURSOR_PREFIX}{end}"));
    Ok(TaskList { tasks, next_cursor })
}

/// `tasks/get`. Reads one task; an unknown id is `not_found`.
///
/// Errors: `invalid_params`, `not_found`, `internal`.
pub async fn get(cx: &MethodContext<'_>, params: GetTaskParams) -> ExtResult<Task> {
    let id = parse_id(&params.id, "id")?;
    let info = work_task_get_core(&cx.deps.services.db, id)
        .await
        .map_err(db_error)?;
    Ok(to_task(info))
}

/// `tasks/create`. Creates a task (its origin is not recorded yet, see below).
///
/// The task lands in the to-do column of a project folder, with a one-block
/// text prompt. An omitted agent takes the folder's task settings (resolved
/// and fixed now, as for any new task), with an explicit `mode`/`model` laid
/// over them. `model` is stored as the `model` option value. The origin is
/// not recorded yet: `WorkTaskDraft` has no source field on purpose (see the
/// stream M2 report).
///
/// Errors: `invalid_params` (non-decimal `folderId`, empty title or prompt,
/// unknown agent, a `mode`/`model` with no agent to inherit, a worktree
/// folder), `not_found` (no such folder), `internal`.
pub async fn create(cx: &MethodContext<'_>, params: CreateTaskParams) -> ExtResult<Task> {
    let folder_id = parse_id(&params.folder_id, "folderId")?;
    if params.title.trim().is_empty() {
        return Err(ExtError::invalid_params("title is required"));
    }
    if params.prompt.trim().is_empty() {
        return Err(ExtError::invalid_params("prompt is required"));
    }
    let agent = match params.agent.as_deref() {
        Some(raw) => Some(
            AgentType::from_wire(raw)
                .ok_or_else(|| ExtError::invalid_params(format!("unknown agent {raw:?}")))?
                .as_wire()
                .into_owned(),
        ),
        None => None,
    };

    let db = &cx.deps.services.db;
    folder_service::get_folder_by_id(&db.conn, folder_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| ExtError::not_found(format!("no folder {folder_id}")))?;

    let mut config_values = BTreeMap::new();
    if let Some(model) = params.model.filter(|model| !model.is_empty()) {
        config_values.insert(MODEL_OPTION.to_owned(), model);
    }
    let mut config = WorkTaskConfig {
        prompt_blocks: text_prompt_blocks(&params.prompt)?,
        display_text: params.prompt,
        agent_type: agent,
        mode_id: params.mode.filter(|mode| !mode.is_empty()),
        config_values,
        base_branch: params.base_branch.filter(|branch| !branch.is_empty()),
        // `agent_config_frozen` stays false: `work_task_service::create`
        // resolves and freezes the selector tuple itself.
        ..WorkTaskConfig::default()
    };
    if config.agent_type.is_none() && (config.mode_id.is_some() || !config.config_values.is_empty())
    {
        inherit_agent_config(cx, folder_id, &mut config).await?;
    }
    let config = serde_json::to_value(&config)
        .map_err(|e| ExtError::internal(format!("could not encode the task config: {e}")))?;
    let draft = WorkTaskDraft {
        folder_id,
        title: params.title,
        config,
    };
    let info = work_task_create_core(&cx.deps.services.emitter, db, draft)
        .await
        .map_err(db_error)?;
    Ok(to_task(info))
}

/// A `mode` or `model` without an `agent`: `work_task_service::create`
/// would replace the whole selector tuple with the folder's (dropping both),
/// so freeze the folder's tuple now and lay the caller's choices over it.
/// `invalid_params` when the folder names no agent to inherit.
async fn inherit_agent_config(
    cx: &MethodContext<'_>,
    folder_id: i32,
    config: &mut WorkTaskConfig,
) -> ExtResult<()> {
    let mode = config.mode_id.take();
    let values = std::mem::take(&mut config.config_values);
    work_task_service::freeze_agent_config(&cx.deps.services.db.conn, folder_id, config)
        .await
        .map_err(db_error)?;
    if config.agent_type.is_none() {
        return Err(ExtError::invalid_params(
            "`mode` and `model` need an agent: the folder names no default agent for tasks, \
             so pass `agent`",
        ));
    }
    if mode.is_some() {
        config.mode_id = mode;
    }
    config.config_values.extend(values);
    // The inherited option labels may not describe the chosen values.
    config.label_snapshot = None;
    Ok(())
}

/// `tasks/start`. Starts a task.
///
/// Claims a to-do task for a run (the engine launches it on its own task, so
/// this returns quickly). Errors: `invalid_params`, `not_found`,
/// `unavailable` (this Codeg process does not run the board's engine),
/// `invalid_state` (the task is not in to-do), `internal`.
pub async fn start(cx: &MethodContext<'_>, params: StartTaskParams) -> ExtResult<EmptyResult> {
    let id = parse_id(&params.id, "id")?;
    ensure_task(cx, id).await?;
    // On its own task: a call dropped half-way (request timeout, revocation,
    // `$/cancelRequest`) must not cut the engine's transition short.
    let call = spawn_engine_call(
        cx,
        "tasks/start",
        async move { work_task_start_core(id).await },
    )?;
    finish_engine_call("tasks/start", call.await)
}

/// `tasks/cancel`. Cancels a task.
///
/// Cancels whatever run the task has now (`expect_run_seq: None`) and keeps
/// its worktree (`delete_worktree: false`; the user decides on the board).
/// Errors: `invalid_params`, `not_found`, `unavailable`, `invalid_state` (the
/// task cannot be cancelled in its state, e.g. while merging), `internal`.
pub async fn cancel(cx: &MethodContext<'_>, params: CancelTaskParams) -> ExtResult<EmptyResult> {
    let id = parse_id(&params.id, "id")?;
    ensure_task(cx, id).await?;
    let reason = params.reason.filter(|reason| !reason.trim().is_empty());
    let call = spawn_engine_call(cx, "tasks/cancel", async move {
        work_task_cancel_core(id, reason, false, None).await
    })?;
    finish_engine_call("tasks/cancel", call.await)
}

/// `tasks/addNote`. Adds a note to a task.
///
/// For a task waiting to run again (to do, or queued); its next run gives it
/// to the agent. Errors: `invalid_params` (also an empty note), `not_found`,
/// `unavailable`, `invalid_state` (the task is not waiting to run),
/// `internal`.
pub async fn add_note(cx: &MethodContext<'_>, params: AddTaskNoteParams) -> ExtResult<EmptyResult> {
    let id = parse_id(&params.id, "id")?;
    if params.text.trim().is_empty() {
        return Err(ExtError::invalid_params("a note is required"));
    }
    ensure_task(cx, id).await?;
    let text = params.text;
    let call = spawn_engine_call(cx, "tasks/addNote", async move {
        work_task_add_note_core(id, text, Vec::new()).await
    })?;
    finish_engine_call("tasks/addNote", call.await)
}

/// `not_found` unless task `id` exists (checked before the engine, so an
/// unknown task is `not_found` also where no engine runs).
async fn ensure_task(cx: &MethodContext<'_>, id: i32) -> ExtResult<()> {
    work_task_get_core(&cx.deps.services.db, id)
        .await
        .map(|_| ())
        .map_err(db_error)
}

/// Starts an engine call on a task of its own (also used by
/// `automations/runNow`). Nothing starts once the extension cancelled the
/// call, and the spawn is committed through the revocation gate against the
/// calling activation, so a call whose extension was disabled or reloaded
/// meanwhile starts nothing either (`unavailable`). Once spawned, the call
/// runs to its end even if this request is dropped: the caller awaits the
/// handle outside the gate, and the gate's in-flight item ends at once.
pub(super) fn spawn_engine_call<F>(
    cx: &MethodContext<'_>,
    method: &'static str,
    call: F,
) -> ExtResult<tokio::task::JoinHandle<F::Output>>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let cancel = &cx.call.cancel;
    let committed = cx.deps.gate.commit(
        std::slice::from_ref(cx.activation()),
        InFlightKind::Other(method),
        move |_| {
            // Under the gate, right before the spawn: a cancellation that
            // arrived while this waited for the gate still counts.
            if cancel.is_cancelled() {
                return Err(ExtError::unavailable(format!(
                    "{method}: the call was cancelled before it started"
                )));
            }
            Ok(tokio::spawn(call))
        },
    )?;
    Ok(committed.into_value())
}

/// The result of an engine call run on its own task.
fn finish_engine_call(
    method: &str,
    outcome: Result<Result<(), DbError>, tokio::task::JoinError>,
) -> ExtResult<EmptyResult> {
    match outcome {
        Ok(Ok(())) => Ok(EmptyResult {}),
        Ok(Err(err)) => Err(engine_error(err)),
        Err(join) => {
            tracing::warn!(target: "codeg_lib::extensions::gateway", "{method}: the engine call failed: {join}");
            Err(ExtError::internal(format!(
                "the task engine call failed: {join}"
            )))
        }
    }
}

/// A decimal id (`"12"`); anything else is `invalid_params`.
fn parse_id(raw: &str, field: &str) -> ExtResult<i32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ExtError::invalid_params(format!(
            "{field} must be a decimal id, got {raw:?}"
        )));
    }
    raw.parse::<i32>()
        .map_err(|_| ExtError::invalid_params(format!("{field} is out of range: {raw}")))
}

/// `limit` as a page size: default 50, at most 200, at least 1.
fn page_limit(limit: Option<u32>) -> usize {
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    // At most 200: fits any usize.
    limit as usize
}

/// The offset a cursor of [`list`] stands for.
fn parse_cursor(cursor: &str) -> ExtResult<usize> {
    cursor
        .strip_prefix(CURSOR_PREFIX)
        .filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|rest| rest.parse::<usize>().ok())
        .ok_or_else(|| ExtError::invalid_params(format!("not a tasks/list cursor: {cursor:?}")))
}

/// The text prompt as the one block the task editor makes of plain text.
fn text_prompt_blocks(prompt: &str) -> ExtResult<Vec<serde_json::Value>> {
    let block = PromptInputBlock::Text {
        text: prompt.to_owned(),
    };
    let block = serde_json::to_value(&block)
        .map_err(|e| ExtError::internal(format!("could not encode the prompt: {e}")))?;
    Ok(vec![block])
}

/// A failure of the board's database layer (reads, `create`).
fn db_error(err: DbError) -> ExtError {
    match err {
        DbError::NotFound(message) => ExtError::not_found(message),
        DbError::Validation(message) => ExtError::invalid_params(message),
        DbError::Conflict(message) => ExtError::conflict(message),
        other => {
            tracing::warn!(target: "codeg_lib::extensions::gateway", "tasks: database error: {other}");
            ExtError::internal(other.to_string())
        }
    }
}

/// A failure of an engine call (`start`, `cancel`, `addNote`): the engine's
/// refusals all arrive as `DbError::Validation(message)`, so the message
/// decides.
fn engine_error(err: DbError) -> ExtError {
    let message = match err {
        DbError::Validation(message) => message,
        other => return db_error(other),
    };
    if message == ENGINE_NOT_RUNNING {
        ExtError::unavailable("the board's task engine does not run in this Codeg process")
    } else if STATE_REFUSALS.contains(&message.as_str()) {
        ExtError::invalid_state(message)
    } else if message == "a note is required" {
        ExtError::invalid_params(message)
    } else if message.starts_with("not found:") || message == "folder not found" {
        // The task or its folder went away after the existence check.
        ExtError::not_found(message)
    } else {
        tracing::warn!(target: "codeg_lib::extensions::gateway", "tasks: engine refused: {message}");
        ExtError::internal(message)
    }
}

/// The task's status on the wire. Exhaustive, so a new board status does not
/// compile until it is mapped (`canceled` is `cancelled` on the wire).
fn task_status(status: WorkTaskStatus) -> TaskStatus {
    match status {
        WorkTaskStatus::Todo => TaskStatus::Todo,
        WorkTaskStatus::Queued => TaskStatus::Queued,
        WorkTaskStatus::Preparing => TaskStatus::Preparing,
        WorkTaskStatus::Running => TaskStatus::Running,
        WorkTaskStatus::AwaitingInput => TaskStatus::AwaitingInput,
        WorkTaskStatus::Review => TaskStatus::Review,
        WorkTaskStatus::Merging => TaskStatus::Merging,
        WorkTaskStatus::Done => TaskStatus::Done,
        WorkTaskStatus::Failed => TaskStatus::Failed,
        WorkTaskStatus::Canceled => TaskStatus::Cancelled,
    }
}

fn millis(at: DateTime<Utc>) -> i64 {
    at.timestamp_millis()
}

fn count(value: Option<i32>) -> Option<u32> {
    value.and_then(|n| u32::try_from(n).ok())
}

/// `WorkTaskInfo` on the wire: ids as decimal strings, times in Unix
/// milliseconds, the prompt from the config's display text.
fn to_task(info: WorkTaskInfo) -> Task {
    let config: WorkTaskConfig = serde_json::from_value(info.config.clone()).unwrap_or_default();
    Task {
        id: info.id.to_string(),
        folder_id: info.folder_id.to_string(),
        title: info.title,
        prompt: config.display_text,
        status: task_status(info.status),
        // Stamped by list/get; the task's own (frozen) agent otherwise, e.g.
        // on the row `create` returns.
        agent: info
            .agent_type
            .or(config.agent_type)
            .filter(|agent| !agent.is_empty()),
        conversation_id: info.conversation_id.map(|id| id.to_string()),
        worktree_folder_id: info.worktree_folder_id.map(|id| id.to_string()),
        // The branch the worktree really started from, once there is one;
        // the requested one before.
        base_branch: info.base_branch.or(config.base_branch),
        work_branch: info.work_branch,
        failure_reason: info.failure_reason,
        result_summary: info.result_summary,
        files_changed: count(info.files_changed),
        additions: count(info.additions),
        deletions: count(info.deletions),
        scheduled_at: info.scheduled_at.map(millis),
        archived: info.archived_at.is_some(),
        created_at: millis(info.created_at),
        updated_at: millis(info.updated_at),
        started_at: info.started_at.map(millis),
        finished_at: info.finished_at.map(millis),
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::{Capability, ExtErrorCode};

    use super::*;
    use crate::extensions::gateway::testkit::{fixture, GatewayFixture};

    const CAPS: &[Capability] = &[Capability::TasksRead, Capability::TasksWrite];

    /// A live project folder; returns its id as the wire string.
    async fn add_folder(fx: &GatewayFixture, path: &str) -> String {
        let conn = &fx.gateway.deps().services.db.conn;
        folder_service::add_folder(conn, path)
            .await
            .expect("add the folder")
            .id
            .to_string()
    }

    fn create_params(folder_id: &str, title: &str) -> CreateTaskParams {
        CreateTaskParams {
            folder_id: folder_id.to_owned(),
            title: title.to_owned(),
            prompt: format!("Do: {title}"),
            agent: Some("codex".to_owned()),
            model: Some("gpt-5".to_owned()),
            mode: None,
            base_branch: Some("main".to_owned()),
        }
    }

    fn assert_code(err: &ExtError, code: ExtErrorCode) {
        assert!(err.is(code), "expected {code:?}, got {err:?}");
    }

    #[tokio::test]
    async fn methods_tasks_list_get_and_create() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let folder_id = add_folder(&fx, "/work/board").await;

        let created = create(&cx, create_params(&folder_id, "Fix the login"))
            .await
            .expect("create");
        assert_eq!(created.folder_id, folder_id);
        assert_eq!(created.title, "Fix the login");
        assert_eq!(created.prompt, "Do: Fix the login");
        assert_eq!(created.status, TaskStatus::Todo);
        assert_eq!(created.agent.as_deref(), Some("codex"));
        assert_eq!(created.base_branch.as_deref(), Some("main"));
        assert!(!created.archived);
        assert!(created.created_at > 0);

        let listed = list(
            &cx,
            ListTasksParams {
                folder_id: Some(folder_id.clone()),
                ..ListTasksParams::default()
            },
        )
        .await
        .expect("list");
        assert!(listed.tasks.iter().any(|task| task.id == created.id));
        assert_eq!(listed.next_cursor, None);

        let got = get(
            &cx,
            GetTaskParams {
                id: created.id.clone(),
            },
        )
        .await
        .expect("get");
        assert_eq!(got.id, created.id);
        assert_eq!(got.title, "Fix the login");
        assert_eq!(got.status, TaskStatus::Todo);

        let missing = get(
            &cx,
            GetTaskParams {
                id: "987654".to_owned(),
            },
        )
        .await
        .expect_err("unknown task");
        assert_code(&missing, ExtErrorCode::NotFound);

        // Pages: three tasks, two per page.
        create(&cx, create_params(&folder_id, "Second"))
            .await
            .expect("create the second");
        create(&cx, create_params(&folder_id, "Third"))
            .await
            .expect("create the third");
        let first = list(
            &cx,
            ListTasksParams {
                folder_id: Some(folder_id.clone()),
                limit: Some(2),
                ..ListTasksParams::default()
            },
        )
        .await
        .expect("first page");
        assert_eq!(first.tasks.len(), 2);
        let cursor = first.next_cursor.clone().expect("a next page");
        let second = list(
            &cx,
            ListTasksParams {
                folder_id: Some(folder_id.clone()),
                limit: Some(2),
                cursor: Some(cursor),
                ..ListTasksParams::default()
            },
        )
        .await
        .expect("second page");
        assert_eq!(second.tasks.len(), 1);
        assert_eq!(second.next_cursor, None);
        let mut seen: Vec<String> = first
            .tasks
            .iter()
            .chain(second.tasks.iter())
            .map(|task| task.id.clone())
            .collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 3, "every task once across the pages");
    }

    #[tokio::test]
    async fn methods_tasks_start_cancel_and_note() {
        // Tests have no task engine (`work_task::engine()` is `None`): an
        // existing task gets as far as the engine and is `unavailable`; an
        // unknown one is `not_found` before that. The engine's own paths are
        // covered end to end.
        let fx = fixture().await;
        let activation = fx.activate("acme.board", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let folder_id = add_folder(&fx, "/work/board").await;
        let task = create(&cx, create_params(&folder_id, "Ship it"))
            .await
            .expect("create");

        let started = start(
            &cx,
            StartTaskParams {
                id: task.id.clone(),
            },
        )
        .await
        .expect_err("no engine");
        assert_code(&started, ExtErrorCode::Unavailable);
        let cancelled = cancel(
            &cx,
            CancelTaskParams {
                id: task.id.clone(),
                reason: Some("not needed".to_owned()),
            },
        )
        .await
        .expect_err("no engine");
        assert_code(&cancelled, ExtErrorCode::Unavailable);
        let noted = add_note(
            &cx,
            AddTaskNoteParams {
                id: task.id.clone(),
                text: "Mind the tests".to_owned(),
            },
        )
        .await
        .expect_err("no engine");
        assert_code(&noted, ExtErrorCode::Unavailable);

        let unknown = "987654".to_owned();
        let err = start(
            &cx,
            StartTaskParams {
                id: unknown.clone(),
            },
        )
        .await
        .expect_err("unknown task");
        assert_code(&err, ExtErrorCode::NotFound);
        let err = cancel(
            &cx,
            CancelTaskParams {
                id: unknown.clone(),
                reason: None,
            },
        )
        .await
        .expect_err("unknown task");
        assert_code(&err, ExtErrorCode::NotFound);
        let err = add_note(
            &cx,
            AddTaskNoteParams {
                id: unknown,
                text: "hello".to_owned(),
            },
        )
        .await
        .expect_err("unknown task");
        assert_code(&err, ExtErrorCode::NotFound);

        // Nothing changed the task.
        let after = get(&cx, GetTaskParams { id: task.id }).await.expect("get");
        assert_eq!(after.status, TaskStatus::Todo);
    }

    #[tokio::test]
    async fn methods_tasks_errors_are_classified() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let folder_id = add_folder(&fx, "/work/board").await;

        for bad in ["", "abc", "-1", "+1", "1.5", "12x", "99999999999"] {
            let err = get(&cx, GetTaskParams { id: bad.to_owned() })
                .await
                .expect_err("not a decimal id");
            assert_code(&err, ExtErrorCode::InvalidParams);
            let err = start(&cx, StartTaskParams { id: bad.to_owned() })
                .await
                .expect_err("not a decimal id");
            assert_code(&err, ExtErrorCode::InvalidParams);
        }

        let err = get(
            &cx,
            GetTaskParams {
                id: "987654".to_owned(),
            },
        )
        .await
        .expect_err("unknown task");
        assert_code(&err, ExtErrorCode::NotFound);

        let err = create(&cx, create_params("987654", "Nowhere"))
            .await
            .expect_err("unknown folder");
        assert_code(&err, ExtErrorCode::NotFound);
        let err = create(&cx, create_params("board", "Bad folder id"))
            .await
            .expect_err("non-decimal folder id");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let err = create(&cx, create_params(&folder_id, "  "))
            .await
            .expect_err("empty title");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let mut unknown_agent = create_params(&folder_id, "Unknown agent");
        unknown_agent.agent = Some("no_such_agent".to_owned());
        let err = create(&cx, unknown_agent).await.expect_err("unknown agent");
        assert_code(&err, ExtErrorCode::InvalidParams);
        // A model with no agent to inherit (a new folder names none) is
        // refused rather than dropped.
        let mut model_only = create_params(&folder_id, "Model only");
        model_only.agent = None;
        let err = create(&cx, model_only)
            .await
            .expect_err("a model with no agent");
        assert_code(&err, ExtErrorCode::InvalidParams);

        let err = list(
            &cx,
            ListTasksParams {
                cursor: Some("garbage".to_owned()),
                ..ListTasksParams::default()
            },
        )
        .await
        .expect_err("a cursor list did not hand out");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let err = list(
            &cx,
            ListTasksParams {
                folder_id: Some("x".to_owned()),
                ..ListTasksParams::default()
            },
        )
        .await
        .expect_err("non-decimal folder id");
        assert_code(&err, ExtErrorCode::InvalidParams);

        let task = create(&cx, create_params(&folder_id, "Real"))
            .await
            .expect("create");
        let err = add_note(
            &cx,
            AddTaskNoteParams {
                id: task.id,
                text: "   ".to_owned(),
            },
        )
        .await
        .expect_err("empty note");
        assert_code(&err, ExtErrorCode::InvalidParams);

        // The engine's messages, as `codeg-work` words them.
        assert_code(
            &engine_error(DbError::Validation(ENGINE_NOT_RUNNING.to_owned())),
            ExtErrorCode::Unavailable,
        );
        assert_code(
            &engine_error(DbError::Validation("task is not in todo".to_owned())),
            ExtErrorCode::InvalidState,
        );
        assert_code(
            &engine_error(DbError::Validation(
                "task cannot be canceled in its current state".to_owned(),
            )),
            ExtErrorCode::InvalidState,
        );
        assert_code(
            &engine_error(DbError::Validation("not found: work task 3".to_owned())),
            ExtErrorCode::NotFound,
        );
        assert_code(
            &engine_error(DbError::Validation("worktree add failed".to_owned())),
            ExtErrorCode::InternalError,
        );
        assert_code(
            &engine_error(DbError::NotFound("work task 3".to_owned())),
            ExtErrorCode::NotFound,
        );
    }
}
