//! Automations (plan §6.2 `automations:*`).
//!
//! Owner after wave 0: M2. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! Every method calls the root package's `commands/automation.rs` `_core`
//! functions directly. `automations/list` only reads; the gateway refuses
//! `create` and `runNow` in a hook before they reach this file (plan §6.3).
//! Nothing here emits an extension event: `automation.run.*` is projected in
//! the automation engine (stream EV).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use codeg_extension::api::automations::{
    Automation, AutomationIsolation, AutomationList, AutomationRunStatus, AutomationTrigger,
    CreateAutomationParams, ListAutomationsParams, RunAutomationParams, RunAutomationResult,
};
use codeg_extension::{ExtError, ExtResult};

use crate::acp::chat_authoring::local_timezone;
use crate::acp::types::PromptInputBlock;
use crate::app_error::AppErrorCode;
use crate::commands::automation::{
    automation_create_core, automation_get_core, automation_list_core, automation_run_now_core,
};
use crate::db::error::DbError;
use crate::db::service::folder_service;
use crate::extensions::gateway::MethodContext;
use crate::git_repo::ensure_git_repo;
use crate::models::{
    AgentType, AutomationConfig, AutomationDraft, AutomationInfo, IsolationMode, TriggerKind,
};

/// The `config_values` key the composer (and every agent's option list)
/// keeps the model under.
const MODEL_OPTION: &str = "model";

/// What `automation_run_now_core` says when this process does not hold the
/// automation engine.
const ENGINE_NOT_RUNNING: &str = "automation engine not running";
/// What the engine says when the automation's previous run is still going
/// (this one is recorded as skipped).
const PREVIOUS_RUN_ACTIVE: &str = "previous run still active";

/// `automations/list`. Lists automations (`automation_*_core`, read-only).
///
/// Most recently changed first. Errors: `internal`.
pub async fn list(
    cx: &MethodContext<'_>,
    params: ListAutomationsParams,
) -> ExtResult<AutomationList> {
    let ListAutomationsParams {} = params;
    let infos = automation_list_core(&cx.deps.services.db)
        .await
        .map_err(db_error)?;
    Ok(AutomationList {
        automations: infos.into_iter().map(to_automation).collect(),
    })
}

