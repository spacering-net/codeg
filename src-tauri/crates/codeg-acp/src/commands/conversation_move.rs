//! Moving a conversation to another instance (tasks B5, E1).
//!
//! The conversation menu's "Move to account…": the facts and plan for a
//! target, then the move itself (`moves::continue_under`). The usage-limit
//! card's "Continue on …" moves it too and goes on with the turn that failed
//! ([`LimitRelay::continue_failed_turn`]). When an account can't read the
//! history it was moved to, "Start a new session here" gives it a new session
//! (`moves::start_fresh`). Errors are the contract's [`MoveError`], as is.
//!
//! "Stay on this account" (the usage-limit card, the move dialog) keeps a
//! usage limit from moving the conversation; moving it by hand undoes it.

use std::sync::Arc;

use codeg_protocol::agent::{
    AgentInstanceId, MoveError, MoveOutcome, SwitchAction, SwitchInstanceRequest,
};
use sea_orm::DatabaseConnection;

use crate::app_error::AppCommandError;
use crate::db::error::DbError;
use crate::db::AppDatabase;
use crate::driver::TurnRef;
use crate::limit_relay::{self, LimitRelay};
use crate::moves::{self, MoveFactsAndPlan, MoveOpts, MoveRuntime};

/// The facts of moving `conversation_id` to `instance`, and the plan they
/// give (an ineligible conversation answers `Refuse { Ineligible }`).
#[codeg_macros::boxed_async]
pub async fn conversation_move_facts_core(
    db: &AppDatabase,
    conversation_id: i32,
    instance: AgentInstanceId,
) -> Result<MoveFactsAndPlan, MoveError> {
    let runtime = moves::move_runtime()?;
    move_facts_with(&db.conn, &*runtime, conversation_id, &instance).await
}

async fn move_facts_with(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    instance: &AgentInstanceId,
) -> Result<MoveFactsAndPlan, MoveError> {
    moves::move_facts_and_plan(conn, runtime, conversation_id, instance).await
}

/// Move the conversation (`SwitchAction::Move`), move it and continue the
/// turn a usage limit ended (`ContinueFailedTurn`), or start a new session on
/// the account it is on (`StartFresh`). The last two are single-use: `Stale`
/// once that attempt isn't the conversation's last turn any more.
#[codeg_macros::boxed_async]
pub async fn conversation_switch_instance_core(
    db: &AppDatabase,
    req: SwitchInstanceRequest,
) -> Result<MoveOutcome, MoveError> {
    switch_with(
        &db.conn,
        moves::move_runtime(),
        limit_relay::limit_relay(),
        req,
    )
    .await
}

/// `runtime` and `relay` as installed; only the one the action needs has to be
/// there.
async fn switch_with(
    conn: &DatabaseConnection,
    runtime: Result<Arc<dyn MoveRuntime>, MoveError>,
    relay: Result<Arc<LimitRelay>, MoveError>,
    req: SwitchInstanceRequest,
) -> Result<MoveOutcome, MoveError> {
    match req.action {
        SwitchAction::Move {
            stop_background_work,
        } => {
            let runtime = runtime?;
            moves::continue_under(
                conn,
                &*runtime,
                req.conversation_id,
                &req.instance_id,
                MoveOpts::manual(stop_background_work),
            )
            .await
        }
        SwitchAction::ContinueFailedTurn { turn_id, attempt } => {
            let turn = TurnRef { turn_id, attempt };
            relay?
                .continue_failed_turn(req.conversation_id, &req.instance_id, &turn)
                .await
        }
        SwitchAction::StartFresh { turn_id, attempt } => {
            let runtime = runtime?;
            moves::start_fresh(
                conn,
                &*runtime,
                req.conversation_id,
                &req.instance_id,
                TurnRef { turn_id, attempt },
            )
            .await
        }
    }
}

fn command_error(error: DbError) -> AppCommandError {
    match error {
        DbError::NotFound(what) => AppCommandError::not_found(format!("there is no {what}")),
        other => AppCommandError::db(other),
    }
}

/// Whether the conversation is set to stay on its account.
#[codeg_macros::boxed_async]
pub async fn conversation_stays_on_account_core(
    db: &AppDatabase,
    conversation_id: i32,
) -> Result<bool, AppCommandError> {
    moves::stays_on_account(&db.conn, conversation_id)
        .await
        .map_err(command_error)
}

