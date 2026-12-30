//! Onboarding state `{done, step}` and its trigger rule (task B13; DESIGN
//! §8A, §9).
//!
//! # Where it is kept
//!
//! One `app_metadata` row, [`ONBOARDING_STATE_KEY`], shared by the desktop
//! app and the server on the same database. The key is device-local: it is
//! not in config sync's portable allowlist (`config_sync::portable_keys`), and
//! a backup must not carry it to another machine either (§9).
//!
//! # When onboarding shows (the trigger rule)
//!
//! The install is classified once, the first time anyone asks (the startup
//! hook or the first `onboarding_state` call), and the decision is stored:
//!
//! - **Fresh**: no onboarding record and no `folder` or `conversation` row at
//!   all (soft-deleted rows count: a user who deleted everything has still
//!   used Codeg). Onboarding opens at `welcome`.
//! - **Upgraded**: no onboarding record, but folders or conversations exist —
//!   a database from before onboarding. Marked done; the wizard never shows.
//!
//! Not used as signals: an `agent_setting` row (listing agents creates one for
//! every built-in, §8A), and the `app_version` / `db_initialized_at` metadata
//! (written at every startup before this runs, so a fresh database has them
//! too).
//!
//! Once stored, the record alone decides: a fresh install that creates
//! conversations before finishing still resumes at its step, and nothing ever
//! turns `done` back off. Later, with zero ready agents, the UI offers the
//! agent guide ([`should_offer_guide`]) instead of reopening the wizard.
//!
//! # The one-time agent pass
//!
//! [`settle_agents`] decides once per built-in agent whether it starts on, with
//! facts from the readiness service: on an upgraded install it turns off the
//! ones that are neither installed nor used; on a fresh one it keeps on only
//! those that are detected ([`agents_to_enable`]), signed in or not — sign-in
//! only shows in readiness, so the onboarding row offers "Sign in" rather than
//! "Enable". The record names the agents it decided about, so one that a later
//! release brings gets its turn too. Choices the user made ([`used_agents`])
//! and custom agents are never touched.

use std::collections::HashSet;

use chrono::Utc;
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveValue::NotSet, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QuerySelect, Set,
};
use serde::{Deserialize, Serialize};

use codeg_protocol::agent::{
    AuthState, LaunchState, OnboardingState, OnboardingStep, ReadinessSnapshot,
};

use crate::db::begin_write;
use crate::db::entities::{agent_setting, app_metadata, conversation, folder};
use crate::db::error::DbError;
use crate::db::service::{agent_instance_service, app_metadata_service};
use crate::models::agent::AgentType;

/// The `app_metadata` key of the onboarding record. Device-local: never add
/// it to config sync's portable keys, and keep it out of backups.
pub const ONBOARDING_STATE_KEY: &str = "onboarding_state";

/// Serializes this process's read-modify-writes of the record (steps, finish,
/// the agent pass), so none of them writes back a copy read before another's
/// write. Each also runs in a transaction, which covers a second process on
/// the same database: a write over a newer commit fails and changes nothing.
static RECORD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How the install was classified the first time onboarding was asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallOrigin {
    /// A new database: onboarding shows.
    Fresh,
    /// A database from before onboarding: marked done, never shown.
    Upgraded,
}

/// The stored onboarding record: the contract state plus what the one-time
/// decisions need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingRecord {
    pub state: OnboardingState,
    pub origin: InstallOrigin,
    /// The agents [`settle_agents`] has decided about, by wire name: one that
    /// this build doesn't know must not make the record unreadable.
    pub settled_agents: Vec<String>,
}

impl OnboardingRecord {
    fn initial(origin: InstallOrigin) -> Self {
        let state = match origin {
            InstallOrigin::Fresh => OnboardingState {
                done: false,
                step: OnboardingStep::Welcome,
            },
            InstallOrigin::Upgraded => finished(),
        };
        Self {
            state,
            origin,
            settled_agents: Vec::new(),
        }
    }

    /// What a record that can't be read stands for: the decision was made
    /// (the row exists), so never trap the user in a wizard.
    fn unreadable() -> Self {
        Self {
            state: finished(),
            origin: InstallOrigin::Upgraded,
            settled_agents: Vec::new(),
        }
    }
}

fn finished() -> OnboardingState {
    OnboardingState {
        done: true,
        step: OnboardingStep::Done,
    }
}

/// The record's JSON in `app_metadata`.
#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    done: bool,
    step: OnboardingStep,
    origin: InstallOrigin,
    /// Absent in the records of 0.61.0, which only say that the pass ran. No
    /// agent that isn't installed could be turned on by hand there, so it runs
    /// for all of them again.
    #[serde(default)]
    settled_agents: Vec<String>,
}

