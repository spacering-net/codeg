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
    StartTaskParams, Task, TaskCompletion, TaskCreatedBy, TaskDeliverable, TaskList,
    TaskPullRequest, TaskSource, TaskStatus,
};
use codeg_extension::api::EmptyResult;
use codeg_extension::gate::InFlightKind;
use codeg_extension::{ExtError, ExtResult};

use crate::acp::types::PromptInputBlock;
use crate::commands::work_task::{
    work_task_add_note_core, work_task_cancel_core, work_task_create_for_extension_core,
    work_task_get_core, work_task_list_page_core, work_task_start_core,
};
use crate::db::error::DbError;
use crate::db::service::{folder_service, work_task_service};
use crate::extensions::gateway::MethodContext;
use crate::models::{
    AgentType, WorkTaskConfig, WorkTaskDraft, WorkTaskExtOrigin, WorkTaskExtSource, WorkTaskInfo,
    WorkTaskStatus, DELIVERABLE_REPORT,
};

/// `tasks/list` page size when the caller names none.
const DEFAULT_LIMIT: u32 = 50;
/// The largest `tasks/list` page; a larger `limit` is cut to it.
const MAX_LIMIT: u32 = 200;
/// The prefix of a `tasks/list` cursor; the rest is `{sort_order}:{id}` of
/// the page's last task, and the next page starts after it in the board's
/// order — so a task added, moved or archived between two calls neither
/// shifts the next page (the offset cursors before this, `o:{offset}`, skipped
/// or repeated tasks then, and are refused now). Opaque to extensions.
const CURSOR_PREFIX: &str = "k:";

/// The `config_values` key the board (and every agent's option list) keeps
/// the model under.
const MODEL_OPTION: &str = "model";

/// Most characters of `source.label`.
const SOURCE_LABEL_MAX: usize = 40;
/// Most characters of `source.key`.
const SOURCE_KEY_MAX: usize = 80;
/// Most bytes of `source.url`.
const SOURCE_URL_MAX: usize = 2048;
/// Most characters of `branchHint`.
const BRANCH_HINT_MAX: usize = 80;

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
    let after = params.cursor.as_deref().map(parse_cursor).transpose()?;

    // One task past the page says whether there is a next one.
    let mut infos = work_task_list_page_core(
        &cx.deps.services.db,
        folder_id,
        params.include_archived,
        after,
        limit as u64 + 1,
    )
    .await
    .map_err(db_error)?;
    let more = infos.len() > limit;
    infos.truncate(limit);
    let next_cursor = infos
        .last()
        .filter(|_| more)
        .map(|last| format!("{CURSOR_PREFIX}{}:{}", last.sort_order, last.id));
    Ok(TaskList {
        tasks: infos.into_iter().map(to_task).collect(),
        next_cursor,
    })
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

/// `tasks/create`. Creates a task, recorded as the calling extension's.
///
/// The task lands in the to-do column of a project folder, with a one-block
/// text prompt. An omitted agent takes the folder's task settings (resolved
/// and fixed now, as for any new task), with an explicit `mode`/`model` laid
/// over them. `model` is stored as the `model` option value.
///
/// Every task made here carries the calling instance (`Task.createdBy`),
/// written in the same insert by `work_task_service::create_for_extension`:
/// the extension can neither leave it out nor name another. `source` (what
/// the task is about) is checked and stored beside it, display only. Such a
/// task never merges unattended; to delivery, write-back and folder moves it
/// is a plain local task. `branchHint` becomes `{hint}-{6 random
/// characters}` as the work branch; `deliverable: "report"` is stored as the
/// board's report deliverable.
///
/// Errors: `invalid_params` (non-decimal `folderId`, empty title or prompt,
/// unknown agent, a `mode`/`model` with no agent to inherit, a worktree
/// folder, a bad `source` or `branchHint`), `not_found` (no such folder),
/// `internal`.
pub async fn create(cx: &MethodContext<'_>, params: CreateTaskParams) -> ExtResult<Task> {
    let folder_id = parse_id(&params.folder_id, "folderId")?;
    if params.title.trim().is_empty() {
        return Err(ExtError::invalid_params("title is required"));
    }
    if params.prompt.trim().is_empty() {
        return Err(ExtError::invalid_params("prompt is required"));
    }
    let source = params.source.map(check_source).transpose()?;
    let branch_hint = params
        .branch_hint
        .map(|hint| check_branch_hint(&hint).map(|()| hint))
        .transpose()?;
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
        deliverable: (params.deliverable == Some(TaskDeliverable::Report))
            .then(|| DELIVERABLE_REPORT.to_owned()),
        // The suffix is drawn by `create_for_extension`.
        branch_hint,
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
    let origin = WorkTaskExtOrigin {
        instance: cx.instance().to_string(),
        source,
    };
    let info = work_task_create_for_extension_core(&cx.deps.services.emitter, db, draft, origin)
        .await
        .map_err(db_error)?;
    Ok(to_task(info))
}