/// "Stay on this account" (`stay`), and its undoing.
#[codeg_macros::boxed_async]
pub async fn conversation_set_stay_on_account_core(
    db: &AppDatabase,
    conversation_id: i32,
    stay: bool,
) -> Result<(), AppCommandError> {
    moves::set_stays_on_account(&db.conn, conversation_id, stay)
        .await
        .map_err(command_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_move_facts(
    conversation_id: i32,
    instance: AgentInstanceId,
    db: tauri::State<'_, AppDatabase>,
) -> Result<MoveFactsAndPlan, MoveError> {
    conversation_move_facts_core(&db, conversation_id, instance).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_switch_instance(
    req: SwitchInstanceRequest,
    db: tauri::State<'_, AppDatabase>,
) -> Result<MoveOutcome, MoveError> {
    conversation_switch_instance_core(&db, req).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_stays_on_account(
    conversation_id: i32,
    db: tauri::State<'_, AppDatabase>,
) -> Result<bool, AppCommandError> {
    conversation_stays_on_account_core(&db, conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_set_stay_on_account(
    conversation_id: i32,
    stay: bool,
    db: tauri::State<'_, AppDatabase>,
) -> Result<(), AppCommandError> {
    conversation_set_stay_on_account_core(&db, conversation_id, stay).await
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use codeg_protocol::agent::{MoveMethod, MovePlan, RefuseReason, TurnId};
    use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};

    use super::*;
    use crate::app_error::AppErrorCode;
    use crate::db::entities::conversation;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::limit_relay::testing::{default_instance, instance, Play, Stage};
    use crate::models::agent::AgentType;
    use crate::moves::{FakeMoveRuntime, InstanceView};

    /// `instance` ready, its config dir `dir`.
    fn view(instance: &AgentInstanceId, dir: &Path) -> InstanceView {
        InstanceView {
            launch: codeg_protocol::agent::ResolvedLaunch {
                instance: instance.clone(),
                program: std::path::PathBuf::from("claude"),
                args: Vec::new(),
                env_set: Default::default(),
                env_remove: Vec::new(),
                home: [("CLAUDE_CONFIG_DIR".to_owned(), dir.to_path_buf())]
                    .into_iter()
                    .collect(),
                credential_binding: codeg_protocol::agent::CredentialBinding::from(
                    "test".to_owned(),
                ),
                provider_binding: None,
            },
            ready: true,
            cli_version: None,
            provider: None,
        }
    }

    /// A conversation with no native session yet, a default instance and a
    /// `work` one sharing its config dir.
    async fn setup() -> (
        tempfile::TempDir,
        AppDatabase,
        FakeMoveRuntime,
        i32,
        AgentInstanceId,
    ) {
        let root = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &root.path().to_string_lossy()).await;
        let conv = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let target = AgentInstanceId::new(AgentType::ClaudeCode, "work").unwrap();
        let default = AgentInstanceId::default_for(AgentType::ClaudeCode);
        let runtime = FakeMoveRuntime::new()
            .with_view(default.clone(), view(&default, root.path()))
            .with_view(target.clone(), view(&target, root.path()));
        (root, db, runtime, conv, target)
    }

    #[tokio::test]
    async fn facts_come_with_the_plan() {
        let (_root, db, runtime, conv, target) = setup().await;
        let answer = move_facts_with(&db.conn, &runtime, conv, &target)
            .await
            .unwrap();
        assert!(answer.facts.same_history_group);
        assert!(answer.facts.target_ready);
        assert_eq!(answer.plan, MovePlan::ResumeInGroup);

        let json = serde_json::to_value(&answer).unwrap();
        assert_eq!(json["plan"]["type"], "resume_in_group");
        assert_eq!(json["facts"]["same_history_group"], true);
    }

    #[tokio::test]
    async fn an_ineligible_conversation_is_refused_in_the_plan() {
        let (_root, db, runtime, conv, target) = setup().await;
        runtime.set(|state| state.live.turn_requests = 1);
        let answer = move_facts_with(&db.conn, &runtime, conv, &target)
            .await
            .unwrap();
        assert_eq!(
            answer.plan,
            MovePlan::Refuse {
                reason: RefuseReason::Ineligible {
                    reason: codeg_protocol::agent::Ineligible::PendingRequests
                }
            }
        );
    }

    #[tokio::test]
    async fn a_move_request_moves() {
        let (_root, db, runtime, conv, target) = setup().await;
        let req: SwitchInstanceRequest = serde_json::from_value(serde_json::json!({
            "conversation_id": conv,
            "instance_id": target.to_string(),
            "action": {"type": "move"}
        }))
        .unwrap();
        let outcome = switch_with(&db.conn, Ok(Arc::new(runtime)), Err(not_installed()), req)
            .await
            .unwrap();
        assert_eq!(outcome.method, MoveMethod::ResumeInGroup);
        assert!(!outcome.pending);
    }

    fn not_installed() -> MoveError {
        MoveError::Failed {
            message: "not installed".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_failed_turn_is_continued_by_the_relay() {
        let stage = Stage::new(&["work"]).await;
        stage.switch_automatically(false).await;
        let live = stage.open().await;
        live.plays(&default_instance(), [Play::Limit]);
        let turn = stage.send(&live, "fix it").await;
        live.settled(1).await;
        let request = |turn_id: TurnId| SwitchInstanceRequest {
            conversation_id: live.conversation_id,
            instance_id: instance("work"),
            action: SwitchAction::ContinueFailedTurn {
                turn_id,
                attempt: 1,
            },
        };
        let switch = |req| {
            switch_with(
                &stage.db.conn,
                Err(not_installed()),
                Ok(Arc::clone(&stage.relay)),
                req,
            )
        };
        assert_eq!(
            switch(request(TurnId::new("another"))).await,
            Err(MoveError::Stale)
        );
        let outcome = switch(request(turn.turn_id)).await.unwrap();
        assert_eq!(outcome.method, MoveMethod::ResumeInGroup);
        live.settled(2).await;
        assert_eq!(live.completed()[1], (2, None));
    }

    #[tokio::test]
    async fn a_new_session_starts_on_the_account_it_is_on() {
        let (_root, db, runtime, conv, target) = setup().await;
        let mut row = conversation::Entity::find_by_id(conv)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into_active_model();
        row.external_id = Set(Some("native-1".to_owned()));
        row.update(&db.conn).await.unwrap();
        let failed = TurnRef {
            turn_id: TurnId::new("t1"),
            attempt: 1,
        };
        runtime.set(|state| {
            state.live.connected = true;
            state.live.latest_turn = Some(failed.clone());
        });
        let runtime: Arc<dyn MoveRuntime> = Arc::new(runtime);
        let start = |instance_id: AgentInstanceId, turn_id: &str| {
            let req = SwitchInstanceRequest {
                conversation_id: conv,
                instance_id,
                action: SwitchAction::StartFresh {
                    turn_id: TurnId::new(turn_id),
                    attempt: 1,
                },
            };
            switch_with(&db.conn, Ok(Arc::clone(&runtime)), Err(not_installed()), req)
        };
        let here = default_instance();
        // It is on another account, or another turn came since.
        assert_eq!(start(target, "t1").await, Err(MoveError::Stale));
        assert_eq!(start(here.clone(), "t0").await, Err(MoveError::Stale));

        let outcome = start(here, "t1").await.unwrap();
        assert_eq!(outcome.method, MoveMethod::FreshWithHandoff);
        assert!(outcome.pending, "the next message starts it");
    }

    #[tokio::test]
    async fn staying_on_the_account_is_set_undone_and_read_back() {
        let (_root, db, runtime, conv, target) = setup().await;
        let stays = || conversation_stays_on_account_core(&db, conv);
        assert!(!stays().await.unwrap());
        conversation_set_stay_on_account_core(&db, conv, true)
            .await
            .unwrap();
        assert!(stays().await.unwrap());
        conversation_set_stay_on_account_core(&db, conv, false)
            .await
            .unwrap();
        assert!(!stays().await.unwrap());

        // It is no bar to moving it by hand, which undoes it.
        conversation_set_stay_on_account_core(&db, conv, true)
            .await
            .unwrap();
        let req = SwitchInstanceRequest {
            conversation_id: conv,
            instance_id: target,
            action: SwitchAction::Move {
                stop_background_work: false,
            },
        };
        switch_with(&db.conn, Ok(Arc::new(runtime)), Err(not_installed()), req)
            .await
            .unwrap();
        assert!(!stays().await.unwrap());

        for error in [
            conversation_stays_on_account_core(&db, 9999)
                .await
                .unwrap_err(),
            conversation_set_stay_on_account_core(&db, 9999, true)
                .await
                .unwrap_err(),
        ] {
            assert!(matches!(error.code, AppErrorCode::NotFound));
        }
    }

    #[test]
    fn errors_serialize_as_the_contract_says() {
        assert_eq!(
            serde_json::to_value(MoveError::Stale).unwrap(),
            serde_json::json!({"type": "stale"})
        );
    }
}
