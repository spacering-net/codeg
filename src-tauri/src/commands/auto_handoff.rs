//! Commands and settings persistence for automatic in-place hand-off on
//! terminal usage-limit or account-access failures.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};

use crate::acp::{
    auto_handoff::{
        assess_quota_payload, classify_trigger, global_tracker, rank_candidates,
        AutoHandoffSettings, AutoHandoffTracker, AutoHandoffTrigger, CandidateInput,
        QuotaAssessment, SeatKey, AUTO_HANDOFF_SETTINGS_KEY, TARGET_FAILURE_COOLDOWN_SECS,
    },
    manager::ConnectionManager,
};
use crate::app_error::AppCommandError;
use crate::commands::{
    handoff::{handoff_core, handoff_plan_core, HandoffRequest, HandoffResult},
    subscription_quota::{self, QuotaRequest},
};
use crate::db::{
    entities::conversation,
    service::{
        agent_account_service, agent_setting_service, app_metadata_service, conversation_service,
    },
    AppDatabase,
};
use crate::models::AgentType;
use crate::web::event_bridge::{emit_event, EventEmitter, AUTO_HANDOFF_SETTINGS_CHANGED_EVENT};

const QUOTA_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_CANDIDATE_ATTEMPTS: usize = 3;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoHandoffAgentPrefs {
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub config_values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoHandoffRequest {
    pub conversation_id: i32,
    pub source_agent_type: AgentType,
    #[serde(default)]
    pub source_account_id: Option<String>,
    pub source_external_id: String,
    #[serde(default)]
    pub failure_category: Option<String>,
    #[serde(default)]
    pub failure_severity: Option<String>,
    #[serde(default)]
    pub failure_message: String,
    #[serde(default)]
    pub preferred_mode_id: Option<String>,
    #[serde(default)]
    pub preferred_config_values: BTreeMap<String, String>,
    #[serde(default)]
    pub fallback_prefs: HashMap<AgentType, AutoHandoffAgentPrefs>,
    #[serde(default)]
    pub resume_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AutoHandoffOutcome {
    HandedOff {
        result: HandoffResult,
        trigger: AutoHandoffTrigger,
        #[serde(rename = "targetLabel")]
        target_label: String,
        #[serde(rename = "sameFamily")]
        same_family: bool,
    },
    Exhausted {
        #[serde(rename = "nextResetAt")]
        next_reset_at: Option<i64>,
        reason: String,
    },
    Skipped {
        reason: String,
    },
}

pub async fn get_auto_handoff_settings_core(
    db: &AppDatabase,
) -> Result<AutoHandoffSettings, AppCommandError> {
    let raw = app_metadata_service::get_value(&db.conn, AUTO_HANDOFF_SETTINGS_KEY).await?;
    let parsed = raw
        .as_deref()
        .and_then(|json| serde_json::from_str::<AutoHandoffSettings>(json).ok())
        .unwrap_or_default()
        .sanitize();
    Ok(parsed)
}

pub async fn set_auto_handoff_settings_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    settings: AutoHandoffSettings,
) -> Result<AutoHandoffSettings, AppCommandError> {
    let sanitized = settings.sanitize();
    let json = serde_json::to_string(&sanitized)
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    app_metadata_service::upsert_value(&db.conn, AUTO_HANDOFF_SETTINGS_KEY, &json).await?;
    emit_event(emitter, AUTO_HANDOFF_SETTINGS_CHANGED_EVENT, &sanitized);
    Ok(sanitized)
}

fn supports_official_quota(agent: AgentType) -> bool {
    matches!(
        agent,
        AgentType::ClaudeCode
            | AgentType::Codex
            | AgentType::Grok
            | AgentType::Cursor
            | AgentType::OpenCode
            | AgentType::Custom(_)
    )
}

async fn probe_quota(db: &AppDatabase, data_dir: &Path, seat: &SeatKey) -> Option<QuotaAssessment> {
    if !supports_official_quota(seat.agent_type) {
        return None;
    }
    let read = tokio::time::timeout(
        QUOTA_PROBE_TIMEOUT,
        subscription_quota::read_core(
            db,
            data_dir,
            QuotaRequest {
                agent_type: seat.agent_type,
                agent_account_id: seat.account_id.clone(),
                conversation_id: None,
            },
        ),
    )
    .await
    .ok()?
    .ok()?;
    let payload = read.payload?;
    Some(assess_quota_payload(&read.account.family, &payload))
}

async fn collect_candidate_seats(
    db: &AppDatabase,
    source_agent: AgentType,
    source_account_id: Option<&str>,
    settings: &AutoHandoffSettings,
) -> Result<Vec<(SeatKey, String, bool, usize)>, AppCommandError> {
    let mut seats = Vec::new();

    // Priority 1: other accounts within the same agent family.
    if source_account_id.is_some() {
        seats.push((
            SeatKey {
                agent_type: source_agent,
                account_id: None,
            },
            source_agent.to_string(),
            true,
            0,
        ));
    }
    for account in agent_account_service::list(&db.conn, source_agent).await? {
        if Some(account.id.as_str()) == source_account_id {
            continue;
        }
        seats.push((
            SeatKey {
                agent_type: source_agent,
                account_id: Some(account.id),
            },
            format!("{source_agent} ({})", account.name),
            true,
            0,
        ));
    }

    // Priority 2: enabled cross-agent fallbacks in user-configured order.
    let agent_settings = agent_setting_service::list_map_by_agent_type(&db.conn).await?;
    for (idx, &fallback_agent) in settings.fallback_agents.iter().enumerate() {
        if fallback_agent == source_agent || fallback_agent == AgentType::OpenClaw {
            continue;
        }
        if agent_settings
            .get(&fallback_agent)
            .is_some_and(|row| !row.enabled)
        {
            continue;
        }
        let order = idx + 1;
        seats.push((
            SeatKey {
                agent_type: fallback_agent,
                account_id: None,
            },
            fallback_agent.to_string(),
            false,
            order,
        ));
        for account in agent_account_service::list(&db.conn, fallback_agent).await? {
            seats.push((
                SeatKey {
                    agent_type: fallback_agent,
                    account_id: Some(account.id),
                },
                format!("{fallback_agent} ({})", account.name),
                false,
                order,
            ));
        }
    }

    Ok(seats)
}

fn fold_earliest(current: Option<i64>, candidate: Option<i64>) -> Option<i64> {
    match (current, candidate) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub async fn auto_handoff_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    emitter: &EventEmitter,
    data_dir: &Path,
    owner: String,
    request: AutoHandoffRequest,
) -> Result<AutoHandoffOutcome, AppCommandError> {
    auto_handoff_with_tracker(
        db,
        manager,
        emitter,
        data_dir,
        owner,
        request,
        global_tracker(),
    )
    .await
}

async fn auto_handoff_with_tracker(
    db: &AppDatabase,
    manager: &ConnectionManager,
    emitter: &EventEmitter,
    data_dir: &Path,
    owner: String,
    request: AutoHandoffRequest,
    tracker: &AutoHandoffTracker,
) -> Result<AutoHandoffOutcome, AppCommandError> {
    let settings = get_auto_handoff_settings_core(db).await?;
    if !settings.enabled {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "disabled".into(),
        });
    }

    let Some(trigger) = classify_trigger(
        request.failure_category.as_deref(),
        request.failure_severity.as_deref(),
        &request.failure_message,
    ) else {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "non_limit_failure".into(),
        });
    };

    let now = Utc::now().timestamp();
    if !tracker.can_handoff(
        request.conversation_id,
        now,
        settings.max_consecutive_handoffs,
    ) {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "handoff_limit_reached".into(),
        });
    }

    let summary = conversation_service::get_by_id(&db.conn, request.conversation_id).await?;
    if summary.kind == conversation::ConversationKind::Personal {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "personal_conversation".into(),
        });
    }
    if summary.parent_id.is_some() {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "child_session".into(),
        });
    }
    if summary.agent_type != request.source_agent_type
        || summary.agent_account_id != request.source_account_id
        || summary.external_id.as_deref() != Some(request.source_external_id.as_str())
    {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "conversation_changed".into(),
        });
    }

    let has_active_delegations = conversation::Entity::find()
        .filter(conversation::Column::ParentId.eq(request.conversation_id))
        .filter(conversation::Column::Status.eq(conversation::ConversationStatus::InProgress))
        .one(&db.conn)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?
        .is_some();
    if has_active_delegations {
        return Ok(AutoHandoffOutcome::Skipped {
            reason: "delegations_in_progress".into(),
        });
    }

    // Put the failed source seat on cooldown using its official reset window when available.
    let source_seat = SeatKey {
        agent_type: request.source_agent_type,
        account_id: request.source_account_id.clone(),
    };
    let source_quota = probe_quota(db, data_dir, &source_seat).await;
    let source_until = tracker.mark_cooldown(
        source_seat,
        now,
        source_quota.as_ref().and_then(|q| q.resets_at),
    );
    let mut earliest_reset = Some(source_until);

    let raw_seats = collect_candidate_seats(
        db,
        request.source_agent_type,
        request.source_account_id.as_deref(),
        &settings,
    )
    .await?;

    let mut evaluated = Vec::new();
    for (seat, label, same_family, fallback_order) in raw_seats {
        if let Some(until) = tracker.cooldown_until(&seat, now) {
            earliest_reset = fold_earliest(earliest_reset, Some(until));
            continue;
        }
        let Ok(plan) = handoff_plan_core(
            db,
            data_dir,
            request.conversation_id,
            seat.agent_type,
            seat.account_id.as_deref(),
        )
        .await
        else {
            continue;
        };
        if plan.blocked.is_some() {
            continue;
        }

        let quota = probe_quota(db, data_dir, &seat).await;
        if let Some(ref assessment) = quota {
            let below_floor = assessment.rate_limit_reached
                || assessment
                    .remaining_percent
                    .is_some_and(|rem| rem < f64::from(settings.min_remaining_percent));
            if below_floor {
                let until = tracker.mark_cooldown(seat, now, assessment.resets_at);
                earliest_reset = fold_earliest(earliest_reset, Some(until));
                continue;
            }
        }

        evaluated.push(CandidateInput {
            seat,
            label,
            same_family,
            fallback_order,
            quota,
        });
    }

    let (ranked, rejected_reset) = rank_candidates(evaluated, settings.min_remaining_percent);
    earliest_reset = fold_earliest(earliest_reset, rejected_reset);

    if ranked.is_empty() {
        return Ok(AutoHandoffOutcome::Exhausted {
            next_reset_at: earliest_reset,
            reason: "no_eligible_target".into(),
        });
    }

    let default_note = match trigger {
        AutoHandoffTrigger::UsageLimit => {
            "Automatic continuation after the previous account hit its usage limit. Continue from where the previous turn stopped."
        }
        AutoHandoffTrigger::AccountAccess => {
            "Automatic continuation after the previous account lost access. Continue from where the previous turn stopped."
        }
    };
    let note = request
        .resume_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_note.to_string());

    let mut last_error = String::from("no_eligible_target");
    for candidate in ranked.into_iter().take(MAX_CANDIDATE_ATTEMPTS) {
        let (preferred_mode_id, preferred_config_values) = if candidate.same_family {
            (
                request.preferred_mode_id.clone(),
                request.preferred_config_values.clone(),
            )
        } else if let Some(prefs) = request.fallback_prefs.get(&candidate.seat.agent_type) {
            (prefs.mode_id.clone(), prefs.config_values.clone())
        } else {
            (None, BTreeMap::new())
        };

        let handoff_req = HandoffRequest {
            conversation_id: request.conversation_id,
            target_agent_type: candidate.seat.agent_type,
            target_account_id: candidate.seat.account_id.clone(),
            source_agent_type: request.source_agent_type,
            source_account_id: request.source_account_id.clone(),
            source_external_id: request.source_external_id.clone(),
            note: Some(note.clone()),
            preferred_mode_id,
            preferred_config_values,
        };

        match handoff_core(db, manager, emitter, data_dir, owner.clone(), handoff_req).await {
            Ok(result) => {
                tracker.record_handoff(request.conversation_id, Utc::now().timestamp());
                return Ok(AutoHandoffOutcome::HandedOff {
                    result,
                    trigger,
                    target_label: candidate.label,
                    same_family: candidate.same_family,
                });
            }
            Err(err) => {
                tracing::warn!(
                    "[auto_handoff] candidate {} failed for conversation {}: {}",
                    candidate.label,
                    request.conversation_id,
                    err
                );
                let until = tracker.mark_short_cooldown(
                    candidate.seat,
                    Utc::now().timestamp(),
                    TARGET_FAILURE_COOLDOWN_SECS,
                );
                earliest_reset = fold_earliest(earliest_reset, Some(until));
                last_error = err.to_string();
            }
        }
    }

    Ok(AutoHandoffOutcome::Exhausted {
        next_reset_at: earliest_reset,
        reason: last_error,
    })
}