/// `source` checked as stored: label 1–40 characters and key 1–80, neither
/// with control characters (both surrounding blanks trimmed); url, when
/// given, an absolute `http`/`https` URL of at most 2 KB without blanks or
/// control characters.
fn check_source(source: TaskSource) -> ExtResult<WorkTaskExtSource> {
    fn text(value: &str, field: &str, max: usize) -> ExtResult<String> {
        let value = value.trim();
        if value.is_empty() {
            return Err(ExtError::invalid_params(format!("{field} is required")));
        }
        if value.chars().count() > max {
            return Err(ExtError::invalid_params(format!(
                "{field} is longer than {max} characters"
            )));
        }
        if value.chars().any(char::is_control) {
            return Err(ExtError::invalid_params(format!(
                "{field} has control characters"
            )));
        }
        Ok(value.to_owned())
    }
    let label = text(&source.label, "source.label", SOURCE_LABEL_MAX)?;
    let key = text(&source.key, "source.key", SOURCE_KEY_MAX)?;
    let url = match source.url {
        None => None,
        Some(url) => {
            if url.len() > SOURCE_URL_MAX {
                return Err(ExtError::invalid_params(format!(
                    "source.url is longer than {SOURCE_URL_MAX} bytes"
                )));
            }
            if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(ExtError::invalid_params(
                    "source.url has blanks or control characters",
                ));
            }
            let parsed = url::Url::parse(&url)
                .map_err(|e| ExtError::invalid_params(format!("source.url is not a URL: {e}")))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(ExtError::invalid_params(
                    "source.url must be an http or https address",
                ));
            }
            Some(url)
        }
    };
    Ok(WorkTaskExtSource { label, key, url })
}

