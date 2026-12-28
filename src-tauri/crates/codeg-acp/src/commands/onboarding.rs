//! New-user onboarding state. (task B13)
//!
//! The state and the trigger rule live in
//! `db::service::onboarding_service`; these commands read and move it. The
//! backend only answers: whether a window opens the wizard (`/mobile` never
//! does) is the UI's decision.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use codeg_protocol::agent::{OnboardingState, OnboardingStep, ReadinessSnapshot};

use crate::app_error::AppCommandError;
use crate::db::service::onboarding_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;

/// Where [`onboarding_should_offer_guide_core`] reads readiness from: the
/// readiness service, which installs itself at startup with
/// [`set_readiness_source`].
#[async_trait]
pub trait ReadinessSource: Send + Sync {
    /// The snapshot of every agent instance, enabled and disabled.
    async fn snapshots(&self) -> Vec<ReadinessSnapshot>;
}

static READINESS_SOURCE: OnceLock<Arc<dyn ReadinessSource>> = OnceLock::new();

/// Install the readiness source. The first call wins (one per process).
pub fn set_readiness_source(source: Arc<dyn ReadinessSource>) {
    let _ = READINESS_SOURCE.set(source);
}

fn readiness_source() -> Option<&'static dyn ReadinessSource> {
    READINESS_SOURCE.get().map(|source| source.as_ref())
}

/// Where onboarding stands. The first call on a new database decides whether
/// it shows at all (`onboarding_service::load_or_init`).
#[codeg_macros::boxed_async]
pub async fn onboarding_state_core(db: &AppDatabase) -> Result<OnboardingState, AppCommandError> {
    onboarding_service::load_or_init(&db.conn)
        .await
        .map(|record| record.state)
        .map_err(AppCommandError::from)
}

/// Save the section the user is at, to resume there.
#[codeg_macros::boxed_async]
pub async fn onboarding_set_step_core(
    db: &AppDatabase,
    step: OnboardingStep,
) -> Result<OnboardingState, AppCommandError> {
    onboarding_service::set_step(&db.conn, step)
        .await
        .map_err(AppCommandError::from)
}

/// Finish onboarding (also "Start without an agent").
#[codeg_macros::boxed_async]
pub async fn onboarding_finish_core(db: &AppDatabase) -> Result<OnboardingState, AppCommandError> {
    onboarding_service::finish(&db.conn)
        .await
        .map_err(AppCommandError::from)
}

/// Whether the new-conversation area may offer the agent guide: no agent is
/// ready (`onboarding_service::should_offer_guide`). Never reopens the
/// wizard. `false` while no readiness source is installed: with nothing
/// known, the guide isn't offered.
#[codeg_macros::boxed_async]
pub async fn onboarding_should_offer_guide_core() -> bool {
    offer_guide_from(readiness_source()).await
}

async fn offer_guide_from(source: Option<&dyn ReadinessSource>) -> bool {
    match source {
        Some(source) => onboarding_service::should_offer_guide(&source.snapshots().await),
        None => false,
    }
}

/// The agents an install from before onboarding was using; empty on a new one
/// (`onboarding_service::upgraded_agents`).
#[codeg_macros::boxed_async]
pub async fn onboarding_upgraded_agents_core(
    db: &AppDatabase,
) -> Result<Vec<AgentType>, AppCommandError> {
    onboarding_service::upgraded_agents(&db.conn)
        .await
        .map_err(AppCommandError::from)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn onboarding_state(
    db: tauri::State<'_, AppDatabase>,
) -> Result<OnboardingState, AppCommandError> {
    onboarding_state_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn onboarding_set_step(
    step: OnboardingStep,
    db: tauri::State<'_, AppDatabase>,
) -> Result<OnboardingState, AppCommandError> {
    onboarding_set_step_core(&db, step).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn onboarding_finish(
    db: tauri::State<'_, AppDatabase>,
) -> Result<OnboardingState, AppCommandError> {
    onboarding_finish_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn onboarding_should_offer_guide() -> Result<bool, AppCommandError> {
    Ok(onboarding_should_offer_guide_core().await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn onboarding_upgraded_agents(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<AgentType>, AppCommandError> {
    onboarding_upgraded_agents_core(&db).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
    use codeg_protocol::agent::{AgentInstanceId, AuthState, BlockReason, InstallState, LaunchState};

    struct Fixed(Vec<ReadinessSnapshot>);

    #[async_trait]
    impl ReadinessSource for Fixed {
        async fn snapshots(&self) -> Vec<ReadinessSnapshot> {
            self.0.clone()
        }
    }

    fn snapshot(kind: AgentType, launch: LaunchState) -> ReadinessSnapshot {
        ReadinessSnapshot {
            instance: AgentInstanceId::default_for(kind),
            launch,
            auth: AuthState::Unknown,
            install: InstallState::Idle,
            advisories: Vec::new(),
            fix: None,
            source: None,
            source_chosen: false,
            version: None,
            min_version: None,
            min_app_version: None,
            tested_version: None,
            update_command: None,
            missing_runtime: None,
        }
    }

    #[tokio::test]
    async fn a_new_database_walks_through_onboarding() {
        let db = fresh_in_memory_db().await;
        let state = onboarding_state_core(&db).await.unwrap();
        assert_eq!(
            state,
            OnboardingState {
                done: false,
                step: OnboardingStep::Welcome,
            }
        );

        let state = onboarding_set_step_core(&db, OnboardingStep::History)
            .await
            .unwrap();
        assert_eq!(state.step, OnboardingStep::History);
        assert!(!state.done);
        assert_eq!(onboarding_state_core(&db).await.unwrap(), state);

        let state = onboarding_finish_core(&db).await.unwrap();
        assert_eq!(
            state,
            OnboardingState {
                done: true,
                step: OnboardingStep::Done,
            }
        );
        assert_eq!(onboarding_state_core(&db).await.unwrap(), state);
    }

    #[tokio::test]
    async fn an_existing_database_never_shows_onboarding() {
        let db = fresh_in_memory_db().await;
        seed_folder(&db, "/onboarding-test/existing").await;
        let state = onboarding_state_core(&db).await.unwrap();
        assert!(state.done);
        assert_eq!(state.step, OnboardingStep::Done);
    }

    #[tokio::test]
    async fn the_guide_is_offered_only_when_no_agent_is_ready() {
        // Nothing known: not offered.
        assert!(!offer_guide_from(None).await);

        let none_ready = Fixed(vec![
            snapshot(
                AgentType::ClaudeCode,
                LaunchState::Blocked {
                    reason: BlockReason::NeedsSignIn,
                },
            ),
            snapshot(
                AgentType::Codex,
                LaunchState::Blocked {
                    reason: BlockReason::Disabled,
                },
            ),
        ]);
        assert!(offer_guide_from(Some(&none_ready)).await);

        let one_ready = Fixed(vec![
            snapshot(
                AgentType::Codex,
                LaunchState::Blocked {
                    reason: BlockReason::NotInstalled,
                },
            ),
            snapshot(AgentType::ClaudeCode, LaunchState::Ready),
        ]);
        assert!(!offer_guide_from(Some(&one_ready)).await);
    }
}