impl From<OnboardingRecord> for Stored {
    fn from(record: OnboardingRecord) -> Self {
        Self {
            done: record.state.done,
            step: record.state.step,
            origin: record.origin,
            settled_agents: record.settled_agents,
        }
    }
}

impl From<Stored> for OnboardingRecord {
    fn from(stored: Stored) -> Self {
        Self {
            state: OnboardingState {
                done: stored.done,
                step: stored.step,
            },
            origin: stored.origin,
            settled_agents: stored.settled_agents,
        }
    }
}

fn parse(raw: &str) -> OnboardingRecord {
    match serde_json::from_str::<Stored>(raw) {
        Ok(stored) => stored.into(),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::db::service::onboarding_service",
                %error,
                "onboarding: the stored state is unreadable; treating onboarding as done"
            );
            OnboardingRecord::unreadable()
        }
    }
}

fn encode(record: &OnboardingRecord) -> Result<String, DbError> {
    serde_json::to_string(&Stored::from(record.clone()))
        .map_err(|e| DbError::Validation(format!("onboarding state: {e}")))
}

async fn store<C: ConnectionTrait>(conn: &C, record: &OnboardingRecord) -> Result<(), DbError> {
    app_metadata_service::upsert_value(conn, ONBOARDING_STATE_KEY, &encode(record)?).await
}

/// Write `value` unless the key already has a row.
async fn insert_if_absent<C: ConnectionTrait>(conn: &C, value: String) -> Result<(), DbError> {
    let now = Utc::now();
    app_metadata::Entity::insert(app_metadata::ActiveModel {
        id: NotSet,
        key: Set(ONBOARDING_STATE_KEY.to_string()),
        value: Set(value),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: NotSet,
    })
    .on_conflict(
        OnConflict::column(app_metadata::Column::Key)
            .do_nothing()
            .to_owned(),
    )
    .try_insert()
    .exec(conn)
    .await?;
    Ok(())
}

/// Fresh or upgraded, from the data already in the database (see the module
/// docs).
async fn classify<C: ConnectionTrait>(conn: &C) -> Result<InstallOrigin, DbError> {
    let any_folder: Option<i32> = folder::Entity::find()
        .select_only()
        .column(folder::Column::Id)
        .into_tuple()
        .one(conn)
        .await?;
    if any_folder.is_some() {
        return Ok(InstallOrigin::Upgraded);
    }
    let any_conversation: Option<i32> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::Id)
        .into_tuple()
        .one(conn)
        .await?;
    Ok(if any_conversation.is_some() {
        InstallOrigin::Upgraded
    } else {
        InstallOrigin::Fresh
    })
}

/// The onboarding record. The first call on a database classifies the
/// install (see the module docs) and stores the decision; every later call
/// reads it back. Startup calls this once so an upgraded install is marked
/// before any window asks.
#[codeg_macros::boxed_async]
pub async fn load_or_init(conn: &DatabaseConnection) -> Result<OnboardingRecord, DbError> {
    load_or_init_in(conn).await
}

/// [`load_or_init`] on any connection, a transaction included. It only ever
/// inserts the first record, never overwrites one, so it needs no lock.
async fn load_or_init_in<C: ConnectionTrait>(conn: &C) -> Result<OnboardingRecord, DbError> {
    if let Some(raw) = app_metadata_service::get_value_conn(conn, ONBOARDING_STATE_KEY).await? {
        return Ok(parse(&raw));
    }
    let record = OnboardingRecord::initial(classify(conn).await?);
    insert_if_absent(conn, encode(&record)?).await?;
    // Two first calls at once decide the same way; whichever wrote first is
    // what both return.
    let stored = app_metadata_service::get_value_conn(conn, ONBOARDING_STATE_KEY).await?;
    Ok(stored.map_or(record, |raw| parse(&raw)))
}

/// Change the record and store it, under [`RECORD_LOCK`] and in one
/// transaction.
async fn update_record(
    conn: &DatabaseConnection,
    change: impl FnOnce(&mut OnboardingRecord),
) -> Result<OnboardingRecord, DbError> {
    let _serial = RECORD_LOCK.lock().await;
    let txn = begin_write(conn).await?;
    let mut record = load_or_init_in(&txn).await?;
    change(&mut record);
    store(&txn, &record).await?;
    txn.commit().await?;
    Ok(record)
}

/// Save the section to resume at. `done` is left as it is: reopening the
/// page from settings after finishing doesn't make onboarding pending again.
pub async fn set_step(
    conn: &DatabaseConnection,
    step: OnboardingStep,
) -> Result<OnboardingState, DbError> {
    let record = update_record(conn, |record| record.state.step = step).await?;
    Ok(record.state)
}

/// Finish (or leave) onboarding: done, at the last section.
pub async fn finish(conn: &DatabaseConnection) -> Result<OnboardingState, DbError> {
    let record = update_record(conn, |record| record.state = finished()).await?;
    Ok(record.state)
}