/// `automations/create`. Creates an automation (`automation_create_core`).
///
/// A one-block text prompt that starts a session in the folder (the
/// composer's "launch session" action). Defaults: run by hand only (no
/// `schedule`), a fresh worktree per run, enabled, the schedule read in the
/// backend's time zone. `model` is stored as the `model` option value.
///
/// Errors: `invalid_params` (empty name or prompt, unknown agent, non-decimal
/// `folderId`, a bad cron expression or time zone), `not_found` (no such
/// folder), `internal`.
pub async fn create(
    cx: &MethodContext<'_>,
    params: CreateAutomationParams,
) -> ExtResult<Automation> {
    if params.name.trim().is_empty() {
        return Err(ExtError::invalid_params("name is required"));
    }
    if params.prompt.trim().is_empty() {
        return Err(ExtError::invalid_params("prompt is required"));
    }
    let agent = AgentType::from_wire(&params.agent)
        .ok_or_else(|| ExtError::invalid_params(format!("unknown agent {:?}", params.agent)))?;
    let folder_id = params
        .folder_id
        .as_deref()
        .map(|raw| parse_id(raw, "folderId"))
        .transpose()?;

    let db = &cx.deps.services.db;
    let folder = match folder_id {
        Some(folder_id) => Some(
            folder_service::get_folder_by_id(&db.conn, folder_id)
                .await
                .map_err(db_error)?
                .ok_or_else(|| ExtError::not_found(format!("no folder {folder_id}")))?,
        ),
        None => None,
    };
    // A shared run `git checkout`s this word in the folder: only an existing
    // local branch, never an option or a path.
    let branch = params.branch.filter(|branch| !branch.is_empty());
    if let Some(branch) = branch.as_deref() {
        check_branch_name(branch)?;
        if let Some(folder) = &folder {
            ensure_local_branch(&folder.path, folder.id, branch).await?;
        }
    }

    let (trigger_kind, cron, timezone) = match params.schedule {
        Some(schedule) => (
            TriggerKind::Schedule,
            Some(schedule.cron),
            schedule
                .timezone
                .filter(|zone| !zone.is_empty())
                .unwrap_or_else(local_timezone),
        ),
        None => (TriggerKind::Manual, None, local_timezone()),
    };
    let isolation = match params.isolation.unwrap_or_default() {
        AutomationIsolation::Worktree => IsolationMode::WorktreePerRun,
        AutomationIsolation::Shared => IsolationMode::SharedInRoot,
    };

    let mut config_values = BTreeMap::new();
    if let Some(model) = params.model.filter(|model| !model.is_empty()) {
        config_values.insert(MODEL_OPTION.to_owned(), model);
    }
    let config = AutomationConfig {
        prompt_blocks: text_prompt_blocks(&params.prompt)?,
        display_text: params.prompt,
        mode_id: params.mode.filter(|mode| !mode.is_empty()),
        config_values,
        // `action` stays the default: launch a session.
        ..AutomationConfig::default()
    };
    let config = serde_json::to_value(&config)
        .map_err(|e| ExtError::internal(format!("could not encode the automation config: {e}")))?;
    let draft = AutomationDraft {
        name: params.name,
        enabled: params.enabled.unwrap_or(true),
        trigger_kind,
        cron,
        timezone,
        agent_type: agent.as_wire().into_owned(),
        agent_instance: None,
        root_folder_id: folder_id,
        isolation,
        branch,
        is_remote_branch: false,
        config,
    };
    let info = automation_create_core(&cx.deps.services.emitter, db, draft)
        .await
        .map_err(db_error)?;
    Ok(to_automation(info))
}