#[cfg(feature = "tauri-runtime")]
fn effective_data_dir(app: &tauri::AppHandle) -> std::path::PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| crate::paths::codeg_home_dir())
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn get_auto_handoff_settings(
    db: tauri::State<'_, AppDatabase>,
) -> Result<AutoHandoffSettings, AppCommandError> {
    get_auto_handoff_settings_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn set_auto_handoff_settings(
    settings: AutoHandoffSettings,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<AutoHandoffSettings, AppCommandError> {
    set_auto_handoff_settings_core(&db, &EventEmitter::from_app(&app), settings).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn acp_auto_handoff(
    request: AutoHandoffRequest,
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, ConnectionManager>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<AutoHandoffOutcome, AppCommandError> {
    let data = effective_data_dir(&app);
    auto_handoff_core(
        &db,
        &manager,
        &EventEmitter::from_app(&app),
        &data,
        window.label().into(),
        request,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::entities::conversation::{
        ActiveModel as ConvActive, ConversationKind, ConversationStatus,
    };
    use crate::db::service::folder_service;
    use sea_orm::{ActiveModelTrait, ActiveValue::NotSet, Set};

    async fn seed_conversation(
        db: &AppDatabase,
        folder_path: &str,
        agent: AgentType,
        parent_id: Option<i32>,
    ) -> i32 {
        let folder = folder_service::add_folder(&db.conn, folder_path)
            .await
            .unwrap();
        let now = Utc::now();
        let model = ConvActive {
            id: NotSet,
            folder_id: Set(folder.id),
            title: Set(Some("Test".into())),
            title_locked: Set(false),
            agent_type: Set(agent.as_wire().into_owned()),
            external_id: Set(Some(if parent_id.is_some() {
                "ext-session-child".into()
            } else {
                "ext-session-1".into()
            })),
            status: Set(ConversationStatus::InProgress),
            kind: Set(if parent_id.is_some() {
                ConversationKind::Delegate
            } else {
                ConversationKind::Regular
            }),
            parent_id: Set(parent_id),
            message_count: Set(2),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .unwrap();
        model.id
    }

    fn base_request(conversation_id: i32) -> AutoHandoffRequest {
        AutoHandoffRequest {
            conversation_id,
            source_agent_type: AgentType::ClaudeCode,
            source_account_id: None,
            source_external_id: "ext-session-1".into(),
            failure_category: Some("limit".into()),
            failure_severity: Some("error".into()),
            failure_message: "5-hour usage limit reached".into(),
            preferred_mode_id: None,
            preferred_config_values: BTreeMap::new(),
            fallback_prefs: HashMap::new(),
            resume_prompt: None,
        }
    }

    #[tokio::test]
    async fn settings_persist_and_sanitize_through_app_metadata() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let emitter = EventEmitter::Noop;

        let defaults = get_auto_handoff_settings_core(&db).await.unwrap();
        assert!(!defaults.enabled);
        assert!(defaults.fallback_agents.is_empty());

        let saved = set_auto_handoff_settings_core(
            &db,
            &emitter,
            AutoHandoffSettings {
                enabled: true,
                fallback_agents: vec![
                    AgentType::Codex,
                    AgentType::OpenClaw,
                    AgentType::Antigravity,
                    AgentType::Codex,
                ],
                min_remaining_percent: 80,
                max_consecutive_handoffs: 0,
            },
        )
        .await
        .unwrap();

        assert!(saved.enabled);
        assert_eq!(
            saved.fallback_agents,
            vec![AgentType::Codex, AgentType::Antigravity]
        );
        assert_eq!(saved.min_remaining_percent, 50);
        assert_eq!(saved.max_consecutive_handoffs, 1);

        let reloaded = get_auto_handoff_settings_core(&db).await.unwrap();
        assert_eq!(reloaded, saved);
    }

    #[tokio::test]
    async fn skips_when_disabled_or_warning_or_child_session() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let emitter = EventEmitter::Noop;
        let manager = ConnectionManager::new();
        let tracker = AutoHandoffTracker::default();
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().to_string_lossy().into_owned();

        let root_id = seed_conversation(&db, &project, AgentType::ClaudeCode, None).await;

        // 1. Disabled by default.
        let out = auto_handoff_with_tracker(
            &db,
            &manager,
            &emitter,
            tmp.path(),
            "test".into(),
            base_request(root_id),
            &tracker,
        )
        .await
        .unwrap();
        assert!(matches!(out, AutoHandoffOutcome::Skipped { ref reason } if reason == "disabled"));

        // Enable settings.
        set_auto_handoff_settings_core(
            &db,
            &emitter,
            AutoHandoffSettings {
                enabled: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // 2. Warning severity is rejected.
        let mut warn_req = base_request(root_id);
        warn_req.failure_severity = Some("warning".into());
        let out = auto_handoff_with_tracker(
            &db,
            &manager,
            &emitter,
            tmp.path(),
            "test".into(),
            warn_req,
            &tracker,
        )
        .await
        .unwrap();
        assert!(
            matches!(out, AutoHandoffOutcome::Skipped { ref reason } if reason == "non_limit_failure")
        );

        // 3. Delegated child sessions are rejected.
        let child_id = seed_conversation(&db, &project, AgentType::ClaudeCode, Some(root_id)).await;
        let mut child_req = base_request(child_id);
        child_req.source_external_id = "ext-session-child".into();
        let out = auto_handoff_with_tracker(
            &db,
            &manager,
            &emitter,
            tmp.path(),
            "test".into(),
            child_req,
            &tracker,
        )
        .await
        .unwrap();
        assert!(
            matches!(out, AutoHandoffOutcome::Skipped { ref reason } if reason == "child_session")
        );

        // 4. Parent conversations with in-progress child delegations are rejected.
        let out = auto_handoff_with_tracker(
            &db,
            &manager,
            &emitter,
            tmp.path(),
            "test".into(),
            base_request(root_id),
            &tracker,
        )
        .await
        .unwrap();
        assert!(
            matches!(out, AutoHandoffOutcome::Skipped { ref reason } if reason == "delegations_in_progress")
        );
    }

    #[tokio::test]
    async fn returns_exhausted_when_no_alternate_accounts_or_fallbacks_exist() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let emitter = EventEmitter::Noop;
        let manager = ConnectionManager::new();
        let tracker = AutoHandoffTracker::default();
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().to_string_lossy().into_owned();

        set_auto_handoff_settings_core(
            &db,
            &emitter,
            AutoHandoffSettings {
                enabled: true,
                fallback_agents: vec![],
                min_remaining_percent: 5,
                max_consecutive_handoffs: 3,
            },
        )
        .await
        .unwrap();

        let root_id = seed_conversation(&db, &project, AgentType::Antigravity, None).await;
        let mut req = base_request(root_id);
        req.source_agent_type = AgentType::Antigravity;
        let out = auto_handoff_with_tracker(
            &db,
            &manager,
            &emitter,
            tmp.path(),
            "test".into(),
            req,
            &tracker,
        )
        .await
        .unwrap();

        assert!(matches!(
            out,
            AutoHandoffOutcome::Exhausted {
                next_reset_at: Some(_),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn collects_same_family_named_accounts_before_enabled_fallbacks() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let tmp = tempfile::tempdir().unwrap();

        let acct_b = agent_account_service::create(
            &db.conn,
            tmp.path(),
            AgentType::ClaudeCode,
            "Work",
            None,
        )
        .await
        .unwrap();

        let settings = AutoHandoffSettings {
            enabled: true,
            fallback_agents: vec![AgentType::Codex, AgentType::Antigravity],
            min_remaining_percent: 5,
            max_consecutive_handoffs: 4,
        };

        let seats = collect_candidate_seats(&db, AgentType::ClaudeCode, None, &settings)
            .await
            .unwrap();
        assert_eq!(seats.len(), 3);
        assert_eq!(seats[0].0.agent_type, AgentType::ClaudeCode);
        assert_eq!(seats[0].0.account_id.as_deref(), Some(acct_b.id.as_str()));
        assert!(seats[0].2); // same_family
        assert_eq!(seats[1].0.agent_type, AgentType::Codex);
        assert!(!seats[1].2);
        assert_eq!(seats[2].0.agent_type, AgentType::Antigravity);
        assert!(!seats[2].2);
    }
}