/// Whether the UI may offer the agent guide (never reopen the wizard): no
/// agent instance is ready, and none is still being checked — a check in
/// progress may yet come back ready, and the guide shouldn't flash at every
/// start while the probes run. Disabled instances read as blocked, so they
/// don't count. Independent of `done`: the phone never shows the wizard but
/// shows the guide.
pub fn should_offer_guide(snapshots: &[ReadinessSnapshot]) -> bool {
    !snapshots
        .iter()
        .any(|s| matches!(s.launch, LaunchState::Ready | LaunchState::Checking))
}

/// One agent kind's facts for the agent pass, from the readiness service
/// (its default instance).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentFact {
    pub kind: AgentType,
    /// The agent is on this computer, the user's own or Codeg's copy, whether
    /// or not it can be used as it is: too old, or slow to start.
    pub installed: bool,
    /// Shown by readiness; it doesn't decide whether the agent is on.
    pub auth: AuthState,
}

/// What the agent pass changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentPlan {
    pub enable: Vec<AgentType>,
    pub disable: Vec<AgentType>,
}

/// Detected, whatever its sign-in state (DESIGN §9): a detected agent that
/// is signed out stays on and its readiness asks for the sign-in.
fn auto_enables(fact: &AgentFact) -> bool {
    fact.installed
}

/// The kinds a new user gets turned on automatically: the detected ones,
/// signed in or not. An undetected one comes on once it is installed.
pub fn agents_to_enable(facts: &[AgentFact]) -> Vec<AgentType> {
    facts
        .iter()
        .filter(|fact| auto_enables(fact))
        .map(|fact| fact.kind)
        .collect()
}

/// The agent pass for an install of `origin`. Kinds in `used` and custom
/// agents are left as they are (the user's own choices); kinds without a fact
/// too.
///
/// - Fresh: on for [`agents_to_enable`], off for the rest.
/// - Upgraded: off for the ones not installed; nothing turned on.
pub fn plan_agents(
    origin: InstallOrigin,
    facts: &[AgentFact],
    used: &HashSet<AgentType>,
) -> AgentPlan {
    let mut plan = AgentPlan::default();
    for fact in facts {
        if fact.kind.is_custom() || used.contains(&fact.kind) {
            continue;
        }
        match origin {
            InstallOrigin::Fresh if auto_enables(fact) => plan.enable.push(fact.kind),
            InstallOrigin::Fresh => plan.disable.push(fact.kind),
            InstallOrigin::Upgraded if !fact.installed => plan.disable.push(fact.kind),
            InstallOrigin::Upgraded => {}
        }
    }
    plan
}

/// Whether the user saved an env for the agent: anything but nothing, `null`
/// or an empty object.
fn env_customized(env_json: Option<&str>) -> bool {
    let Some(raw) = env_json.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return false;
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Null) => false,
        Ok(serde_json::Value::Object(map)) => !map.is_empty(),
        Ok(_) | Err(_) => true,
    }
}

/// Whether the settings row carries a choice the user made: turned off (every
/// built-in starts on), or an env.
///
/// Not counted: `installed_version`, which the status probes mirror (a
/// detection, not a choice; an agent Codeg installed is installed, so the pass
/// keeps it on anyway), and `sort_order`, because dragging one agent rewrites
/// every row's order, so it says nothing about any one agent.
fn customized(row: &agent_setting::Model) -> bool {
    !row.enabled || env_customized(row.env_json.as_deref())
}

/// The kinds the user has used: any conversation (deleted ones included), a
/// customized settings row (see `customized`), or a source they added (what a
/// CLI is set up with by itself is found, not chosen).
pub async fn used_agents<C: ConnectionTrait>(conn: &C) -> Result<HashSet<AgentType>, DbError> {
    let kinds: Vec<String> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::AgentType)
        .distinct()
        .into_tuple()
        .all(conn)
        .await?;
    let mut used: HashSet<AgentType> = kinds
        .iter()
        .filter_map(|kind| AgentType::from_wire(kind))
        .collect();
    for row in agent_setting::Entity::find().all(conn).await? {
        if !customized(&row) {
            continue;
        }
        if let Ok(kind) = serde_json::from_str::<AgentType>(&row.agent_type) {
            used.insert(kind);
        }
    }
    for row in agent_instance_service::added_rows(conn, None, false).await? {
        used.extend(AgentType::from_wire(&row.agent_type));
    }
    Ok(used)
}

/// The agents in use on an upgraded install ([`used_agents`]), for the
/// workspace to say when one of them can't run any more; none on a fresh one,
/// whose agents onboarding set up.
#[codeg_macros::boxed_async]
pub async fn upgraded_agents(conn: &DatabaseConnection) -> Result<Vec<AgentType>, DbError> {
    if load_or_init(conn).await?.origin == InstallOrigin::Fresh {
        return Ok(Vec::new());
    }
    let mut agents: Vec<AgentType> = used_agents(conn).await?.into_iter().collect();
    agents.sort();
    Ok(agents)
}

