//! The board's side of acceptance (7.5): which tasks an assistant accepts,
//! the holds on the board's auto-merge and on a delivery to a pull request
//! until the version there passed, and what a delivery records. Moved here
//! from `personal_agent::acceptance` for the crate layering (the board's
//! engine calls them; `personal_agent::acceptance` re-exports them). Every
//! database read and write here happens whether or not an assistant runs in
//! this process; only telling the running personal agent (its acceptance
//! card, the re-review reminder) goes through [`pa_hooks`].

use std::collections::HashSet;

use crate::db::entities::personal_agent_dispatch::{
    self as dispatch_entity, DispatchMode, DispatchState,
};
use crate::db::entities::personal_agent_verification::{self as round_entity, VerificationState};
use crate::db::entities::work_task;
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_verification_service as vsvc;
use crate::db::service::personal_agent_verification_service::RoundWrite;
use crate::db::AppDatabase;
use crate::models::personal_agent_prefs::{AccountView, Prefs};
use crate::personal_agent::read_check::OrFailed;
use crate::work_task::pa_hooks;

/// What the board's merge pump is told when a task waits for its
/// acceptance: a pause, not a failure — it writes no banner.
pub const MERGE_HOLD: &str = "waits for its acceptance to pass";

/// Whether a dispatch's work is accepted by its assistant: code work it
/// dispatched to the board, ready for review with changes to look at, the
/// owner's setting on. A report, a conversation's work, a forge item's task
/// are not.
pub fn wants_acceptance(
    d: &dispatch_entity::Model,
    task: &work_task::Model,
    prefs: &Prefs,
) -> bool {
    prefs.accepts()
        && d.mode == DispatchMode::Task
        && d.deliverable.as_deref() != Some("report")
        && d.state != DispatchState::HandedOver
        && task.personal_agent_dispatch_id == Some(d.id)
        // A forge task carries text strangers wrote; a round codeg itself
        // started on a watched pull request is the assistant's own work
        // (7.4), checked like any.
        && (task.source_kind.is_none() || d.pr_fix.is_some())
        && task.files_changed != Some(0)
}

/// Where a round stands, for the PR ladder (8.5) and the cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptView {
    /// Being checked, or waiting on its assistant's conclusion.
    Checking,
    /// The owner's call.
    Asked,
    /// Accepted for the version there now.
    Accepted,
    /// Wanted, not open: the worktree changed after its check or its
    /// acceptance, and nobody checks it again on their own.
    Changed,
}

/// One dispatch's view, from its latest round.
pub fn view_of(latest: Option<&round_entity::Model>, task: &work_task::Model) -> AcceptView {
    match latest {
        Some(r) if r.state == VerificationState::Accepted && r.run_seq == task.run_seq => {
            AcceptView::Accepted
        }
        Some(r) if r.state == VerificationState::Asked && r.run_seq == task.run_seq => {
            AcceptView::Asked
        }
        Some(r)
            if matches!(
                r.state,
                VerificationState::Void | VerificationState::Changed
            ) && r.run_seq == task.run_seq =>
        {
            AcceptView::Changed
        }
        _ => AcceptView::Checking,
    }
}

/// The account's settings, read without an engine (the board asks).
pub(crate) async fn account_of(db: &AppDatabase) -> AccountView {
    match svc::primary_bot(&db.conn).await.or_failed() {
        Some(p) => AccountView::from_settings(&p.settings),
        None => AccountView::default(),
    }
}

/// Of `tasks` (in review), those the board's auto-merge must leave alone
/// for now: their assistant accepts them, and the version there has not
/// passed (7.5).
pub async fn merge_holds(db: &AppDatabase, tasks: &[work_task::Model]) -> HashSet<i32> {
    let mut out = HashSet::new();
    let ours: Vec<&work_task::Model> = tasks
        .iter()
        .filter(|t| t.personal_agent_dispatch_id.is_some())
        .collect();
    if ours.is_empty() {
        return out;
    }
    let prefs = account_of(db).await.prefs;
    for t in ours {
        let Some(id) = t.personal_agent_dispatch_id else {
            continue;
        };
        let Ok(Some(d)) = svc::get_dispatch(&db.conn, id).await else {
            continue;
        };
        if !wants_acceptance(&d, t, &prefs) {
            continue;
        }
        let latest = vsvc::latest_of(&db.conn, &[d.id]).await.unwrap_or_default();
        if view_of(latest.get(&d.id), t) != AcceptView::Accepted {
            out.insert(t.id);
        }
    }
    out
}