/// `automations/runNow`. Runs an automation now (`automation_run_now_core`, through the global engine; `unavailable` when no engine runs).
///
/// Returns once the run's agent started and its prompt was sent (seconds,
/// up to tens of seconds), not when its turn ends. Errors: `invalid_params`,
/// `not_found`, `unavailable` (this Codeg process does not run the automation
/// engine), `invalid_state` (its previous run is still going; this one is
/// recorded as skipped), `internal` (the run failed to start; the message
/// says why).
pub async fn run_now(
    cx: &MethodContext<'_>,
    params: RunAutomationParams,
) -> ExtResult<RunAutomationResult> {
    let id = parse_id(&params.id, "id")?;
    automation_get_core(&cx.deps.services.db, id)
        .await
        .map_err(db_error)?;
    // On its own task: the gateway drops this future on the request timeout,
    // on revocation and on `$/cancelRequest`, and an awaited launch dropped
    // half-way leaves its prompt unsent, its run row running and the
    // automation busy until the next reconcile (as `cli_run/automations.rs`).
    // Started through the revocation gate, so a cancelled call or a disabled
    // extension starts nothing (`tasks::spawn_engine_call`).
    let launch = super::tasks::spawn_engine_call(cx, "automations/runNow", async move {
        automation_run_now_core(id).await
    })?;
    let launched = launch.await;
    match launched {
        Ok(Ok(run_id)) => Ok(RunAutomationResult {
            run_id: run_id.to_string(),
        }),
        Ok(Err(err)) => Err(engine_error(err)),
        Err(join) => {
            tracing::warn!(
                target: "codeg_lib::extensions::gateway",
                "automations/runNow: the launch failed: {join}"
            );
            Err(ExtError::internal(format!(
                "the automation launch failed: {join}"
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

/// `invalid_params` unless `branch` reads as a git branch name (and not as
/// an option: no leading `-`).
fn check_branch_name(branch: &str) -> ExtResult<()> {
    let bad = branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        });
    if bad {
        return Err(ExtError::invalid_params(format!(
            "branch {branch:?} is not a branch name"
        )));
    }
    Ok(())
}

/// `invalid_params` unless the repository at `path` (folder `folder_id`)
/// has exactly the local branch `refs/heads/<branch>`, compared byte for byte
/// with the refs git lists (not a tag, not a short name git would resolve
/// some other way, not another case of the name on a case-insensitive
/// disk). A failing git query is `internal`.
async fn ensure_local_branch(path: &str, folder_id: i32, branch: &str) -> ExtResult<()> {
    match ensure_git_repo(path) {
        Ok(()) => {}
        Err(err)
            if matches!(
                err.code,
                AppErrorCode::NotAGitRepository | AppErrorCode::NotFound
            ) =>
        {
            return Err(ExtError::invalid_params(format!(
                "branch {branch:?} needs a git repository: folder {folder_id} is not one"
            )));
        }
        Err(err) => return Err(branch_query_failed(folder_id, &err.to_string())),
    }
    let output = crate::process::tokio_command("git")
        .args(["for-each-ref", "--format=%(refname)", "refs/heads/"])
        .current_dir(path)
        .output()
        .await
        .map_err(|err| branch_query_failed(folder_id, &err.to_string()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(branch_query_failed(folder_id, stderr.trim()));
    }
    // Raw bytes: a lossy decode could turn a ref's invalid byte into the
    // U+FFFD a request spells.
    let wanted = format!("refs/heads/{branch}");
    let found = output.stdout.split(|byte| *byte == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line == wanted.as_bytes()
    });
    if found {
        Ok(())
    } else {
        Err(ExtError::invalid_params(format!(
            "folder {folder_id} has no local branch {branch:?}"
        )))
    }
}

/// `internal` for a branch lookup git could not answer.
fn branch_query_failed(folder_id: i32, why: &str) -> ExtError {
    tracing::warn!(
        target: "codeg_lib::extensions::gateway",
        "automations/create: could not list the branches of folder {folder_id}: {why}"
    );
    ExtError::internal(format!(
        "could not list the branches of folder {folder_id}: {why}"
    ))
}

/// The text prompt as the one block the composer makes of plain text.
fn text_prompt_blocks(prompt: &str) -> ExtResult<Vec<serde_json::Value>> {
    let block = PromptInputBlock::Text {
        text: prompt.to_owned(),
    };
    let block = serde_json::to_value(&block)
        .map_err(|e| ExtError::internal(format!("could not encode the prompt: {e}")))?;
    Ok(vec![block])
}

/// A failure of the automation service (reads, `create`): `Validation` is
/// the draft's fault (cron, time zone, …).
fn db_error(err: DbError) -> ExtError {
    match err {
        DbError::NotFound(message) => ExtError::not_found(message),
        DbError::Validation(message) => ExtError::invalid_params(message),
        DbError::Conflict(message) => ExtError::conflict(message),
        other => {
            tracing::warn!(
                target: "codeg_lib::extensions::gateway",
                "automations: database error: {other}"
            );
            ExtError::internal(other.to_string())
        }
    }
}

/// A failure of `automation_run_now_core`: the engine's errors all arrive as
/// `DbError::Validation(message)`, so the message decides.
fn engine_error(err: DbError) -> ExtError {
    let message = match err {
        DbError::Validation(message) => message,
        other => return db_error(other),
    };
    if message == ENGINE_NOT_RUNNING {
        ExtError::unavailable("the automation engine does not run in this Codeg process")
    } else if message == PREVIOUS_RUN_ACTIVE {
        ExtError::invalid_state(message)
    } else if message.starts_with("not found:") {
        // Deleted after the existence check.
        ExtError::not_found(message)
    } else {
        tracing::warn!(
            target: "codeg_lib::extensions::gateway",
            "automations/runNow: the run did not start: {message}"
        );
        ExtError::internal(message)
    }
}

fn millis(at: DateTime<Utc>) -> i64 {
    at.timestamp_millis()
}

/// The last run's stored status on the wire; `None` (and a log line) for a
/// value this build does not know.
fn run_status(automation_id: i32, value: &str) -> Option<AutomationRunStatus> {
    let status = AutomationRunStatus::from_internal(value);
    if status.is_none() {
        tracing::warn!(
            target: "codeg_lib::extensions::gateway",
            automation_id,
            "automations: unknown last run status {value:?}; left out"
        );
    }
    status
}

/// `AutomationInfo` on the wire: ids as decimal strings, times in Unix
/// milliseconds, Codeg's trigger and isolation words as the API's.
fn to_automation(info: AutomationInfo) -> Automation {
    let trigger = match info.trigger_kind {
        TriggerKind::Schedule => AutomationTrigger::Schedule,
        TriggerKind::Manual => AutomationTrigger::Manual,
    };
    let isolation = match info.isolation {
        IsolationMode::WorktreePerRun => AutomationIsolation::Worktree,
        IsolationMode::SharedInRoot => AutomationIsolation::Shared,
    };
    let last_run_status = info
        .last_run_status
        .as_deref()
        .and_then(|value| run_status(info.id, value));
    Automation {
        id: info.id.to_string(),
        name: info.name,
        enabled: info.enabled,
        trigger,
        cron: info.cron,
        timezone: info.timezone,
        next_run_at: info.next_run_at.map(millis),
        agent: info.agent_type,
        folder_id: info.root_folder_id.map(|id| id.to_string()),
        isolation,
        branch: info.branch,
        last_run_at: info.last_run_at.map(millis),
        last_run_status,
        last_run_conversation_id: info.last_run_conversation_id.map(|id| id.to_string()),
        created_at: millis(info.created_at),
        updated_at: millis(info.updated_at),
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::api::automations::AutomationSchedule;
    use codeg_extension::{Capability, ExtErrorCode};

    use super::*;
    use crate::extensions::gateway::testkit::fixture;

    const CAPS: &[Capability] = &[Capability::AutomationsRead, Capability::AutomationsWrite];

    fn create_params(name: &str, folder_id: Option<String>) -> CreateAutomationParams {
        CreateAutomationParams {
            name: name.to_owned(),
            prompt: format!("Run: {name}"),
            agent: "codex".to_owned(),
            folder_id,
            schedule: None,
            isolation: None,
            branch: None,
            enabled: None,
            model: Some("gpt-5".to_owned()),
            mode: None,
        }
    }

    fn assert_code(err: &ExtError, code: ExtErrorCode) {
        assert!(err.is(code), "expected {code:?}, got {err:?}");
    }

    #[tokio::test]
    async fn methods_automations_list_and_create() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let conn = &fx.gateway.deps().services.db.conn;
        let folder_id = folder_service::add_folder(conn, "/work/nightly")
            .await
            .expect("add the folder")
            .id
            .to_string();

        // The defaults: by hand, a worktree per run, enabled.
        let manual = create(&cx, create_params("Triage", Some(folder_id.clone())))
            .await
            .expect("create a manual automation");
        assert_eq!(manual.name, "Triage");
        assert!(manual.enabled);
        assert_eq!(manual.trigger, AutomationTrigger::Manual);
        assert_eq!(manual.cron, None);
        assert_eq!(manual.next_run_at, None);
        assert!(!manual.timezone.is_empty());
        assert_eq!(manual.agent, "codex");
        assert_eq!(manual.folder_id.as_deref(), Some(folder_id.as_str()));
        assert_eq!(manual.isolation, AutomationIsolation::Worktree);
        assert_eq!(manual.last_run_at, None);
        assert_eq!(manual.last_run_status, None);
        assert!(manual.created_at > 0);

        let mut scheduled = create_params("Nightly", Some(folder_id.clone()));
        scheduled.schedule = Some(AutomationSchedule {
            cron: "0 9 * * 1-5".to_owned(),
            timezone: Some("UTC".to_owned()),
        });
        scheduled.isolation = Some(AutomationIsolation::Shared);
        let scheduled = create(&cx, scheduled)
            .await
            .expect("create a scheduled automation");
        assert_eq!(scheduled.trigger, AutomationTrigger::Schedule);
        assert_eq!(scheduled.cron.as_deref(), Some("0 9 * * 1-5"));
        assert_eq!(scheduled.timezone, "UTC");
        assert!(scheduled.next_run_at.is_some());
        assert_eq!(scheduled.isolation, AutomationIsolation::Shared);

        let listed = list(&cx, ListAutomationsParams {}).await.expect("list");
        assert!(listed.automations.iter().any(|a| a.id == manual.id));
        assert!(listed.automations.iter().any(|a| a.id == scheduled.id));
        let stored = listed.automations.len();

        // Refused drafts.
        let mut unknown_agent = create_params("Bad agent", None);
        unknown_agent.agent = "no_such_agent".to_owned();
        let err = create(&cx, unknown_agent).await.expect_err("unknown agent");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let mut bad_cron = create_params("Bad cron", None);
        bad_cron.schedule = Some(AutomationSchedule {
            cron: "every morning".to_owned(),
            timezone: Some("UTC".to_owned()),
        });
        let err = create(&cx, bad_cron).await.expect_err("bad cron");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let mut bad_zone = create_params("Bad zone", None);
        bad_zone.schedule = Some(AutomationSchedule {
            cron: "0 9 * * *".to_owned(),
            timezone: Some("Mars/Olympus_Mons".to_owned()),
        });
        let err = create(&cx, bad_zone).await.expect_err("bad time zone");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let err = create(&cx, create_params("  ", None))
            .await
            .expect_err("empty name");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let err = create(&cx, create_params("No folder", Some("987654".to_owned())))
            .await
            .expect_err("unknown folder");
        assert_code(&err, ExtErrorCode::NotFound);
        let err = create(&cx, create_params("Bad folder", Some("x".to_owned())))
            .await
            .expect_err("non-decimal folder id");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let mut dashed = create_params("Dashed branch", Some(folder_id.clone()));
        dashed.branch = Some("--orphan=x".to_owned());
        let err = create(&cx, dashed)
            .await
            .expect_err("an option as the branch");
        assert_code(&err, ExtErrorCode::InvalidParams);
        let mut missing = create_params("Missing branch", Some(folder_id.clone()));
        missing.branch = Some("feature/x".to_owned());
        let err = create(&cx, missing)
            .await
            .expect_err("a branch of a folder that is no repository");
        assert_code(&err, ExtErrorCode::InvalidParams);

        let listed = list(&cx, ListAutomationsParams {}).await.expect("list");
        assert_eq!(
            listed.automations.len(),
            stored,
            "nothing refused was stored"
        );
    }

    #[tokio::test]
    async fn methods_automations_run_now_without_engine_is_unavailable() {
        // Tests have no automation engine (`automation::engine()` is `None`);
        // the run itself is covered end to end.
        let fx = fixture().await;
        let activation = fx.activate("acme.board", CAPS);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let automation = create(&cx, create_params("Triage", None))
            .await
            .expect("create");

        let err = run_now(
            &cx,
            RunAutomationParams {
                id: automation.id.clone(),
            },
        )
        .await
        .expect_err("no engine");
        assert_code(&err, ExtErrorCode::Unavailable);

        let err = run_now(
            &cx,
            RunAutomationParams {
                id: "987654".to_owned(),
            },
        )
        .await
        .expect_err("unknown automation");
        assert_code(&err, ExtErrorCode::NotFound);
        let err = run_now(&cx, RunAutomationParams { id: "x".to_owned() })
            .await
            .expect_err("non-decimal id");
        assert_code(&err, ExtErrorCode::InvalidParams);

        // The engine's messages, as `automation_run_now_core` words them.
        assert_code(
            &engine_error(DbError::Validation(PREVIOUS_RUN_ACTIVE.to_owned())),
            ExtErrorCode::InvalidState,
        );
        assert_code(
            &engine_error(DbError::Validation(
                "automation has no target folder".to_owned(),
            )),
            ExtErrorCode::InternalError,
        );
    }
}