/// Set `enabled` on the settings rows of `kinds`, writing only the rows that
/// change. A kind without a row is skipped: the readiness service lists agents
/// through `agent_setting_service::ensure_defaults`, so every kind it has a
/// fact for has one.
async fn set_enabled<C: ConnectionTrait>(
    conn: &C,
    kinds: &[AgentType],
    enabled: bool,
) -> Result<(), DbError> {
    if kinds.is_empty() {
        return Ok(());
    }
    let keys = kinds
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DbError::Validation(format!("agent_type serialize failed: {e}")))?;
    agent_setting::Entity::update_many()
        .col_expr(agent_setting::Column::Enabled, Expr::value(enabled))
        .col_expr(agent_setting::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(agent_setting::Column::AgentType.is_in(keys))
        .filter(agent_setting::Column::Enabled.eq(!enabled))
        .exec(conn)
        .await?;
    Ok(())
}

/// Run the one-time agent pass ([`plan_agents`]) with `facts` for every
/// built-in kind, once all of them are known (none still checking): for those
/// it hasn't decided about yet. Returns the plan it applied, or `None` when
/// there are none.
///
/// Claimed once: reading which are decided, the settings changes and writing
/// that down are one transaction, under [`RECORD_LOCK`]. Two callers apply the
/// plan once; a pass that fails changes nothing and stays to run later, so it
/// never comes back over settings the user changed after it.
#[codeg_macros::boxed_async]
pub async fn settle_agents(
    conn: &DatabaseConnection,
    facts: &[AgentFact],
) -> Result<Option<AgentPlan>, DbError> {
    let _serial = RECORD_LOCK.lock().await;
    let txn = begin_write(conn).await?;
    let mut record = load_or_init_in(&txn).await?;
    let undecided: Vec<AgentFact> = facts
        .iter()
        .filter(|fact| {
            !record
                .settled_agents
                .iter()
                .any(|kind| *kind == fact.kind.as_wire())
        })
        .copied()
        .collect();
    if undecided.is_empty() {
        // Nothing written: dropping the transaction rolls it back.
        return Ok(None);
    }
    let used = used_agents(&txn).await?;
    let plan = plan_agents(record.origin, &undecided, &used);
    set_enabled(&txn, &plan.enable, true).await?;
    set_enabled(&txn, &plan.disable, false).await?;
    let decided = undecided
        .iter()
        .map(|fact| fact.kind.as_wire().into_owned());
    record.settled_agents.extend(decided);
    store(&txn, &record).await?;
    txn.commit().await?;
    Ok(Some(plan))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::db::service::agent_instance_service::NewInstance;
    use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
    use crate::db::service::folder_service;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use codeg_protocol::agent::{AgentInstanceId, BlockReason, InstallState};
    use sea_orm::{DbBackend, Statement};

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

    fn blocked(kind: AgentType, reason: BlockReason) -> ReadinessSnapshot {
        snapshot(kind, LaunchState::Blocked { reason })
    }

    fn fact(kind: AgentType, installed: bool, auth: AuthState) -> AgentFact {
        AgentFact {
            kind,
            installed,
            auth,
        }
    }

    async fn ensure_rows(conn: &DatabaseConnection, kinds: &[AgentType]) {
        let defaults: Vec<AgentDefaultInput> = kinds
            .iter()
            .enumerate()
            .map(|(idx, kind)| AgentDefaultInput {
                agent_type: *kind,
                registry_id: format!("registry-{idx}"),
                default_sort_order: idx as i32,
            })
            .collect();
        agent_setting_service::ensure_defaults(conn, &defaults)
            .await
            .unwrap();
    }

    async fn enabled(conn: &DatabaseConnection, kind: AgentType) -> bool {
        agent_setting_service::get_by_agent_type(conn, kind)
            .await
            .unwrap()
            .expect("settings row")
            .enabled
    }

    async fn sql(conn: &DatabaseConnection, statement: &str) {
        conn.execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            statement.to_owned(),
        ))
        .await
        .unwrap();
    }

    /// Remove every folder row and leave the conversations, which point at
    /// them (foreign keys off for the statement).
    async fn drop_folder_rows(conn: &DatabaseConnection) {
        sql(conn, "PRAGMA foreign_keys=OFF;").await;
        sql(conn, "DELETE FROM folder;").await;
        sql(conn, "PRAGMA foreign_keys=ON;").await;
        let any_folder: Option<i32> = folder::Entity::find()
            .select_only()
            .column(folder::Column::Id)
            .into_tuple()
            .one(conn)
            .await
            .unwrap();
        assert!(any_folder.is_none());
    }

    async fn stored_raw(conn: &DatabaseConnection) -> Option<String> {
        app_metadata_service::get_value(conn, ONBOARDING_STATE_KEY)
            .await
            .unwrap()
    }

    // ── Trigger rule ────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_fresh_install_opens_onboarding_at_welcome() {
        let db = fresh_in_memory_db().await;
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.origin, InstallOrigin::Fresh);
        assert_eq!(
            record.state,
            OnboardingState {
                done: false,
                step: OnboardingStep::Welcome,
            }
        );
        assert!(record.settled_agents.is_empty());
        // The decision is stored.
        assert!(stored_raw(&db.conn).await.is_some());
    }

    #[tokio::test]
    async fn an_upgraded_install_with_folders_is_marked_done() {
        let db = fresh_in_memory_db().await;
        seed_folder(&db, "/onboarding-test/project").await;
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.origin, InstallOrigin::Upgraded);
        assert_eq!(record.state, finished());
    }

    #[tokio::test]
    async fn an_upgraded_install_with_conversations_is_marked_done() {
        let db = fresh_in_memory_db().await;
        // A conversation and no folder row: the conversation alone decides.
        let folder_id = seed_folder(&db, "/onboarding-test/project").await;
        seed_conversation(&db, folder_id, AgentType::Codex).await;
        drop_folder_rows(&db.conn).await;
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.origin, InstallOrigin::Upgraded);
        assert!(record.state.done);
    }

    #[tokio::test]
    async fn deleted_folders_still_make_an_existing_install() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/onboarding-test/gone").await;
        folder_service::soft_delete_folder(&db.conn, folder_id)
            .await
            .unwrap();
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.origin, InstallOrigin::Upgraded);
    }

    #[tokio::test]
    async fn settings_rows_alone_do_not_make_an_existing_install() {
        let db = fresh_in_memory_db().await;
        // Listing agents creates a row for every built-in.
        ensure_rows(&db.conn, &[AgentType::ClaudeCode, AgentType::Codex]).await;
        app_metadata_service::update_app_version(&db.conn, "0.60.0")
            .await
            .unwrap();
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.origin, InstallOrigin::Fresh);
    }

    #[tokio::test]
    async fn the_decision_is_made_once() {
        let db = fresh_in_memory_db().await;
        let first = load_or_init(&db.conn).await.unwrap();
        assert_eq!(first.origin, InstallOrigin::Fresh);
        set_step(&db.conn, OnboardingStep::Agents).await.unwrap();
        // The new user makes a folder before finishing: still resumes.
        seed_folder(&db, "/onboarding-test/new").await;
        let again = load_or_init(&db.conn).await.unwrap();
        assert_eq!(again.origin, InstallOrigin::Fresh);
        assert_eq!(
            again.state,
            OnboardingState {
                done: false,
                step: OnboardingStep::Agents,
            }
        );
    }

    #[tokio::test]
    async fn zero_ready_agents_later_offer_the_guide_but_never_reopen_onboarding() {
        let db = fresh_in_memory_db().await;
        load_or_init(&db.conn).await.unwrap();
        finish(&db.conn).await.unwrap();

        let none_ready = [
            blocked(AgentType::ClaudeCode, BlockReason::NeedsSignIn),
            blocked(AgentType::Codex, BlockReason::NotInstalled),
            blocked(AgentType::Pi, BlockReason::Disabled),
        ];
        assert!(should_offer_guide(&none_ready));
        assert!(should_offer_guide(&[]));
        // Asking changes nothing: onboarding stays done.
        assert_eq!(load_or_init(&db.conn).await.unwrap().state, finished());

        let one_ready = [
            blocked(AgentType::Codex, BlockReason::NotInstalled),
            snapshot(AgentType::ClaudeCode, LaunchState::Ready),
        ];
        assert!(!should_offer_guide(&one_ready));
        // A check still running may come back ready: not yet.
        let checking = [
            blocked(AgentType::Codex, BlockReason::NotInstalled),
            snapshot(AgentType::ClaudeCode, LaunchState::Checking),
        ];
        assert!(!should_offer_guide(&checking));
    }

    #[tokio::test]
    async fn an_unreadable_record_reads_as_done() {
        let db = fresh_in_memory_db().await;
        app_metadata_service::upsert_value(&db.conn, ONBOARDING_STATE_KEY, "not json")
            .await
            .unwrap();
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.state, finished());
        // A later write replaces it with a readable one.
        let state = set_step(&db.conn, OnboardingStep::Agents).await.unwrap();
        assert_eq!(state.step, OnboardingStep::Agents);
        assert_eq!(load_or_init(&db.conn).await.unwrap().state, state);
    }

    // ── State transitions ───────────────────────────────────────────────

    #[tokio::test]
    async fn steps_resume_where_left_and_finish_is_final() {
        let db = fresh_in_memory_db().await;
        let state = set_step(&db.conn, OnboardingStep::Agents).await.unwrap();
        assert_eq!(
            state,
            OnboardingState {
                done: false,
                step: OnboardingStep::Agents,
            }
        );
        let state = set_step(&db.conn, OnboardingStep::History).await.unwrap();
        assert_eq!(state.step, OnboardingStep::History);
        // The last section is a place to be, not the end.
        let state = set_step(&db.conn, OnboardingStep::Done).await.unwrap();
        assert!(!state.done);

        assert_eq!(finish(&db.conn).await.unwrap(), finished());
        assert_eq!(finish(&db.conn).await.unwrap(), finished());
        // Reopened from settings and moved around: still done.
        let state = set_step(&db.conn, OnboardingStep::Agents).await.unwrap();
        assert_eq!(
            state,
            OnboardingState {
                done: true,
                step: OnboardingStep::Agents,
            }
        );
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.state, state);
        assert_eq!(record.origin, InstallOrigin::Fresh);
    }

    #[tokio::test]
    async fn the_stored_record_is_the_documented_json() {
        let db = fresh_in_memory_db().await;
        finish(&db.conn).await.unwrap();
        let raw = stored_raw(&db.conn).await.unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "done": true,
                "step": "done",
                "origin": "fresh",
                "settled_agents": []
            })
        );
    }

    // ── Auto-enable selection ───────────────────────────────────────────

    #[test]
    fn detected_agents_are_enabled_whatever_their_sign_in() {
        let facts = [
            fact(AgentType::ClaudeCode, true, AuthState::SignedIn),
            fact(AgentType::Gemini, true, AuthState::Unknown),
            fact(AgentType::Codex, true, AuthState::SignedOut),
            fact(AgentType::Pi, false, AuthState::SignedIn),
            fact(AgentType::OpenCode, false, AuthState::Unknown),
        ];
        assert_eq!(
            agents_to_enable(&facts),
            vec![AgentType::ClaudeCode, AgentType::Gemini, AgentType::Codex]
        );
    }

    #[test]
    fn a_fresh_plan_keeps_on_only_detected_agents() {
        let facts = [
            fact(AgentType::ClaudeCode, true, AuthState::SignedIn),
            fact(AgentType::Codex, true, AuthState::SignedOut),
            fact(AgentType::Pi, false, AuthState::Unknown),
            fact(AgentType::Gemini, false, AuthState::Unknown),
        ];
        let used = HashSet::from([AgentType::Gemini]);
        assert_eq!(
            plan_agents(InstallOrigin::Fresh, &facts, &used),
            AgentPlan {
                enable: vec![AgentType::ClaudeCode, AgentType::Codex],
                disable: vec![AgentType::Pi],
            }
        );
    }

    #[test]
    fn an_upgraded_plan_turns_off_only_unused_agents_not_installed() {
        let custom = AgentType::custom("my-agent").expect("valid custom id");
        let facts = [
            fact(AgentType::ClaudeCode, true, AuthState::SignedOut),
            fact(AgentType::Codex, false, AuthState::Unknown),
            fact(AgentType::Pi, false, AuthState::Unknown),
            fact(AgentType::Gemini, true, AuthState::Unknown),
            fact(custom, false, AuthState::Unknown),
        ];
        let used = HashSet::from([AgentType::Pi]);
        assert_eq!(
            plan_agents(InstallOrigin::Upgraded, &facts, &used),
            AgentPlan {
                enable: vec![],
                disable: vec![AgentType::Codex],
            }
        );
    }

    #[test]
    fn env_counts_only_when_something_was_saved() {
        assert!(!env_customized(None));
        assert!(!env_customized(Some("")));
        assert!(!env_customized(Some("null")));
        assert!(!env_customized(Some(" {} ")));
        assert!(env_customized(Some(r#"{"CODEX_HOME":"/x"}"#)));
        assert!(env_customized(Some("garbage")));
    }

    #[tokio::test]
    async fn used_agents_are_the_ones_with_conversations_or_choices() {
        let db = fresh_in_memory_db().await;
        let kinds = [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Gemini,
            AgentType::Pi,
            AgentType::OpenCode,
            AgentType::Cline,
        ];
        ensure_rows(&db.conn, &kinds).await;
        let folder_id = seed_folder(&db, "/onboarding-test/used").await;
        seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        agent_setting_service::update_preferences(
            &db.conn,
            AgentType::Codex,
            true,
            Some(r#"{"CODEX_HOME":"/codex-home"}"#.to_string()),
        )
        .await
        .unwrap();
        agent_setting_service::update_preferences(&db.conn, AgentType::Gemini, false, None)
            .await
            .unwrap();
        agent_instance_service::create(
            &db.conn,
            NewInstance::key(
                AgentType::Pi,
                "key",
                BTreeMap::from([("PI_API_KEY".to_string(), "sk-test".to_string())]),
            ),
        )
        .await
        .unwrap();
        agent_setting_service::set_installed_version(
            &db.conn,
            AgentType::OpenCode,
            Some("1.0.0".into()),
        )
        .await
        .unwrap();

        let used = used_agents(&db.conn).await.unwrap();
        assert_eq!(
            used,
            HashSet::from([
                AgentType::ClaudeCode,
                AgentType::Codex,
                AgentType::Gemini,
                AgentType::Pi,
            ])
        );
    }

    #[tokio::test]
    async fn only_an_upgraded_install_has_agents_from_before() {
        let upgraded = fresh_in_memory_db().await;
        let folder_id = seed_folder(&upgraded, "/onboarding-test/before").await;
        seed_conversation(&upgraded, folder_id, AgentType::Codex).await;
        assert_eq!(
            upgraded_agents(&upgraded.conn).await.unwrap(),
            vec![AgentType::Codex]
        );

        let fresh = fresh_in_memory_db().await;
        load_or_init(&fresh.conn).await.unwrap();
        let folder_id = seed_folder(&fresh, "/onboarding-test/after").await;
        seed_conversation(&fresh, folder_id, AgentType::Codex).await;
        assert!(upgraded_agents(&fresh.conn).await.unwrap().is_empty());
    }

    // ── The one-time agent pass ─────────────────────────────────────────

    #[tokio::test]
    async fn an_upgraded_install_turns_off_unused_agents_once() {
        let db = fresh_in_memory_db().await;
        let kinds = [AgentType::ClaudeCode, AgentType::Codex, AgentType::Gemini];
        ensure_rows(&db.conn, &kinds).await;
        let folder_id = seed_folder(&db, "/onboarding-test/upgraded").await;
        seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;

        let facts = [
            // Used, though no longer installed: stays on.
            fact(AgentType::ClaudeCode, false, AuthState::Unknown),
            fact(AgentType::Codex, false, AuthState::Unknown),
            fact(AgentType::Gemini, true, AuthState::SignedOut),
        ];
        let plan = settle_agents(&db.conn, &facts).await.unwrap();
        assert_eq!(
            plan,
            Some(AgentPlan {
                enable: vec![],
                disable: vec![AgentType::Codex],
            })
        );
        assert!(enabled(&db.conn, AgentType::ClaudeCode).await);
        assert!(!enabled(&db.conn, AgentType::Codex).await);
        assert!(enabled(&db.conn, AgentType::Gemini).await);

        // The user turns Codex back on; the pass never runs again.
        agent_setting_service::update_preferences(&db.conn, AgentType::Codex, true, None)
            .await
            .unwrap();
        assert_eq!(settle_agents(&db.conn, &facts).await.unwrap(), None);
        assert!(enabled(&db.conn, AgentType::Codex).await);
    }

    /// A later release brings another built-in agent: it is decided about like
    /// the others were, and they are left alone.
    #[tokio::test]
    async fn an_agent_added_later_gets_its_own_turn() {
        for installed in [false, true] {
            let db = fresh_in_memory_db().await;
            ensure_rows(&db.conn, &[AgentType::ClaudeCode, AgentType::Codex]).await;
            let mut facts = vec![
                fact(AgentType::ClaudeCode, true, AuthState::SignedIn),
                fact(AgentType::Codex, false, AuthState::Unknown),
            ];
            settle_agents(&db.conn, &facts).await.unwrap();
            // The user wants Codex in the list all the same.
            agent_setting_service::update_preferences(&db.conn, AgentType::Codex, true, None)
                .await
                .unwrap();

            let kinds = [AgentType::ClaudeCode, AgentType::Codex, AgentType::Gemini];
            ensure_rows(&db.conn, &kinds).await;
            facts.push(fact(AgentType::Gemini, installed, AuthState::Unknown));
            assert!(settle_agents(&db.conn, &facts).await.unwrap().is_some());
            assert_eq!(enabled(&db.conn, AgentType::Gemini).await, installed);
            assert!(enabled(&db.conn, AgentType::ClaudeCode).await);
            assert!(enabled(&db.conn, AgentType::Codex).await);
            assert_eq!(settle_agents(&db.conn, &facts).await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn a_record_of_the_first_release_runs_the_pass_again() {
        let db = fresh_in_memory_db().await;
        ensure_rows(&db.conn, &[AgentType::Codex, AgentType::Gemini]).await;
        let folder_id = seed_folder(&db, "/onboarding-test/first-release").await;
        seed_conversation(&db, folder_id, AgentType::Codex).await;
        let stored = r#"{"done":true,"step":"done","origin":"fresh","agents_settled":true}"#;
        app_metadata_service::upsert_value(&db.conn, ONBOARDING_STATE_KEY, stored)
            .await
            .unwrap();

        let facts = [
            fact(AgentType::Codex, false, AuthState::Unknown),
            fact(AgentType::Gemini, false, AuthState::Unknown),
        ];
        assert!(settle_agents(&db.conn, &facts).await.unwrap().is_some());
        // Used before: the user's own choice.
        assert!(enabled(&db.conn, AgentType::Codex).await);
        assert!(!enabled(&db.conn, AgentType::Gemini).await);
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.state, finished());
        assert_eq!(record.origin, InstallOrigin::Fresh);
        assert_eq!(record.settled_agents, ["codex", "gemini"]);
    }

    #[tokio::test]
    async fn a_fresh_install_keeps_on_only_detected_agents() {
        let db = fresh_in_memory_db().await;
        let kinds = [AgentType::ClaudeCode, AgentType::Codex, AgentType::Gemini];
        ensure_rows(&db.conn, &kinds).await;
        set_step(&db.conn, OnboardingStep::Agents).await.unwrap();

        let facts = [
            fact(AgentType::ClaudeCode, true, AuthState::SignedIn),
            fact(AgentType::Codex, true, AuthState::SignedOut),
            fact(AgentType::Gemini, false, AuthState::Unknown),
        ];
        settle_agents(&db.conn, &facts).await.unwrap();
        assert!(enabled(&db.conn, AgentType::ClaudeCode).await);
        // Signed out: on, and readiness asks for the sign-in.
        assert!(enabled(&db.conn, AgentType::Codex).await);
        assert!(!enabled(&db.conn, AgentType::Gemini).await);
        // The pass keeps the user's place.
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.state.step, OnboardingStep::Agents);
        assert!(!record.state.done);
        assert_eq!(record.settled_agents.len(), kinds.len());
    }

    #[tokio::test]
    async fn two_passes_at_once_apply_the_plan_once() {
        let db = fresh_in_memory_db().await;
        let kinds = [AgentType::ClaudeCode, AgentType::Codex];
        ensure_rows(&db.conn, &kinds).await;
        let facts = [
            fact(AgentType::ClaudeCode, true, AuthState::SignedIn),
            fact(AgentType::Codex, false, AuthState::Unknown),
        ];
        let (first, second) = tokio::join!(
            settle_agents(&db.conn, &facts),
            settle_agents(&db.conn, &facts)
        );
        let applied: Vec<AgentPlan> = [first.unwrap(), second.unwrap()]
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(
            applied,
            vec![AgentPlan {
                enable: vec![AgentType::ClaudeCode],
                disable: vec![AgentType::Codex],
            }]
        );
        assert!(!enabled(&db.conn, AgentType::Codex).await);
        let record = load_or_init(&db.conn).await.unwrap();
        assert_eq!(record.settled_agents, ["claude_code", "codex"]);
    }

    #[tokio::test]
    async fn a_failed_pass_changes_nothing_and_runs_later() {
        let db = fresh_in_memory_db().await;
        let kinds = [AgentType::ClaudeCode, AgentType::Codex];
        ensure_rows(&db.conn, &kinds).await;
        load_or_init(&db.conn).await.unwrap();
        // Refuse the write that marks the pass done, after the settings
        // changes went through.
        for event in ["INSERT", "UPDATE"] {
            sql(
                &db.conn,
                &format!(
                    "CREATE TRIGGER refuse_settled_{event} BEFORE {event} ON app_metadata \
                     WHEN NEW.key = '{ONBOARDING_STATE_KEY}' \
                     AND NEW.value LIKE '%\"codex\"%' \
                     BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;"
                ),
            )
            .await;
        }
        let facts = [
            fact(AgentType::ClaudeCode, true, AuthState::SignedIn),
            fact(AgentType::Codex, false, AuthState::Unknown),
        ];
        assert!(settle_agents(&db.conn, &facts).await.is_err());
        assert!(enabled(&db.conn, AgentType::Codex).await);
        let record = load_or_init(&db.conn).await.unwrap();
        assert!(record.settled_agents.is_empty());

        for event in ["INSERT", "UPDATE"] {
            sql(&db.conn, &format!("DROP TRIGGER refuse_settled_{event};")).await;
        }
        assert!(settle_agents(&db.conn, &facts).await.unwrap().is_some());
        assert!(!enabled(&db.conn, AgentType::Codex).await);
    }

    #[tokio::test]
    async fn no_facts_decide_nothing() {
        let db = fresh_in_memory_db().await;
        assert_eq!(settle_agents(&db.conn, &[]).await.unwrap(), None);
        let record = load_or_init(&db.conn).await.unwrap();
        assert!(record.settled_agents.is_empty());
    }
}