/// The board's auto-merge is about to land `task` (under the folder's git
/// lock): only the version accepted lands. `Ok` lets it go on; the hold
/// reads as a pause to the pump (it contains [`MERGE_HOLD`]), not a failure.
/// A worktree that changed after its acceptance marks the round so — its
/// card offers to check it again.
pub async fn merge_gate(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: &str,
) -> Result<(), String> {
    let Some(id) = task.personal_agent_dispatch_id else {
        return Ok(());
    };
    let Ok(Some(d)) = svc::get_dispatch(&db.conn, id).await else {
        return Ok(());
    };
    if !wants_acceptance(&d, task, &account_of(db).await.prefs) {
        return Ok(());
    }
    let latest = vsvc::latest_of(&db.conn, &[d.id]).await.unwrap_or_default();
    let Some(round) = latest
        .get(&d.id)
        .filter(|r| r.state == VerificationState::Accepted && r.run_seq == task.run_seq)
    else {
        return Err(format!("this task {MERGE_HOLD}"));
    };
    // Accepted against the owner's words before they were added to.
    if round.bundle_version != d.bundle_version {
        stale_for_update(db, d.id).await;
        return Err(format!(
            "this task {MERGE_HOLD}: the requirement was updated after its acceptance"
        ));
    }
    let now = crate::work_task::git::worktree_fingerprint(wt_path)
        .await
        .map_err(|e| format!("this task {MERGE_HOLD}: its worktree could not be read ({e})"))?;
    if now != round.fingerprint {
        changed_after(db, round).await;
        return Err(format!(
            "this task {MERGE_HOLD}: its worktree changed after it was accepted"
        ));
    }
    let _ = vsvc::write_round(
        &db.conn,
        round.id,
        RoundWrite {
            version_guaranteed: Some(Some(true)),
            ..Default::default()
        },
    )
    .await;
    Ok(())
}

/// A delivery to a pull request is about to push `task`: when its version
/// was accepted, only that version goes — and the round it passed in is
/// returned, for the head the push records. Without an accepted round, the
/// owner's delivery is theirs.
pub async fn delivery_gate(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: &str,
) -> Result<Option<i32>, String> {
    let Some(id) = task.personal_agent_dispatch_id else {
        return Ok(None);
    };
    let latest = vsvc::latest_of(&db.conn, &[id]).await.unwrap_or_default();
    let Some(round) = latest
        .get(&id)
        .filter(|r| r.state == VerificationState::Accepted && r.run_seq == task.run_seq)
    else {
        return Ok(None);
    };
    let current = svc::get_dispatch(&db.conn, id)
        .await
        .ok()
        .flatten()
        .and_then(|d| d.bundle_version);
    if current.is_some() && round.bundle_version != current {
        stale_for_update(db, id).await;
        return Err(
            "the requirement was updated after its acceptance — let it be checked again, then \
             deliver"
                .to_string(),
        );
    }
    let now = crate::work_task::git::worktree_fingerprint(wt_path)
        .await
        .map_err(|e| {
            format!("could not read the task worktree to compare it with what was accepted: {e}")
        })?;
    if now != round.fingerprint {
        changed_after(db, round).await;
        return Err(
            "the task worktree changed after its acceptance — have it checked again (its \
             acceptance card), then deliver"
                .to_string(),
        );
    }
    Ok(Some(round.id))
}

