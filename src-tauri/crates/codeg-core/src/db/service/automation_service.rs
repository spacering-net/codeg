//! Automation CRUD + cron scheduling math. Mode-agnostic: every fn takes a plain
//! `&DatabaseConnection` so both the Tauri command and the Axum handler share it.
//! `config` is stored as an opaque JSON string and replayed wholesale at fire.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use cron::Schedule;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::db::entities::automation::{IsolationMode, TriggerKind};
use crate::db::entities::{automation, automation_run};
use crate::db::error::DbError;
use crate::db::service::conversation_stop_service::{self, StopState};
use crate::models::{
    AgentPick, AutomationConfig, AutomationDraft, AutomationInfo, AutomationRunInfo,
    AutomationRunStatus,
};

/// The `agent_instance` column a draft writes: the source it fixes, the bare
/// kind too, or NULL for by the rules. One of another agent than `agent_type`
/// is refused.
fn instance_column(draft: &AutomationDraft) -> Result<Option<String>, DbError> {
    let Some(id) = &draft.agent_instance else {
        return Ok(None);
    };
    if id.kind().as_wire() != draft.agent_type {
        return Err(DbError::Validation(format!(
            "the connection {id} is not one of {}",
            draft.agent_type
        )));
    }
    Ok(Some(id.to_string()))
}

fn to_info(m: automation::Model) -> AutomationInfo {
    let agent_instance = AgentPick::of_columns(&m.agent_type, m.agent_instance.as_deref())
        .and_then(|pick| pick.fixed);
    AutomationInfo {
        id: m.id,
        name: m.name,
        enabled: m.enabled,
        trigger_kind: m.trigger_kind,
        cron: m.cron,
        timezone: m.timezone,
        next_run_at: m.next_run_at,
        agent_type: m.agent_type,
        agent_instance,
        root_folder_id: m.root_folder_id,
        isolation: m.isolation,
        branch: m.branch,
        is_remote_branch: m.is_remote_branch,
        config: serde_json::from_str(&m.config).unwrap_or(serde_json::Value::Null),
        last_run_at: m.last_run_at,
        last_run_status: m.last_run_status,
        last_run_conversation_id: m.last_run_conversation_id,
        unseen_failures: m.unseen_failures,
        created_at: m.created_at,
        updated_at: m.updated_at,
    }
}

fn run_to_info(m: automation_run::Model) -> AutomationRunInfo {
    AutomationRunInfo {
        id: m.id,
        automation_id: m.automation_id,
        status: m.status,
        trigger: m.trigger,
        scheduled_for: m.scheduled_for,
        started_at: m.started_at,
        waits_until: m.waits_until,
        ended_at: m.ended_at,
        conversation_id: m.conversation_id,
        worktree_folder_id: m.worktree_folder_id,
        stop_reason: m.stop_reason,
        error: m.error,
        summary: m.summary,
        created_at: m.created_at,
    }
}

// ── cron math ──────────────────────────────────────────────────────────────

/// Translate the day-of-week field from the UI/POSIX convention (0-6 = Sun-Sat,
/// with 7 also = Sun) to the `cron` crate's convention (1-7 = Sun-Sat). The
/// builder, humanizer, and templates all speak 0-6, but `cron` 0.12 evaluates
/// `weekday().number_from_sunday()` (Sun=1 .. Sat=7) and rejects 0 — so without
/// this every weekly automation would fire a day early and Sunday would be
/// unschedulable. Numeric tokens are expanded to an explicit set, shifted by
/// `(n % 7) + 1`, then re-emitted as a sorted list — this also sidesteps
/// wrap-around ranges (`6-7` → would be `7-1`). Symbolic day names (`mon`, …)
/// are passed through untouched: the crate's own name table is self-consistent.
fn remap_dow_field(field: &str) -> Result<String, DbError> {
    let field = field.trim();
    if field == "*" {
        return Ok("*".to_string());
    }
    // Day names are already crate-native; don't touch them.
    if field.chars().any(|c| c.is_ascii_alphabetic()) {
        return Ok(field.to_string());
    }
    let invalid = || DbError::Validation(format!("invalid cron day-of-week field '{field}'"));
    let mut days: Vec<u32> = Vec::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(invalid());
        }
        // Optional step: `BASE/STEP`.
        let (base, step) = match part.split_once('/') {
            Some((b, s)) => {
                let step: u32 = s.trim().parse().map_err(|_| invalid())?;
                if step == 0 {
                    return Err(invalid());
                }
                (b.trim(), step)
            }
            None => (part, 1),
        };
        // Resolve the base into an inclusive [lo, hi] range over the UI domain.
        let (lo, hi) = if base == "*" {
            (0u32, 6u32)
        } else if let Some((a, b)) = base.split_once('-') {
            let a: u32 = a.trim().parse().map_err(|_| invalid())?;
            let b: u32 = b.trim().parse().map_err(|_| invalid())?;
            if a > b {
                // Wrap-around ranges (e.g. `5-1`) are unsupported; use a list.
                return Err(invalid());
            }
            (a, b)
        } else {
            let n: u32 = base.parse().map_err(|_| invalid())?;
            (n, n)
        };
        if hi > 7 {
            return Err(invalid());
        }
        for d in (lo..=hi).step_by(step as usize) {
            days.push((d % 7) + 1);
        }
    }
    days.sort_unstable();
    days.dedup();
    if days.is_empty() {
        return Err(invalid());
    }
    Ok(days
        .iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join(","))
}

/// Normalize a user-supplied 5-field cron (`min hour dom mon dow`) to the
/// 6-field form (`sec min hour dom mon dow`) the `cron` crate requires, by
/// remapping the day-of-week field (see [`remap_dow_field`]) and prepending a
/// zero-seconds field. 6/7-field expressions are assumed crate-native and pass
/// through unchanged (nothing first-party emits them).
fn normalize_cron(expr: &str) -> Result<String, DbError> {
    let trimmed = expr.trim();
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    match fields.len() {
        5 => {
            let dow = remap_dow_field(fields[4])?;
            Ok(format!(
                "0 {} {} {} {} {}",
                fields[0], fields[1], fields[2], fields[3], dow
            ))
        }
        6 | 7 => Ok(trimmed.to_string()),
        n => Err(DbError::Validation(format!(
            "cron must have 5 fields (min hour dom mon dow), got {n}"
        ))),
    }
}