/// `branchHint` checked: at most 80 characters, only ASCII letters, digits
/// and `._/-` (the branch name reaches git commands and the agent-assisted
/// merge instructions as it is, so nothing a shell reads specially), a valid
/// start of a git branch name (`git check-ref-format --branch`: no `..` or
/// `//`; no `/` or `.` at either end or at the start of a component, no
/// component ending in `.lock`), and one Codeg's delivery may push
/// (`ensure_pushable_branch_name`).
fn check_branch_hint(hint: &str) -> ExtResult<()> {
    fn bad(why: &str) -> ExtError {
        ExtError::invalid_params(format!("branchHint {why}"))
    }
    if hint.is_empty() {
        return Err(bad("is empty"));
    }
    if hint.chars().count() > BRANCH_HINT_MAX {
        return Err(bad(&format!("is longer than {BRANCH_HINT_MAX} characters")));
    }
    if !hint
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
    {
        return Err(bad(
            "may only have ASCII letters, digits, `.`, `_`, `/` and `-`",
        ));
    }
    let malformed = hint.contains("..")
        || hint.contains("//")
        || hint.starts_with('/')
        || hint.ends_with('/')
        || hint.ends_with('.')
        || hint
            .split('/')
            .any(|part| part.starts_with('.') || part.ends_with(".lock"));
    if malformed {
        return Err(bad("is not a valid git branch name"));
    }
    crate::commands::folders::ensure_pushable_branch_name(hint)
        .map_err(|_| bad("is not a branch name Codeg can push"))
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

/// The `(sort_order, id)` of the task a cursor of [`list`] follows.
fn parse_cursor(cursor: &str) -> ExtResult<(i32, i32)> {
    cursor
        .strip_prefix(CURSOR_PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(sort_order, id)| Some((sort_order.parse().ok()?, id.parse().ok()?)))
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

/// `Task.source` and `Task.createdBy` of a task row: its `ext_source` JSON
/// and `ext_instance`. Shared with the `task.changed` projection, which reads
/// the row rather than a `WorkTaskInfo`.
pub(crate) fn row_extension_origin(
    instance: Option<&str>,
    source: Option<&str>,
) -> (Option<TaskSource>, Option<TaskCreatedBy>) {
    let source = source
        .and_then(|json| serde_json::from_str::<WorkTaskExtSource>(json).ok())
        .map(wire_source);
    (source, instance.and_then(TaskCreatedBy::from_instance))
}

fn wire_source(source: WorkTaskExtSource) -> TaskSource {
    TaskSource {
        label: source.label,
        key: source.key,
        url: source.url,
    }
}

/// The pull request a task's work went into — the board's own rule
/// (`taskPullRequestUrl` in `src/components/tasks/task-acceptance.ts`): a
/// forge-sourced task's `source_meta.result_pr`, any other task's
/// `delivery.pr_url`; nothing on a `done` task that finished before Codeg
/// recorded how (its snapshot was never kept current).
fn task_pull_request(info: &WorkTaskInfo) -> Option<TaskPullRequest> {
    let from_source = info.source_meta.as_ref().and_then(|meta| {
        let url = meta.get("result_pr")?.as_str()?;
        Some((url, meta.get("result_pr_number")))
    });
    let from_delivery = || {
        info.delivery.as_ref().and_then(|delivery| {
            let url = delivery.get("pr_url")?.as_str()?;
            Some((url, delivery.get("pr_number")))
        })
    };
    let (url, number) = from_source.or_else(from_delivery)?;
    if info.status == WorkTaskStatus::Done && info.completion_kind.is_none() {
        return None;
    }
    Some(TaskPullRequest {
        url: url.to_owned(),
        number: number.and_then(serde_json::Value::as_u64),
    })
}

/// `WorkTaskInfo` on the wire: ids as decimal strings, times in Unix
/// milliseconds, the prompt from the config's display text.
fn to_task(info: WorkTaskInfo) -> Task {
    let config: WorkTaskConfig = serde_json::from_value(info.config.clone()).unwrap_or_default();
    let pull_request = task_pull_request(&info);
    let deliverable = if config.deliverable.as_deref() == Some(DELIVERABLE_REPORT) {
        TaskDeliverable::Report
    } else {
        TaskDeliverable::Changes
    };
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
            // The agent alone, without the account the task runs on.
            .map(|pick| work_task_service::agent_pick_kind(&pick).to_owned())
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
        source: info.ext_source.map(wire_source),
        created_by: info
            .ext_instance
            .as_deref()
            .and_then(TaskCreatedBy::from_instance),
        pull_request,
        completion: info
            .completion_kind
            .as_deref()
            .and_then(TaskCompletion::from_internal),
        merge_commit: info.merge_commit,
        deliverable,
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
            source: None,
            branch_hint: None,
            deliverable: None,
        }
    }

    fn jira_source() -> TaskSource {
        TaskSource {
            label: "Jira".to_owned(),
            key: "WEB-142".to_owned(),
            url: Some("https://acme.atlassian.net/browse/WEB-142".to_owned()),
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
        // Recorded as the caller's even without a source; nothing delivered.
        assert_eq!(
            created.created_by,
            TaskCreatedBy::from_instance("acme.board")
        );
        assert_eq!(created.source, None);
        assert_eq!(created.pull_request, None);
        assert_eq!(created.completion, None);
        assert_eq!(created.merge_commit, None);
        assert_eq!(created.deliverable, TaskDeliverable::Changes);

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
        assert_eq!(got.created_by, created.created_by);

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
    async fn methods_tasks_list_pages_by_key_and_filters_archived() {
        use crate::db::entities::work_task;
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

        let fx = fixture().await;
        let activation = fx.activate("acme.board", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let conn = &fx.gateway.deps().services.db.conn;
        let folder_id = add_folder(&fx, "/work/keyset").await;
        for title in ["One", "Two", "Three", "Four", "Five"] {
            create(&cx, create_params(&folder_id, title))
                .await
                .expect("create");
        }
        let page = |cursor: Option<String>, include_archived: bool| ListTasksParams {
            folder_id: Some(folder_id.clone()),
            limit: Some(2),
            cursor,
            include_archived,
        };
        let all = list(
            &cx,
            ListTasksParams {
                folder_id: Some(folder_id.clone()),
                ..ListTasksParams::default()
            },
        )
        .await
        .expect("every task");
        let order: Vec<String> = all.tasks.iter().map(|task| task.id.clone()).collect();
        assert_eq!(order.len(), 5);

        // A task of the first page goes away before the second is read: the
        // second page still starts right after the first (an offset would
        // have skipped a task).
        let first = list(&cx, page(None, false)).await.expect("first page");
        assert_eq!(
            first.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            order[..2]
        );
        let gone: i32 = order[0].parse().expect("an id");
        assert!(
            work_task_service::soft_delete(conn, gone, WorkTaskStatus::Todo)
                .await
                .expect("delete")
        );
        let second = list(&cx, page(first.next_cursor.clone(), false))
            .await
            .expect("second page");
        assert_eq!(
            second
                .tasks
                .iter()
                .map(|t| t.id.clone())
                .collect::<Vec<_>>(),
            order[2..4]
        );
        let third = list(&cx, page(second.next_cursor.clone(), false))
            .await
            .expect("third page");
        assert_eq!(
            third.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            order[4..]
        );
        assert_eq!(third.next_cursor, None);

        // Archived tasks are left out in the query, unless asked for.
        let archived: i32 = order[4].parse().expect("an id");
        work_task::Entity::update_many()
            .col_expr(
                work_task::Column::ArchivedAt,
                Expr::value(Some(chrono::Utc::now())),
            )
            .filter(work_task::Column::Id.eq(archived))
            .exec(conn)
            .await
            .expect("archive");
        let third = list(&cx, page(second.next_cursor.clone(), false))
            .await
            .expect("third page without archived");
        assert!(third.tasks.is_empty());
        assert_eq!(third.next_cursor, None);
        let third = list(&cx, page(second.next_cursor.clone(), true))
            .await
            .expect("third page with archived");
        assert_eq!(
            third.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            order[4..]
        );
        assert!(third.tasks[0].archived);

        // An offset cursor from before keyed pages is refused.
        let err = list(&cx, page(Some("o:2".to_owned()), false))
            .await
            .expect_err("an offset cursor");
        assert_code(&err, ExtErrorCode::InvalidParams);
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
    /// `source` is stored as checked and read back; the creator is always the
    /// calling instance — a development link is its own creator — and the
    /// stored row says so too.
    #[tokio::test]
    async fn methods_tasks_create_records_the_extension_and_its_source() {
        let fx = fixture().await;
        let activation = fx.activate("dev:acme.jira", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let folder_id = add_folder(&fx, "/work/jira").await;

        let mut params = create_params(&folder_id, "WEB-142 Fix the login");
        params.source = Some(TaskSource {
            label: "  Jira ".to_owned(),
            ..jira_source()
        });
        let created = create(&cx, params).await.expect("create");
        assert_eq!(
            created.source,
            Some(jira_source()),
            "trimmed and stored as checked"
        );
        let by = created.created_by.clone().expect("created by");
        assert_eq!(by.extension.as_str(), "acme.jira");
        assert_eq!(by.instance.to_string(), "dev:acme.jira");
        assert_eq!(
            serde_json::to_value(&created).expect("serialize")["createdBy"],
            serde_json::json!({ "extension": "acme.jira", "instance": "dev:acme.jira" })
        );

        let id: i32 = created.id.parse().expect("id");
        let row = work_task_service::get(&cx.deps.services.db.conn, id)
            .await
            .expect("row");
        assert_eq!(row.ext_instance.as_deref(), Some("dev:acme.jira"));
        assert_eq!(row.source_kind, None, "not a forge task");

        let got = get(&cx, GetTaskParams { id: created.id })
            .await
            .expect("get");
        assert_eq!(got.source, Some(jira_source()));
        assert_eq!(got.created_by, Some(by));
    }

    #[tokio::test]
    async fn methods_tasks_create_checks_the_source() {
        let fx = fixture().await;
        let activation = fx.activate("acme.jira", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let folder_id = add_folder(&fx, "/work/jira").await;

        let bad_sources = [
            TaskSource {
                label: " ".to_owned(),
                ..jira_source()
            },
            TaskSource {
                label: "x".repeat(41),
                ..jira_source()
            },
            TaskSource {
                key: String::new(),
                ..jira_source()
            },
            TaskSource {
                key: "k".repeat(81),
                ..jira_source()
            },
            TaskSource {
                key: "WEB-1\n42".to_owned(),
                ..jira_source()
            },
            TaskSource {
                url: Some("javascript:alert(1)".to_owned()),
                ..jira_source()
            },
            TaskSource {
                url: Some("file:///etc/passwd".to_owned()),
                ..jira_source()
            },
            TaskSource {
                url: Some("https://acme.atlassian.net/browse/WEB 142".to_owned()),
                ..jira_source()
            },
            TaskSource {
                url: Some(format!("https://acme.atlassian.net/{}", "a".repeat(2048))),
                ..jira_source()
            },
        ];
        for source in bad_sources {
            let mut params = create_params(&folder_id, "Bad source");
            params.source = Some(source);
            let err = create(&cx, params).await.expect_err("a bad source");
            assert_code(&err, ExtErrorCode::InvalidParams);
        }

        // The limits themselves pass; a source without a url is fine.
        let mut params = create_params(&folder_id, "At the limits");
        params.source = Some(TaskSource {
            label: "ä".repeat(40),
            key: "k".repeat(80),
            url: None,
        });
        let created = create(&cx, params).await.expect("within the limits");
        assert_eq!(created.source.expect("source").url, None);
    }

    #[test]
    fn methods_tasks_branch_hint_follows_git_rules_in_a_safe_charset() {
        let longest = "x".repeat(80);
        let too_long = "x".repeat(81);
        for good in [
            "WEB-142",
            "WEB-142-fix-login-redirect",
            "feature/WEB-142",
            "a.b_c",
            longest.as_str(),
        ] {
            assert!(check_branch_hint(good).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "a..b",
            "a@{b",
            "a b",
            "a\tb",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "/a",
            "a/",
            ".a",
            "a.",
            "a/.b",
            "a//b",
            "a.lock",
            "a.lock/b",
            "@",
            "-a",
            "+a",
            "a\u{7f}",
            // Fine to git, but not in the charset: a shell reads them.
            "release&notes",
            "a;b",
            "a|b",
            "$(x)",
            "a`b`",
            "a'b",
            "a\"b",
            "a<b",
            "a!b",
            "a@b",
            "a#b",
            "a%b",
            "a+b",
            "a,b",
            "a=b",
            "WEB-142-é",
            too_long.as_str(),
        ] {
            let err = check_branch_hint(bad).expect_err(bad);
            assert_code(&err, ExtErrorCode::InvalidParams);
        }
    }

    /// The hint becomes `{hint}-{6 random [a-z0-9]}` in the config (the
    /// engine's branch name), a report deliverable is stored as the board's
    /// own, and both read back on the task.
    #[tokio::test]
    async fn methods_tasks_create_takes_a_branch_hint_and_a_deliverable() {
        let fx = fixture().await;
        let activation = fx.activate("acme.jira", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let folder_id = add_folder(&fx, "/work/jira").await;

        let mut params = create_params(&folder_id, "WEB-142 Plan first");
        params.branch_hint = Some("WEB-142-plan".to_owned());
        params.deliverable = Some(TaskDeliverable::Report);
        let created = create(&cx, params).await.expect("create");
        assert_eq!(created.deliverable, TaskDeliverable::Report);
        // No worktree yet: no work branch.
        assert_eq!(created.work_branch, None);

        let id: i32 = created.id.parse().expect("id");
        let info = work_task_service::get(&cx.deps.services.db.conn, id)
            .await
            .expect("row");
        let config: WorkTaskConfig = serde_json::from_value(info.config).expect("config");
        assert_eq!(config.deliverable.as_deref(), Some(DELIVERABLE_REPORT));
        assert_eq!(config.branch_hint.as_deref(), Some("WEB-142-plan"));
        let suffix = config.branch_suffix.clone().expect("a suffix");
        assert_eq!(suffix.len(), 6);
        assert!(suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        assert_eq!(
            config.work_branch_name(id),
            format!("WEB-142-plan-{suffix}")
        );

        // `changes` is the default and stores nothing.
        let mut params = create_params(&folder_id, "WEB-143 Fix");
        params.deliverable = Some(TaskDeliverable::Changes);
        let created = create(&cx, params).await.expect("create");
        assert_eq!(created.deliverable, TaskDeliverable::Changes);
        let id: i32 = created.id.parse().expect("id");
        let info = work_task_service::get(&cx.deps.services.db.conn, id)
            .await
            .expect("row");
        let config: WorkTaskConfig = serde_json::from_value(info.config).expect("config");
        assert_eq!(config.deliverable, None);
        assert_eq!(config.branch_suffix, None);
        assert_eq!(config.work_branch_name(id), format!("task/{id}"));

        let mut params = create_params(&folder_id, "Bad hint");
        params.branch_hint = Some("WEB 142".to_owned());
        let err = create(&cx, params).await.expect_err("a bad hint");
        assert_code(&err, ExtErrorCode::InvalidParams);
    }

    fn info_with(status: WorkTaskStatus, completion: Option<&str>) -> WorkTaskInfo {
        let now = Utc::now();
        WorkTaskInfo {
            id: 9,
            folder_id: 1,
            title: "t".to_owned(),
            config: serde_json::json!({ "display_text": "do it" }),
            status,
            failure_reason: None,
            last_error: None,
            run_seq: 1,
            sort_order: 0,
            worktree_folder_id: None,
            worktree_missing: false,
            agent_type: None,
            agent_instance: None,
            conversation_id: None,
            connection_id: None,
            base_branch: Some("main".to_owned()),
            base_sha: None,
            work_branch: Some("WEB-142-fix-k3x9qa".to_owned()),
            cleanup_state: None,
            verdict: None,
            result_summary: None,
            files_changed: None,
            additions: None,
            deletions: None,
            merge_commit: None,
            completion_kind: completion.map(str::to_owned),
            preflight: None,
            merge_queued: None,
            archived_at: None,
            scheduled_at: None,
            deferred_at: None,
            source_kind: None,
            source_key: None,
            source_meta: None,
            delivery: None,
            personal_agent_dispatch_id: None,
            writeback_drafts: None,
            ext_instance: None,
            ext_source: None,
            latest_progress: None,
            compacting: false,
            background_wait: None,
            limit_wait: None,
            conversation_selection: None,
            created_at: now,
            updated_at: now,
            started_at: None,
            settled_at: None,
            finished_at: None,
        }
    }

    /// The task's account is Codeg's own business: `agent` is the agent.
    #[test]
    fn methods_tasks_to_task_names_the_agent_without_its_account() {
        let mut info = info_with(WorkTaskStatus::Todo, None);
        info.config["agent_type"] = serde_json::json!("codex@work");
        assert_eq!(to_task(info).agent.as_deref(), Some("codex"));
    }

    /// `pullRequest` follows the board's rule, `completion` maps each stored
    /// ending, `mergeCommit` comes along, and `deliverable` reads the config.
    #[test]
    fn methods_tasks_to_task_reports_delivery() {
        // A local task in review whose delivery opened a pull request.
        let mut info = info_with(WorkTaskStatus::Review, None);
        info.delivery = Some(serde_json::json!({
            "provider": "github",
            "server_host": "github.com",
            "account_id": "a",
            "owner_repo": "acme/app",
            "pr_url": "https://github.com/acme/app/pull/12",
            "pr_number": 12
        }));
        let task = to_task(info);
        assert_eq!(
            task.pull_request,
            Some(TaskPullRequest {
                url: "https://github.com/acme/app/pull/12".to_owned(),
                number: Some(12),
            })
        );
        assert_eq!(task.completion, None);
        assert_eq!(task.work_branch.as_deref(), Some("WEB-142-fix-k3x9qa"));

        // Delivered: done through its pull request.
        let mut info = info_with(WorkTaskStatus::Done, Some("delivered_pr"));
        info.delivery = Some(serde_json::json!({
            "pr_url": "https://github.com/acme/app/pull/12",
            "pr_number": 12
        }));
        let task = to_task(info);
        assert_eq!(task.completion, Some(TaskCompletion::DeliveredPr));
        assert_eq!(
            task.pull_request.map(|pr| pr.url),
            Some("https://github.com/acme/app/pull/12".to_owned())
        );

        // A forge task's pull request is in its source snapshot; one recorded
        // without a number has none.
        let mut info = info_with(WorkTaskStatus::Done, Some("delivered_pr"));
        info.source_kind = Some("forge_issue".to_owned());
        info.source_meta = Some(serde_json::json!({
            "url": "https://github.com/acme/app/issues/3",
            "result_pr": "https://github.com/acme/app/pull/14"
        }));
        let task = to_task(info);
        assert_eq!(
            task.pull_request,
            Some(TaskPullRequest {
                url: "https://github.com/acme/app/pull/14".to_owned(),
                number: None,
            })
        );

        // Merged: the commit comes along; no pull request.
        let mut info = info_with(WorkTaskStatus::Done, Some("merged"));
        info.merge_commit = Some("abc123".to_owned());
        let task = to_task(info);
        assert_eq!(task.completion, Some(TaskCompletion::Merged));
        assert_eq!(task.merge_commit.as_deref(), Some("abc123"));
        assert_eq!(task.pull_request, None);

        // Accepted without a merge, after an earlier delivery opened one: the
        // pull request it opened still shows.
        let mut info = info_with(WorkTaskStatus::Done, Some("accepted_without_merge"));
        info.delivery = Some(serde_json::json!({
            "pr_url": "https://github.com/acme/app/pull/15",
            "pr_number": 15
        }));
        let task = to_task(info);
        assert_eq!(task.completion, Some(TaskCompletion::AcceptedWithoutMerge));
        assert_eq!(task.pull_request.map(|pr| pr.number), Some(Some(15)));

        // Done before Codeg recorded how: silent, as on the board.
        let mut info = info_with(WorkTaskStatus::Done, None);
        info.delivery = Some(serde_json::json!({
            "pr_url": "https://github.com/acme/app/pull/16",
            "pr_number": 16
        }));
        let task = to_task(info);
        assert_eq!(task.pull_request, None);
        assert_eq!(task.completion, None);

        // Deliverable from the config.
        assert_eq!(
            to_task(info_with(WorkTaskStatus::Todo, None)).deliverable,
            TaskDeliverable::Changes
        );
        let mut info = info_with(WorkTaskStatus::Todo, None);
        info.config = serde_json::json!({ "display_text": "do it", "deliverable": "report" });
        assert_eq!(to_task(info).deliverable, TaskDeliverable::Report);
        let mut info = info_with(WorkTaskStatus::Todo, None);
        info.config = serde_json::json!({ "display_text": "do it", "deliverable": "other" });
        assert_eq!(to_task(info).deliverable, TaskDeliverable::Changes);

        // An extension's task, as the projection reads it from a row.
        let (source, by) = row_extension_origin(
            Some("acme.jira"),
            Some(r#"{"label":"Jira","key":"WEB-142"}"#),
        );
        assert_eq!(
            source,
            Some(TaskSource {
                label: "Jira".to_owned(),
                key: "WEB-142".to_owned(),
                url: None,
            })
        );
        assert_eq!(by, TaskCreatedBy::from_instance("acme.jira"));
        assert_eq!(row_extension_origin(None, None), (None, None));
    }
}