/// The accepted version was pushed: `head` is what the pull request carries.
pub async fn delivered(db: &AppDatabase, round_id: i32, head: &str) {
    let _ = vsvc::write_round(
        &db.conn,
        round_id,
        RoundWrite {
            delivered_head: Some(Some(head.to_string())),
            ..Default::default()
        },
    )
    .await;
    if let Some(hooks) = pa_hooks::hooks() {
        if let Ok(Some(r)) = vsvc::get(&db.conn, round_id).await {
            hooks.refresh_acceptance_card(&r).await;
        }
    }
}

/// The owner's words were added to after a round was opened or accepted:
/// it is stale, and its card says so.
pub(crate) async fn stale_for_update(db: &AppDatabase, dispatch_id: i32) {
    let staled =
        crate::db::service::personal_agent_handoff_service::stale_for_update(&db.conn, dispatch_id)
            .await
            .unwrap_or_default();
    tracing::info!(
        target: "codeg_lib::personal_agent::acceptance",
        "pa.handoff: dispatch d{dispatch_id}: {} round(s) stale, the requirement was updated",
        staled.len()
    );
    if let Some(hooks) = pa_hooks::hooks() {
        for r in &staled {
            hooks.refresh_acceptance_card(r).await;
        }
    }
}

/// What was accepted is not what is there: the round says so, and its card
/// offers to check it again.
async fn changed_after(db: &AppDatabase, round: &round_entity::Model) {
    let moved = vsvc::move_round(
        &db.conn,
        round.id,
        &[VerificationState::Accepted],
        VerificationState::Changed,
        None,
        RoundWrite::default(),
    )
    .await
    .ok()
    .flatten();
    if let (Some(r), Some(hooks)) = (moved, pa_hooks::hooks()) {
        hooks.round_changed(&r).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::personal_agent_service::{Lineage, NewDispatch};
    use crate::db::service::personal_agent_verification_service::NewRound;
    use crate::db::test_helpers::fresh_in_memory_db;

    /// A round of a task dispatch of its own, in `state`.
    async fn round_in(db: &AppDatabase, state: VerificationState) -> round_entity::Model {
        let d = svc::create_dispatch(
            &db.conn,
            NewDispatch {
                bot_id: 1,
                mode: DispatchMode::Task,
                work_snapshot_json: "{}".into(),
                folder_id: None,
                deliverable: None,
                title: "t".into(),
                prompt: "p".into(),
                origin_batch_id: None,
                on_done: None,
                lineage: Lineage::default(),
                notes: None,
                sources: Vec::new(),
                pr_fix: None,
                is_check: false,
            },
        )
        .await
        .expect("dispatch");
        vsvc::create(
            &db.conn,
            NewRound {
                bot_id: Some(1),
                dispatch_id: d.id,
                round: 1,
                run_seq: 1,
                fingerprint: "f".into(),
                state,
                unchecked: false,
                bundle_version: Some(1),
            },
        )
        .await
        .expect("round")
    }

    /// With no personal agent running in this process (no hooks installed),
    /// the rounds are written all the same: the head a delivery pushed, an
    /// accepted round whose worktree changed, a round gone stale.
    #[tokio::test]
    async fn with_no_personal_agent_the_rounds_are_written_all_the_same() {
        assert!(pa_hooks::hooks().is_none(), "no test installs the process's hooks");
        let db = fresh_in_memory_db().await;
        let r = round_in(&db, VerificationState::Accepted).await;
        delivered(&db, r.id, "abc123").await;
        let r = vsvc::get(&db.conn, r.id).await.unwrap().unwrap();
        assert_eq!(r.delivered_head.as_deref(), Some("abc123"));
        changed_after(&db, &r).await;
        let r = vsvc::get(&db.conn, r.id).await.unwrap().unwrap();
        assert_eq!(r.state, VerificationState::Changed);
        let s = round_in(&db, VerificationState::Accepted).await;
        stale_for_update(&db, s.dispatch_id).await;
        let s = vsvc::get(&db.conn, s.id).await.unwrap().unwrap();
        assert_eq!(s.state, VerificationState::Stale);
    }
}