/// Next fire instant (UTC) of a 5-field cron evaluated in `timezone`, strictly
/// after `after`. `None` when the schedule has no future occurrence. This is the
/// single source of truth shared by create/update, the scheduler, and the
/// editor's "next run" preview — so preview and actual fire can never diverge.
pub fn compute_next_run(
    cron_expr: &str,
    timezone: &str,
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, DbError> {
    let normalized = normalize_cron(cron_expr)?;
    let schedule = Schedule::from_str(&normalized)
        .map_err(|e| DbError::Validation(format!("invalid cron '{cron_expr}': {e}")))?;
    let tz: Tz = timezone
        .parse()
        .map_err(|_| DbError::Validation(format!("invalid timezone '{timezone}'")))?;
    let after_tz = after.with_timezone(&tz);
    let next = schedule.after(&after_tz).next();
    Ok(next.map(|dt| dt.with_timezone(&Utc)))
}

fn validate_draft(draft: &AutomationDraft) -> Result<(), DbError> {
    if draft.name.trim().is_empty() {
        return Err(DbError::Validation("name is required".into()));
    }
    let cfg: AutomationConfig = serde_json::from_value(draft.config.clone()).unwrap_or_default();
    if cfg.display_text.trim().is_empty() && cfg.prompt_blocks.is_empty() {
        return Err(DbError::Validation("prompt is required".into()));
    }
    // Enqueue-task automations feed a folder-bound board; reject a folderless
    // draft at save so the misconfiguration never becomes a failed run.
    if cfg.action == crate::models::AutomationAction::EnqueueTask && draft.root_folder_id.is_none()
    {
        return Err(DbError::Validation(
            "a target folder is required to enqueue tasks".into(),
        ));
    }
    // A remote branch is resolved by minting a per-run worktree that tracks it;
    // it can't be checked out in the shared root tree (the engine would refuse
    // at fire time). Reject the combination at save so the misconfiguration
    // surfaces immediately instead of as a failed run — covers Web/API callers,
    // not just the UI (which also hides remote branches for shared_in_root).
    if draft.isolation == IsolationMode::SharedInRoot && draft.is_remote_branch {
        return Err(DbError::Validation(
            "a remote branch requires a per-run worktree; it can't be used with shared-in-root \
             isolation"
                .into(),
        ));
    }
    if draft.trigger_kind == TriggerKind::Schedule {
        let cron = draft.cron.as_deref().unwrap_or("").trim();
        if cron.is_empty() {
            return Err(DbError::Validation(
                "cron is required for scheduled automations".into(),
            ));
        }
        // Parses cron + timezone (and surfaces an error before we ever store it).
        compute_next_run(cron, &draft.timezone, Utc::now())?;
    }
    Ok(())
}

/// The `next_run_at` to persist for a draft: only scheduled + enabled automations
/// have one. Manual or disabled automations store `None` (scheduler skips them).
fn next_run_for(
    draft: &AutomationDraft,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, DbError> {
    if !draft.enabled || draft.trigger_kind != TriggerKind::Schedule {
        return Ok(None);
    }
    compute_next_run(draft.cron.as_deref().unwrap_or(""), &draft.timezone, now)
}

// ── CRUD ───────────────────────────────────────────────────────────────────

async fn find_active(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<automation::Model, DbError> {
    let row = automation::Entity::find_by_id(id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("automation {id}")))?;
    if row.deleted_at.is_some() {
        return Err(DbError::NotFound(format!("automation {id}")));
    }
    Ok(row)
}

pub async fn list(conn: &DatabaseConnection) -> Result<Vec<AutomationInfo>, DbError> {
    let rows = automation::Entity::find()
        .filter(automation::Column::DeletedAt.is_null())
        .order_by_desc(automation::Column::UpdatedAt)
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(to_info).collect())
}

pub async fn get(conn: &DatabaseConnection, id: i32) -> Result<AutomationInfo, DbError> {
    Ok(to_info(find_active(conn, id).await?))
}

pub async fn list_runs(
    conn: &DatabaseConnection,
    automation_id: i32,
    limit: u64,
) -> Result<Vec<AutomationRunInfo>, DbError> {
    let rows = automation_run::Entity::find()
        .filter(automation_run::Column::AutomationId.eq(automation_id))
        .order_by_desc(automation_run::Column::CreatedAt)
        .limit(limit)
        .all(conn)
        .await?;
    let mut runs = Vec::with_capacity(rows.len());
    for row in rows {
        runs.push(shown_run(conn, row).await?);
    }
    Ok(runs)
}

/// A run as people see it: one whose conversation waits for its source waits
/// too.
async fn shown_run(
    conn: &DatabaseConnection,
    row: automation_run::Model,
) -> Result<AutomationRunInfo, DbError> {
    let mut run = run_to_info(row);
    let Some(conversation) = run
        .conversation_id
        .filter(|_| run.status == AutomationRunStatus::Running)
    else {
        return Ok(run);
    };
    let stop = conversation_stop_service::get(conn, conversation).await?;
    run.waits_until = stop
        .filter(|stop| stop.state == StopState::Waiting)
        .and_then(|stop| stop.until);
    Ok(run)
}

/// One run, by id (`codeg-cli automations run --wait` follows it).
pub async fn get_run(
    conn: &DatabaseConnection,
    run_id: i32,
) -> Result<Option<AutomationRunInfo>, DbError> {
    match automation_run::Entity::find_by_id(run_id).one(conn).await? {
        Some(row) => shown_run(conn, row).await.map(Some),
        None => Ok(None),
    }
}

#[codeg_macros::boxed_async]
pub async fn create(
    conn: &DatabaseConnection,
    draft: AutomationDraft,
) -> Result<AutomationInfo, DbError> {
    validate_draft(&draft)?;
    let agent_instance = instance_column(&draft)?;
    let now = Utc::now();
    let next_run_at = next_run_for(&draft, now)?;
    let config_str = serde_json::to_string(&draft.config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;

    let active = automation::ActiveModel {
        id: NotSet,
        name: Set(draft.name.trim().to_string()),
        enabled: Set(draft.enabled),
        trigger_kind: Set(draft.trigger_kind),
        cron: Set(draft.cron),
        timezone: Set(draft.timezone),
        next_run_at: Set(next_run_at),
        agent_type: Set(draft.agent_type),
        root_folder_id: Set(draft.root_folder_id),
        isolation: Set(draft.isolation),
        branch: Set(draft.branch),
        is_remote_branch: Set(draft.is_remote_branch),
        config: Set(config_str),
        last_run_at: Set(None),
        last_run_status: Set(None),
        last_run_conversation_id: Set(None),
        unseen_failures: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
        agent_instance: Set(agent_instance),
    };
    Ok(to_info(active.insert(conn).await?))
}

pub async fn update(
    conn: &DatabaseConnection,
    id: i32,
    draft: AutomationDraft,
) -> Result<AutomationInfo, DbError> {
    validate_draft(&draft)?;
    let agent_instance = instance_column(&draft)?;
    let row = find_active(conn, id).await?;
    let now = Utc::now();
    let next_run_at = next_run_for(&draft, now)?;
    let config_str = serde_json::to_string(&draft.config)
        .map_err(|e| DbError::Validation(format!("config not serializable: {e}")))?;

    let mut active = row.into_active_model();
    active.name = Set(draft.name.trim().to_string());
    active.enabled = Set(draft.enabled);
    active.trigger_kind = Set(draft.trigger_kind);
    active.cron = Set(draft.cron);
    active.timezone = Set(draft.timezone);
    active.next_run_at = Set(next_run_at);
    active.agent_type = Set(draft.agent_type);
    active.agent_instance = Set(agent_instance);
    active.root_folder_id = Set(draft.root_folder_id);
    active.isolation = Set(draft.isolation);
    active.branch = Set(draft.branch);
    active.is_remote_branch = Set(draft.is_remote_branch);
    active.config = Set(config_str);
    active.updated_at = Set(now);
    Ok(to_info(active.update(conn).await?))
}

pub async fn set_enabled(
    conn: &DatabaseConnection,
    id: i32,
    enabled: bool,
) -> Result<AutomationInfo, DbError> {
    let row = find_active(conn, id).await?;
    let now = Utc::now();
    let next_run_at = if enabled && row.trigger_kind == TriggerKind::Schedule {
        compute_next_run(row.cron.as_deref().unwrap_or(""), &row.timezone, now)?
    } else {
        None
    };
    let mut active = row.into_active_model();
    active.enabled = Set(enabled);
    active.next_run_at = Set(next_run_at);
    active.updated_at = Set(now);
    Ok(to_info(active.update(conn).await?))
}

/// Soft-delete: hide from the list, stop scheduling. Run history is retained.
pub async fn delete(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    let row = find_active(conn, id).await?;
    let mut active = row.into_active_model();
    active.deleted_at = Set(Some(Utc::now()));
    active.enabled = Set(false);
    active.next_run_at = Set(None);
    active.update(conn).await?;
    Ok(())
}

/// Clear all unseen-failure badges (called when the user opens the view).
pub async fn mark_all_seen(conn: &DatabaseConnection) -> Result<(), DbError> {
    automation::Entity::update_many()
        .col_expr(automation::Column::UnseenFailures, Expr::value(0))
        .filter(automation::Column::UnseenFailures.gt(0))
        .exec(conn)
        .await?;
    Ok(())
}

// ── run lifecycle ────────────────────────────────────────────────────────────

fn run_status_str(s: &AutomationRunStatus) -> &'static str {
    match s {
        AutomationRunStatus::Running => "running",
        AutomationRunStatus::Succeeded => "succeeded",
        AutomationRunStatus::Failed => "failed",
        AutomationRunStatus::Cancelled => "cancelled",
        AutomationRunStatus::Skipped => "skipped",
    }
}

/// True if the automation already has a run in flight (overlap guard).
#[codeg_macros::boxed_async]
pub async fn has_active_run(
    conn: &DatabaseConnection,
    automation_id: i32,
) -> Result<bool, DbError> {
    Ok(active_run(conn, automation_id).await?.is_some())
}

/// The automation's run in flight, one that waits included.
#[codeg_macros::boxed_async]
pub async fn active_run(
    conn: &DatabaseConnection,
    automation_id: i32,
) -> Result<Option<AutomationRunInfo>, DbError> {
    let row = automation_run::Entity::find()
        .filter(automation_run::Column::AutomationId.eq(automation_id))
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .one(conn)
        .await?;
    Ok(row.map(run_to_info))
}

/// Whether a run waits for its source: it hasn't begun, or its conversation
/// stopped and goes on later.
#[codeg_macros::boxed_async]
pub async fn run_waits(
    conn: &DatabaseConnection,
    run: &AutomationRunInfo,
) -> Result<bool, DbError> {
    if run.waits_until.is_some() {
        return Ok(true);
    }
    match run.conversation_id {
        Some(id) => Ok(conversation_stop_service::get(conn, id).await?.is_some()),
        None => Ok(false),
    }
}

/// Have a run that hasn't begun start at `at`. `false` when it ended
/// meanwhile.
#[codeg_macros::boxed_async]
pub async fn postpone_run(
    conn: &DatabaseConnection,
    run_id: i32,
    at: DateTime<Utc>,
) -> Result<bool, DbError> {
    let done = automation_run::Entity::update_many()
        .col_expr(automation_run::Column::WaitsUntil, Expr::value(at))
        .filter(automation_run::Column::Id.eq(run_id))
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// The runs whose wait to begin is over.
#[codeg_macros::boxed_async]
pub async fn list_postponed_due(
    conn: &DatabaseConnection,
    now: DateTime<Utc>,
) -> Result<Vec<AutomationRunInfo>, DbError> {
    let rows = automation_run::Entity::find()
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .filter(automation_run::Column::WaitsUntil.lte(now))
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(run_to_info).collect())
}

/// A run that waited to begin begins now. `false` when it ended, or someone
/// else began it.
#[codeg_macros::boxed_async]
pub async fn begin_postponed(
    conn: &DatabaseConnection,
    run_id: i32,
    now: DateTime<Utc>,
) -> Result<bool, DbError> {
    let done = automation_run::Entity::update_many()
        .col_expr(
            automation_run::Column::WaitsUntil,
            Expr::value(None::<DateTime<Utc>>),
        )
        .col_expr(automation_run::Column::StartedAt, Expr::value(now))
        .filter(automation_run::Column::Id.eq(run_id))
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .filter(automation_run::Column::WaitsUntil.lte(now))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// Insert a fresh `running` run row at launch.
#[codeg_macros::boxed_async]
pub async fn start_run(
    conn: &DatabaseConnection,
    automation_id: i32,
    trigger: &str,
    scheduled_for: Option<DateTime<Utc>>,
) -> Result<AutomationRunInfo, DbError> {
    let now = Utc::now();
    let active = automation_run::ActiveModel {
        id: NotSet,
        automation_id: Set(automation_id),
        status: Set(AutomationRunStatus::Running),
        trigger: Set(trigger.to_string()),
        scheduled_for: Set(scheduled_for),
        started_at: Set(Some(now)),
        waits_until: Set(None),
        ended_at: Set(None),
        conversation_id: Set(None),
        connection_id: Set(None),
        worktree_folder_id: Set(None),
        stop_reason: Set(None),
        error: Set(None),
        summary: Set(None),
        created_at: Set(now),
    };
    let run = active.insert(conn).await?;
    // Reflect the in-flight state on the parent so the list view shows "running"
    // (settle_run overwrites this with the terminal outcome).
    if let Some(auto) = automation::Entity::find_by_id(automation_id).one(conn).await? {
        let mut am = auto.into_active_model();
        am.last_run_status = Set(Some("running".to_string()));
        am.last_run_at = Set(Some(now));
        let _ = am.update(conn).await;
    }
    Ok(run_to_info(run))
}

/// Record a fire suppressed because a prior run was still active (overlap skip).
#[codeg_macros::boxed_async]
pub async fn record_skipped_run(
    conn: &DatabaseConnection,
    automation_id: i32,
    trigger: &str,
    scheduled_for: Option<DateTime<Utc>>,
) -> Result<AutomationRunInfo, DbError> {
    let now = Utc::now();
    let active = automation_run::ActiveModel {
        id: NotSet,
        automation_id: Set(automation_id),
        status: Set(AutomationRunStatus::Skipped),
        trigger: Set(trigger.to_string()),
        scheduled_for: Set(scheduled_for),
        started_at: Set(None),
        waits_until: Set(None),
        ended_at: Set(Some(now)),
        conversation_id: Set(None),
        connection_id: Set(None),
        worktree_folder_id: Set(None),
        stop_reason: Set(None),
        error: Set(Some("previous run still active".to_string())),
        summary: Set(None),
        created_at: Set(now),
    };
    Ok(run_to_info(active.insert(conn).await?))
}

/// Bind the produced conversation + live connection + worktree to a run after
/// launch. Only sets the provided fields (None leaves the column unchanged).
#[codeg_macros::boxed_async]
pub async fn attach_run_runtime(
    conn: &DatabaseConnection,
    run_id: i32,
    conversation_id: Option<i32>,
    connection_id: Option<String>,
    worktree_folder_id: Option<i32>,
) -> Result<(), DbError> {
    let row = automation_run::Entity::find_by_id(run_id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("automation_run {run_id}")))?;
    let mut active = row.into_active_model();
    if conversation_id.is_some() {
        active.conversation_id = Set(conversation_id);
    }
    if connection_id.is_some() {
        active.connection_id = Set(connection_id);
    }
    if worktree_folder_id.is_some() {
        active.worktree_folder_id = Set(worktree_folder_id);
    }
    active.update(conn).await?;
    Ok(())
}

/// Drop every link to `conversation_id` that run `run_id` made — the row its
/// launch made for a prompt an extension then refused, discarded since — so
/// neither the run's history nor its automation's last run (a cancel may have
/// settled the run meanwhile) points at a deleted conversation. One
/// transaction; each only while it still names that row. Returns whether the
/// run did.
pub async fn detach_run_conversation(
    conn: &DatabaseConnection,
    run_id: i32,
    conversation_id: i32,
) -> Result<bool, DbError> {
    use sea_orm::TransactionTrait;
    let txn = conn.begin().await?;
    // The write comes first, so the transaction holds the write lock before
    // it reads anything (no stale snapshot to upgrade).
    let res = automation_run::Entity::update_many()
        .col_expr(
            automation_run::Column::ConversationId,
            Expr::value(None::<i32>),
        )
        .filter(automation_run::Column::Id.eq(run_id))
        .filter(automation_run::Column::ConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;
    let Some(run) = automation_run::Entity::find_by_id(run_id).one(&txn).await? else {
        txn.rollback().await?;
        return Ok(false);
    };
    automation::Entity::update_many()
        .col_expr(
            automation::Column::LastRunConversationId,
            Expr::value(None::<i32>),
        )
        .filter(automation::Column::Id.eq(run.automation_id))
        .filter(automation::Column::LastRunConversationId.eq(conversation_id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(res.rows_affected > 0)
}

/// Settle a run to a terminal state. CAS on `status = running` so an event-driven
/// settle and the reconcile backstop can never double-settle. Denormalizes the
/// outcome onto the parent automation and bumps `unseen_failures` on failure.
/// Returns `true` if this call performed the settle, `false` if already settled.
#[codeg_macros::boxed_async]
pub async fn settle_run(
    conn: &DatabaseConnection,
    run_id: i32,
    status: AutomationRunStatus,
    stop_reason: Option<String>,
    error: Option<String>,
    summary: Option<String>,
) -> Result<bool, DbError> {
    use sea_orm::TransactionTrait;
    let txn = conn.begin().await?;
    let now = Utc::now();

    // CAS: flip only a still-running row (idempotent across event + reconcile).
    let flipped = automation_run::Entity::update_many()
        .col_expr(
            automation_run::Column::Status,
            Expr::value(run_status_str(&status)),
        )
        .filter(automation_run::Column::Id.eq(run_id))
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .exec(&txn)
        .await?;
    if flipped.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(false);
    }

    // Fill the remaining run fields.
    let run = automation_run::Entity::find_by_id(run_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("automation_run {run_id}")))?;
    let automation_id = run.automation_id;
    let conversation_id = run.conversation_id;
    let mut rm = run.into_active_model();
    rm.waits_until = Set(None);
    rm.ended_at = Set(Some(now));
    rm.stop_reason = Set(stop_reason);
    rm.error = Set(error);
    rm.summary = Set(summary);
    rm.update(&txn).await?;

    // Denormalize onto the parent automation (drives the list view + badge).
    if let Some(auto) = automation::Entity::find_by_id(automation_id)
        .one(&txn)
        .await?
    {
        let prev_unseen = auto.unseen_failures;
        let mut am = auto.into_active_model();
        am.last_run_at = Set(Some(now));
        am.last_run_status = Set(Some(run_status_str(&status).to_string()));
        am.last_run_conversation_id = Set(conversation_id);
        if status == AutomationRunStatus::Failed {
            am.unseen_failures = Set(prev_unseen + 1);
        }
        am.update(&txn).await?;
    }

    txn.commit().await?;
    Ok(true)
}

/// All currently-running runs — hydrates the completion index at boot and drives
/// the reconcile sweep.
#[codeg_macros::boxed_async]
pub async fn list_active_runs(
    conn: &DatabaseConnection,
) -> Result<Vec<AutomationRunInfo>, DbError> {
    let rows = automation_run::Entity::find()
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(run_to_info).collect())
}

/// On boot no ACP connections survive, so every still-`running` run is an
/// interruption, but for one that waits: it begins or goes on when it is time.
/// Fail them (never fake success, never re-fire — the automation re-fires
/// naturally on its next schedule). Returns how many were reconciled.
pub async fn boot_reconcile_interrupted(conn: &DatabaseConnection) -> Result<u64, DbError> {
    let active = list_active_runs(conn).await?;
    let mut n = 0;
    for r in active {
        if run_waits(conn, &r).await? {
            continue;
        }
        if settle_run(
            conn,
            r.id,
            AutomationRunStatus::Failed,
            None,
            Some("interrupted by restart".to_string()),
            None,
        )
        .await?
        {
            n += 1;
        }
    }
    Ok(n)
}

// ── scheduling ───────────────────────────────────────────────────────────────

/// Ids of enabled, scheduled automations whose next fire is due (`next_run_at <=
/// now`). NULL `next_run_at` (disabled/manual/exhausted) is excluded.
#[codeg_macros::boxed_async]
pub async fn list_due(
    conn: &DatabaseConnection,
    now: DateTime<Utc>,
) -> Result<Vec<i32>, DbError> {
    let rows = automation::Entity::find()
        .filter(automation::Column::Enabled.eq(true))
        .filter(automation::Column::DeletedAt.is_null())
        .filter(automation::Column::TriggerKind.eq(TriggerKind::Schedule))
        .filter(automation::Column::NextRunAt.lte(now))
        .all(conn)
        .await?;
    Ok(rows.into_iter().map(|m| m.id).collect())
}

/// Atomically claim a due automation's current fire slot: advance `next_run_at`
/// to the next cron instant after `now` via a CAS on the read value, so exactly
/// one runner fires the slot — even across a desktop + server both pointing at
/// the same DB, and across restarts. Returns the claimed slot instant (to stamp
/// on the run), or `None` if not actually due or the race was lost.
///
/// `next_run_at` is recomputed forward from `now` (never replays every missed
/// minute), so a process that was down across a slot catches up with a single
/// fire, not a storm.
#[codeg_macros::boxed_async]
pub async fn claim_due(
    conn: &DatabaseConnection,
    automation_id: i32,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, DbError> {
    use sea_orm::TransactionTrait;
    let txn = conn.begin().await?;

    let Some(row) = automation::Entity::find_by_id(automation_id).one(&txn).await? else {
        txn.rollback().await?;
        return Ok(None);
    };
    if !row.enabled || row.deleted_at.is_some() || row.trigger_kind != TriggerKind::Schedule {
        txn.rollback().await?;
        return Ok(None);
    }
    let Some(slot) = row.next_run_at else {
        txn.rollback().await?;
        return Ok(None);
    };
    if slot > now {
        txn.rollback().await?;
        return Ok(None);
    }

    let next = compute_next_run(row.cron.as_deref().unwrap_or(""), &row.timezone, now)?;
    let res = automation::Entity::update_many()
        .col_expr(automation::Column::NextRunAt, Expr::value(next))
        .filter(automation::Column::Id.eq(automation_id))
        .filter(automation::Column::NextRunAt.eq(slot))
        .exec(&txn)
        .await?;
    if res.rows_affected != 1 {
        txn.rollback().await?;
        return Ok(None);
    }
    txn.commit().await?;
    Ok(Some(slot))
}

/// Best-effort retention: delete run rows older than `keep_days`. Spawned
/// conversations / worktrees are the user's artifacts and are NOT touched.
pub async fn prune_old_runs(
    conn: &DatabaseConnection,
    keep_days: i64,
) -> Result<u64, DbError> {
    let cutoff = Utc::now() - chrono::Duration::days(keep_days);
    // Only prune terminal rows. A still-`running` row must survive regardless of
    // age: deleting it would defeat the one-active-run unique index (letting a
    // duplicate fire) and orphan the live run's worktree/conversation. In normal
    // operation reconcile force-fails a run long before the retention window, so
    // this only guards the pathological "stuck running past retention" case.
    // NOTE: this deletes the run *rows*; the per-run worktree directory + branch
    // (`automation/<id>/run-<id>`) created for `worktree_per_run` are not yet
    // garbage-collected here — tracked as a follow-up (bounded GC of those
    // artifacts keyed on the run's worktree_folder_id + name signature).
    let res = automation_run::Entity::delete_many()
        .filter(automation_run::Column::CreatedAt.lt(cutoff))
        .filter(automation_run::Column::Status.ne(AutomationRunStatus::Running))
        .exec(conn)
        .await?;
    Ok(res.rows_affected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use codeg_protocol::agent::AgentInstanceId;

    fn draft(name: &str, cron: Option<&str>) -> AutomationDraft {
        AutomationDraft {
            name: name.to_string(),
            enabled: true,
            trigger_kind: if cron.is_some() {
                TriggerKind::Schedule
            } else {
                TriggerKind::Manual
            },
            cron: cron.map(|c| c.to_string()),
            timezone: "UTC".to_string(),
            agent_type: "claude_code".to_string(),
            agent_instance: None,
            root_folder_id: None,
            isolation: crate::models::IsolationMode::WorktreePerRun,
            branch: None,
            is_remote_branch: false,
            config: serde_json::json!({ "display_text": "do the thing", "prompt_blocks": [] }),
        }
    }

    #[tokio::test]
    async fn create_list_get_roundtrip() {
        let db = fresh_in_memory_db().await;
        let created = create(&db.conn, draft("nightly", Some("0 0 * * *")))
            .await
            .expect("create");
        assert_eq!(created.name, "nightly");
        assert!(created.next_run_at.is_some(), "scheduled+enabled has next_run");

        let listed = list(&db.conn).await.expect("list");
        assert_eq!(listed.len(), 1);
        let fetched = get(&db.conn, created.id).await.expect("get");
        assert_eq!(fetched.id, created.id);
    }

    #[tokio::test]
    async fn enqueue_action_requires_folder() {
        let db = fresh_in_memory_db().await;
        let mut d = draft("queue it", None);
        d.config = serde_json::json!({
            "action": "enqueue_task",
            "display_text": "do the thing",
            "prompt_blocks": [],
        });
        let err = create(&db.conn, d.clone()).await.expect_err("no folder");
        assert!(err.to_string().contains("target folder"), "got: {err}");

        // Legacy configs (no action field) stay valid without a folder.
        assert!(create(&db.conn, draft("classic", None)).await.is_ok());
    }

    #[tokio::test]
    async fn manual_has_no_next_run() {
        let db = fresh_in_memory_db().await;
        let created = create(&db.conn, draft("on demand", None)).await.expect("create");
        assert!(created.next_run_at.is_none());
    }

    #[tokio::test]
    async fn toggle_recomputes_next_run() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("nightly", Some("0 0 * * *")))
            .await
            .expect("create");
        let off = set_enabled(&db.conn, a.id, false).await.expect("disable");
        assert!(off.next_run_at.is_none(), "disabled clears next_run");
        let on = set_enabled(&db.conn, a.id, true).await.expect("enable");
        assert!(on.next_run_at.is_some(), "re-enable recomputes next_run");
    }

    #[tokio::test]
    async fn soft_delete_hides() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("temp", Some("*/5 * * * *")))
            .await
            .expect("create");
        delete(&db.conn, a.id).await.expect("delete");
        assert!(list(&db.conn).await.expect("list").is_empty());
        assert!(get(&db.conn, a.id).await.is_err(), "deleted not gettable");
    }

    #[tokio::test]
    async fn validation_rejects_bad_input() {
        let db = fresh_in_memory_db().await;
        assert!(create(&db.conn, draft("", Some("0 0 * * *"))).await.is_err());
        let mut no_prompt = draft("x", Some("0 0 * * *"));
        no_prompt.config = serde_json::json!({ "display_text": "", "prompt_blocks": [] });
        assert!(create(&db.conn, no_prompt).await.is_err());
        let mut bad_cron = draft("x", Some("not a cron"));
        bad_cron.cron = Some("not a cron".to_string());
        assert!(create(&db.conn, bad_cron).await.is_err());
        let mut sched_no_cron = draft("x", Some("0 0 * * *"));
        sched_no_cron.cron = None;
        assert!(create(&db.conn, sched_no_cron).await.is_err());
    }

    #[test]
    fn compute_next_run_daily_utc() {
        let after = DateTime::parse_from_rfc3339("2026-06-21T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next = compute_next_run("0 0 * * *", "UTC", after)
            .expect("compute")
            .expect("has next");
        assert_eq!(next.to_rfc3339(), "2026-06-22T00:00:00+00:00");
    }

    #[test]
    fn compute_next_run_honors_timezone() {
        // Daily midnight in Shanghai (UTC+8) = 16:00 UTC the previous day.
        let after = DateTime::parse_from_rfc3339("2026-06-21T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next = compute_next_run("0 0 * * *", "Asia/Shanghai", after)
            .expect("compute")
            .expect("has next");
        assert_eq!(next.to_rfc3339(), "2026-06-21T16:00:00+00:00");
    }

    #[test]
    fn compute_next_run_rejects_bad_tz() {
        let now = Utc::now();
        assert!(compute_next_run("0 0 * * *", "Not/AZone", now).is_err());
    }

    #[test]
    fn remap_dow_field_translates_ui_convention() {
        // Singles: UI 0-6 (Sun-Sat) → crate 1-7 (Sun-Sat); 7 is an alias for Sun.
        assert_eq!(remap_dow_field("*").unwrap(), "*");
        assert_eq!(remap_dow_field("0").unwrap(), "1"); // Sun
        assert_eq!(remap_dow_field("1").unwrap(), "2"); // Mon
        assert_eq!(remap_dow_field("6").unwrap(), "7"); // Sat
        assert_eq!(remap_dow_field("7").unwrap(), "1"); // Sun alias
        // Ranges expand + re-emit as a sorted list (no wrap-around output).
        assert_eq!(remap_dow_field("1-5").unwrap(), "2,3,4,5,6"); // weekdays preset
        assert_eq!(remap_dow_field("6-7").unwrap(), "1,7"); // Sat,Sun
        assert_eq!(remap_dow_field("0-7").unwrap(), "1,2,3,4,5,6,7");
        // Lists + steps.
        assert_eq!(remap_dow_field("0,7").unwrap(), "1");
        assert_eq!(remap_dow_field("0,2,4").unwrap(), "1,3,5");
        assert_eq!(remap_dow_field("*/2").unwrap(), "1,3,5,7");
        assert_eq!(remap_dow_field("*/3").unwrap(), "1,4,7");
        assert_eq!(remap_dow_field("1-5/2").unwrap(), "2,4,6");
        // Day names are crate-native already — passed through verbatim.
        assert_eq!(remap_dow_field("MON").unwrap(), "MON");
        // Rejections.
        assert!(remap_dow_field("8").is_err());
        assert!(remap_dow_field("7-8").is_err());
        assert!(remap_dow_field("5-1").is_err()); // wrap-around
        assert!(remap_dow_field("*/0").is_err());
        assert!(remap_dow_field("").is_err());
    }

    #[test]
    fn normalize_cron_remaps_dow_and_passes_through_seconds_form() {
        // 5-field: prepend seconds + remap DOW (Mon: UI 1 → crate 2).
        assert_eq!(normalize_cron("0 9 * * 1").unwrap(), "0 0 9 * * 2");
        // DOW `*` is untouched.
        assert_eq!(normalize_cron("0 0 * * *").unwrap(), "0 0 0 * * *");
        // 6-field is assumed crate-native and passes through verbatim.
        assert_eq!(normalize_cron("0 0 9 * * 2").unwrap(), "0 0 9 * * 2");
    }

    /// Regression for the day-of-week off-by-one: a weekly cron must fire on the
    /// weekday the UI label promises (UI 0=Sun..6=Sat), not a day early.
    #[test]
    fn compute_next_run_weekly_lands_on_intended_weekday() {
        use chrono::Datelike;
        // 2026-06-21 is a Sunday, so the search window covers a full week.
        let after = DateTime::parse_from_rfc3339("2026-06-21T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let cases = [
            ("0 9 * * 0", chrono::Weekday::Sun),
            ("0 9 * * 1", chrono::Weekday::Mon),
            ("0 9 * * 2", chrono::Weekday::Tue),
            ("0 9 * * 3", chrono::Weekday::Wed),
            ("0 9 * * 4", chrono::Weekday::Thu),
            ("0 9 * * 5", chrono::Weekday::Fri),
            ("0 9 * * 6", chrono::Weekday::Sat),
            ("0 9 * * 7", chrono::Weekday::Sun), // 7 alias for Sunday
        ];
        for (cron, want) in cases {
            let next = compute_next_run(cron, "UTC", after)
                .expect("compute")
                .expect("has next");
            assert_eq!(next.weekday(), want, "cron `{cron}` fired on the wrong day");
        }
    }

    /// The "weekdays" preset (`1-5`) must fire Mon–Fri only, never Sat/Sun.
    #[test]
    fn compute_next_run_weekdays_preset_excludes_weekend() {
        use chrono::Datelike;
        let mut cursor = DateTime::parse_from_rfc3339("2026-06-21T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        for _ in 0..7 {
            let next = compute_next_run("0 9 * * 1-5", "UTC", cursor)
                .expect("compute")
                .expect("has next");
            assert!(
                matches!(
                    next.weekday(),
                    chrono::Weekday::Mon
                        | chrono::Weekday::Tue
                        | chrono::Weekday::Wed
                        | chrono::Weekday::Thu
                        | chrono::Weekday::Fri
                ),
                "weekdays preset fired on {:?}",
                next.weekday()
            );
            cursor = next + chrono::Duration::minutes(1);
        }
    }

    #[tokio::test]
    async fn run_lifecycle_settle_is_idempotent() {
        let db = fresh_in_memory_db().await;
        let folder_id = crate::db::test_helpers::seed_folder(&db, "/tmp/automation-test").await;
        let conv_id = crate::db::test_helpers::seed_conversation(
            &db,
            folder_id,
            crate::models::AgentType::ClaudeCode,
        )
        .await;
        let a = create(&db.conn, draft("nightly", Some("0 0 * * *")))
            .await
            .unwrap();
        assert!(!has_active_run(&db.conn, a.id).await.unwrap());

        let run = start_run(&db.conn, a.id, "manual", None).await.unwrap();
        assert!(has_active_run(&db.conn, a.id).await.unwrap());
        attach_run_runtime(&db.conn, run.id, Some(conv_id), Some("conn-1".into()), None)
            .await
            .unwrap();

        // First settle wins; a second (event vs reconcile race) is a no-op.
        assert!(settle_run(
            &db.conn,
            run.id,
            AutomationRunStatus::Succeeded,
            Some("end_turn".into()),
            None,
            Some("did it".into()),
        )
        .await
        .unwrap());
        assert!(!settle_run(
            &db.conn,
            run.id,
            AutomationRunStatus::Failed,
            None,
            Some("late".into()),
            None,
        )
        .await
        .unwrap());

        assert!(!has_active_run(&db.conn, a.id).await.unwrap());
        let got = get(&db.conn, a.id).await.unwrap();
        assert_eq!(got.last_run_status.as_deref(), Some("succeeded"));
        assert_eq!(got.last_run_conversation_id, Some(conv_id));
        assert_eq!(got.unseen_failures, 0);
    }

    #[tokio::test]
    async fn failed_run_bumps_unseen_until_marked() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("x", Some("0 0 * * *"))).await.unwrap();
        let run = start_run(&db.conn, a.id, "schedule", None).await.unwrap();
        settle_run(
            &db.conn,
            run.id,
            AutomationRunStatus::Failed,
            None,
            Some("boom".into()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(get(&db.conn, a.id).await.unwrap().unseen_failures, 1);
        mark_all_seen(&db.conn).await.unwrap();
        assert_eq!(get(&db.conn, a.id).await.unwrap().unseen_failures, 0);
    }

    #[tokio::test]
    async fn boot_reconcile_fails_active_runs() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("x", Some("0 0 * * *"))).await.unwrap();
        let _ = start_run(&db.conn, a.id, "schedule", None).await.unwrap();
        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 1);
        assert!(!has_active_run(&db.conn, a.id).await.unwrap());
        let runs = list_runs(&db.conn, a.id, 10).await.unwrap();
        assert_eq!(runs[0].status, AutomationRunStatus::Failed);
        assert_eq!(runs[0].error.as_deref(), Some("interrupted by restart"));
    }

    /// A run that waits, before it began or in its conversation, goes on after
    /// a restart; the ones that did not are still interrupted.
    #[tokio::test]
    async fn boot_leaves_a_run_that_waits_alone() {
        use crate::db::test_helpers::{seed_conversation, seed_folder};
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/automation-waits").await;
        let mut runs = Vec::new();
        for name in ["begins later", "stopped", "interrupted"] {
            let a = create(&db.conn, draft(name, Some("0 0 * * *"))).await.unwrap();
            let run = start_run(&db.conn, a.id, "schedule", None).await.unwrap();
            runs.push((a.id, run.id));
        }
        let reset = Utc::now() + chrono::Duration::hours(2);
        assert!(postpone_run(&db.conn, runs[0].1, reset).await.unwrap());
        for (index, stopped) in [(1, true), (2, false)] {
            let kind = crate::models::AgentType::ClaudeCode;
            let conversation = seed_conversation(&db, folder, kind).await;
            attach_run_runtime(&db.conn, runs[index].1, Some(conversation), None, None)
                .await
                .unwrap();
            if stopped {
                put_stop(&db, conversation, reset).await;
            }
        }

        assert_eq!(boot_reconcile_interrupted(&db.conn).await.unwrap(), 1);
        for (index, waits) in [(0, true), (1, true), (2, false)] {
            let run = get_run(&db.conn, runs[index].1).await.unwrap().unwrap();
            let status = if waits {
                AutomationRunStatus::Running
            } else {
                AutomationRunStatus::Failed
            };
            assert_eq!(run.status, status, "{index}");
            assert_eq!(run.waits_until.is_some(), waits, "{index}");
            let shown = list_runs(&db.conn, runs[index].0, 10).await.unwrap();
            assert_eq!(shown[0].waits_until, run.waits_until);
        }
    }

    async fn put_stop(db: &crate::db::AppDatabase, conversation_id: i32, until: DateTime<Utc>) {
        let stop = conversation_stop_service::NewStop {
            conversation_id,
            attempt_id: "turn/1".into(),
            instance: "claude_code@work".parse().unwrap(),
            reason: codeg_protocol::agent::OutReason::UsageLimit,
            until: Some(until),
            state: StopState::Waiting,
            failure: None,
            input: None,
            evidence: None,
            owner: None,
            unattended: true,
        };
        conversation_stop_service::put(&db.conn, stop).await.unwrap();
    }

    /// A postponed run begins once, when it is time, and not after it was
    /// cancelled.
    #[tokio::test]
    async fn a_postponed_run_begins_once() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("later", None)).await.unwrap();
        let run = start_run(&db.conn, a.id, "manual", None).await.unwrap();
        let now = Utc::now();
        let reset = now + chrono::Duration::hours(1);
        assert!(postpone_run(&db.conn, run.id, reset).await.unwrap());
        assert!(list_postponed_due(&db.conn, now).await.unwrap().is_empty());
        assert!(!begin_postponed(&db.conn, run.id, now).await.unwrap());

        let due = list_postponed_due(&db.conn, reset).await.unwrap();
        assert_eq!(due.len(), 1);
        assert!(begin_postponed(&db.conn, run.id, reset).await.unwrap());
        assert!(!begin_postponed(&db.conn, run.id, reset).await.unwrap());
        assert!(list_postponed_due(&db.conn, reset).await.unwrap().is_empty());

        assert!(postpone_run(&db.conn, run.id, reset).await.unwrap());
        settle_run(&db.conn, run.id, AutomationRunStatus::Cancelled, None, None, None)
            .await
            .unwrap();
        assert!(!postpone_run(&db.conn, run.id, reset).await.unwrap());
        assert!(!begin_postponed(&db.conn, run.id, reset).await.unwrap());
        let ended = get_run(&db.conn, run.id).await.unwrap().unwrap();
        assert_eq!(ended.waits_until, None);
    }

    #[tokio::test]
    async fn skipped_run_recorded() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("x", Some("0 0 * * *"))).await.unwrap();
        record_skipped_run(&db.conn, a.id, "schedule", None)
            .await
            .unwrap();
        let runs = list_runs(&db.conn, a.id, 10).await.unwrap();
        assert_eq!(runs[0].status, AutomationRunStatus::Skipped);
    }

    async fn force_next_run_at(db: &crate::db::AppDatabase, id: i32, at: DateTime<Utc>) {
        let mut am = automation::Entity::find_by_id(id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into_active_model();
        am.next_run_at = Set(Some(at));
        am.update(&db.conn).await.unwrap();
    }

    #[tokio::test]
    async fn claim_due_is_exclusive_and_advances() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("min", Some("* * * * *"))).await.unwrap();
        let past = Utc::now() - chrono::Duration::minutes(5);
        force_next_run_at(&db, a.id, past).await;

        assert_eq!(list_due(&db.conn, Utc::now()).await.unwrap(), vec![a.id]);

        // First claim wins and returns the slot it consumed.
        assert_eq!(claim_due(&db.conn, a.id, Utc::now()).await.unwrap(), Some(past));
        // Second claim of the same slot loses (next_run_at already advanced).
        assert!(claim_due(&db.conn, a.id, Utc::now()).await.unwrap().is_none());
        // next_run_at jumped to a future slot — no replay of missed minutes.
        assert!(get(&db.conn, a.id).await.unwrap().next_run_at.unwrap() > Utc::now());
        // No longer due.
        assert!(list_due(&db.conn, Utc::now()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn disabled_automation_not_due() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("x", Some("* * * * *"))).await.unwrap();
        force_next_run_at(&db, a.id, Utc::now() - chrono::Duration::minutes(1)).await;
        set_enabled(&db.conn, a.id, false).await.unwrap();
        // Disable clears next_run_at, so it's not due and claim is a no-op.
        assert!(list_due(&db.conn, Utc::now()).await.unwrap().is_empty());
        assert!(claim_due(&db.conn, a.id, Utc::now()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn prune_removes_old_runs() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, draft("x", Some("0 0 * * *"))).await.unwrap();
        let run = start_run(&db.conn, a.id, "schedule", None).await.unwrap();
        let mut rm = automation_run::Entity::find_by_id(run.id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into_active_model();
        rm.created_at = Set(Utc::now() - chrono::Duration::days(60));
        rm.update(&db.conn).await.unwrap();

        // A still-running run is never pruned, however old — pruning it would
        // defeat the one-active-run guard and orphan the live run.
        assert_eq!(prune_old_runs(&db.conn, 30).await.unwrap(), 0);
        assert!(!list_runs(&db.conn, a.id, 10).await.unwrap().is_empty());

        // Once terminal, an old run is pruned.
        settle_run(
            &db.conn,
            run.id,
            AutomationRunStatus::Succeeded,
            Some("end_turn".into()),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(prune_old_runs(&db.conn, 30).await.unwrap(), 1);
        assert!(list_runs(&db.conn, a.id, 10).await.unwrap().is_empty());
    }

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid instance id")
    }

    fn on(instance: &str) -> AutomationDraft {
        let instance = id(instance);
        AutomationDraft {
            agent_type: instance.kind().as_wire().into_owned(),
            agent_instance: Some(instance),
            ..draft("nightly", None)
        }
    }

    /// The agent alone: by the rules.
    fn by_rules(agent_type: &str) -> AutomationDraft {
        AutomationDraft {
            agent_type: agent_type.to_string(),
            agent_instance: None,
            ..draft("nightly", None)
        }
    }

    async fn stored_column(conn: &DatabaseConnection, id: i32) -> Option<String> {
        automation::Entity::find_by_id(id)
            .one(conn)
            .await
            .unwrap()
            .unwrap()
            .agent_instance
    }

    #[tokio::test]
    async fn an_automation_without_a_source_is_by_the_rules() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, by_rules("codex")).await.unwrap();
        assert_eq!(a.agent_instance, None);
        assert_eq!(stored_column(&db.conn, a.id).await, None);
        // One whose agent codeg does not know still loads.
        let odd = create(&db.conn, by_rules("no_such_agent")).await.unwrap();
        assert_eq!(odd.agent_instance, None);
    }

    /// The bare kind is fixed to the agent's own settings, so it is stored
    /// like any other source and never reads as by the rules.
    #[tokio::test]
    async fn a_fixed_source_is_written_and_read_back() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, on("codex@work")).await.unwrap();
        assert_eq!(a.agent_type, "codex");
        assert_eq!(a.agent_instance, Some(id("codex@work")));
        for source in ["codex", "claude_code@team"] {
            let moved = update(&db.conn, a.id, on(source)).await.unwrap();
            assert_eq!(moved.agent_type, id(source).kind().as_wire());
            assert_eq!(moved.agent_instance, Some(id(source)));
            assert_eq!(stored_column(&db.conn, a.id).await.as_deref(), Some(source));
            assert_eq!(
                get(&db.conn, a.id).await.unwrap().agent_instance,
                Some(id(source))
            );
        }
    }

    /// A save is the whole automation: without a source it is by the rules
    /// again.
    #[tokio::test]
    async fn a_save_without_a_source_puts_it_back_to_the_rules() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, on("codex@work")).await.unwrap();
        let back = update(&db.conn, a.id, by_rules("codex")).await.unwrap();
        assert_eq!(back.agent_instance, None);
        assert_eq!(stored_column(&db.conn, a.id).await, None);
    }

    #[tokio::test]
    async fn a_source_of_another_agent_is_refused() {
        let db = fresh_in_memory_db().await;
        let a = create(&db.conn, on("codex")).await.unwrap();
        let mut crossed = on("claude_code@team");
        crossed.agent_type = "codex".to_string();
        assert!(matches!(
            update(&db.conn, a.id, crossed).await,
            Err(DbError::Validation(_))
        ));
        assert_eq!(stored_column(&db.conn, a.id).await.as_deref(), Some("codex"));
    }
}
