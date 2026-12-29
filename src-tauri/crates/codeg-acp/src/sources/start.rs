//! Starting work nobody watches: the source it gets, or what becomes of it
//! when there is none. Where every one it may use is used up until a known
//! time, the work waits for it; else it ends with the reason in words.
//!
//! Such a wait comes before there is a conversation, so it is the entrance's
//! own: a run, a board task, a queued dispatch that starts later. One whose
//! conversation has begun is a stop ([`super::stops`]).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Local, Utc};
use codeg_protocol::agent::{
    AgentInstanceId, NoSource, OutReason, PickOutcome, Picked, SourceSummary, SourceType,
};
use sea_orm::DatabaseConnection;

use super::before;
use super::picker::{self, PickRequest};
use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::commands::acp::{
    resolve_for_spawn, spawn_with_conversation_selection, verify_agent_installed,
};
use crate::db::service::{agent_instance_service, conversation_service, folder_service};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::readiness;
use crate::usage_limits;
use crate::web::event_bridge::EventEmitter;

#[derive(Debug, Clone, PartialEq)]
pub enum Start {
    On(Picked),
    /// Everything it may use is used up until `at`.
    Later { at: DateTime<Utc>, why: String },
    Not { why: String },
}

/// What becomes of work that starts now.
#[codeg_macros::boxed_async]
pub async fn start(db: &AppDatabase, data_dir: &Path, request: PickRequest<'_>) -> Start {
    let outcome = match pick(db, data_dir, request).await {
        Ok(outcome) => outcome,
        Err(error) => {
            return Start::Not {
                why: error.to_string(),
            }
        }
    };
    let why = why_no_work(db, data_dir, request.kind, &outcome).await;
    match outcome {
        PickOutcome::Picked(picked) => Start::On(picked),
        PickOutcome::NoSource {
            why: NoSource::AllOut {
                earliest: Some(at), ..
            },
        } => Start::Later { at, why },
        _ => Start::Not { why },
    }
}

/// [`picker::pick`] for work that can be due before Codeg has first looked at
/// what the agent is set up with, right after it started or the agent was
/// installed: then it looks first.
#[codeg_macros::boxed_async]
pub async fn pick(
    db: &AppDatabase,
    data_dir: &Path,
    request: PickRequest<'_>,
) -> Result<PickOutcome, AppCommandError> {
    let outcome = picker::pick(db, data_dir, request).await?;
    let unknown = PickOutcome::NoSource {
        why: NoSource::NotSetUp,
    };
    let Some(readiness) = readiness::running().filter(|_| outcome == unknown) else {
        return Ok(outcome);
    };
    let own = AgentInstanceId::default_for(request.kind);
    if let Err(error) = readiness.refresh_instance(&own).await {
        tracing::info!(target: "codeg_lib::sources::start", %own, %error,
            "what the agent is set up with is not known");
    }
    picker::pick(db, data_dir, request).await
}

/// [`start`] for what someone waits for, a text or a chat's answer: a source
/// now, or the reason.
#[codeg_macros::boxed_async]
pub async fn at_once(
    db: &AppDatabase,
    data_dir: &Path,
    request: PickRequest<'_>,
) -> Result<Picked, String> {
    match start(db, data_dir, request).await {
        Start::On(picked) => Ok(picked),
        Start::Later { why, .. } | Start::Not { why } => Err(why),
    }
}

/// Who a conversation is opened for that nobody has open: no window, which
/// would take it along as it closes.
pub(crate) const OWNER: &str = "web";

/// The connection a conversation is open on, or one it is opened again on, for
/// nobody ([`OWNER`]).
pub(crate) async fn take_or_open(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    on: &AgentInstanceId,
    emitter: EventEmitter,
) -> Result<String, String> {
    if let Some(live) = manager.connection_of(conversation_id).await {
        return Ok(live.id);
    }
    let (mode_id, config_values) = (None, BTreeMap::new());
    open_again(
        manager,
        db,
        data_dir,
        conversation_id,
        on,
        OWNER,
        emitter,
        mode_id,
        config_values,
    )
    .await
}

/// Open a conversation again on `on`, where it is, for work of `owner`'s that
/// goes on in it after a restart. Returns the connection.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn open_again(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    on: &AgentInstanceId,
    owner: &str,
    emitter: EventEmitter,
    mode_id: Option<String>,
    config_values: BTreeMap<String, String>,
) -> Result<String, String> {
    let open = before::before_open(manager, conversation_id, owner).await;
    if let Some(connection_id) = open.map_err(|e| e.to_string())? {
        return Ok(connection_id);
    }
    let conversation = conversation_service::get_by_id(&db.conn, conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let folder = folder_service::get_folder_by_id(&db.conn, conversation.folder_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the conversation's folder is gone")?;
    let session = conversation.external_id;
    let launch = resolve_for_spawn(db, on, session.as_deref(), data_dir)
        .await
        .map_err(|e| e.to_string())?;
    verify_agent_installed(on.kind())
        .await
        .map_err(|e| e.to_string())?;
    spawn_with_conversation_selection(
        manager,
        &db.conn,
        on.clone(),
        Some(folder.path),
        session,
        launch,
        owner.to_owned(),
        emitter,
        Some(conversation_id),
        mode_id,
        config_values,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Why nothing was picked for a new session of `kind`, in English: for a run's
/// log, a delegating agent, the command line. Clients with words of their own
/// go by the outcome.
#[codeg_macros::boxed_async]
pub async fn why_not(conn: &DatabaseConnection, kind: AgentType, outcome: &PickOutcome) -> String {
    let nothing = format!("{kind} has no connection that can be used now.");
    let why = match outcome {
        PickOutcome::NoSource { why } => why,
        PickOutcome::AskUser { candidates } => {
            let names = names_of(conn, candidates).await;
            return format!(
                "{kind} can only use {names} now, but \"Use automatically\" is off there. \
                 Turn it on, or choose the connection."
            );
        }
        _ => return nothing,
    };
    match why {
        NoSource::NotSetUp => {
            format!("{kind} has no connection yet. Add one in the agent's settings.")
        }
        NoSource::AllOff => format!("Every connection of {kind} is turned off."),
        NoSource::NotInThisFolder => {
            format!("This folder doesn't allow any connection of {kind}.")
        }
        NoSource::SignInNeeded => format!("{kind} needs signing in."),
        NoSource::AllOut {
            instance,
            earliest: Some(at),
        } => {
            let back = clock(*at, Utc::now());
            let which = match instance {
                Some(id) => format!(" ({})", name_of(conn, id).await),
                None => String::new(),
            };
            format!("No connection of {kind} can be used until {back}{which}.")
        }
        NoSource::Fixed { instance, because } => {
            let name = name_of(conn, instance).await;
            let because = match because {
                OutReason::Removed => "was removed",
                OutReason::TurnedOff => "is turned off",
                OutReason::SignedOut => "needs signing in",
                OutReason::NotInThisFolder => "isn't allowed in this folder",
                _ => "can't be used now",
            };
            format!("The connection chosen for {kind} ({name}) {because}.")
        }
        _ => nothing,
    }
}

/// [`why_not`] for work nobody watches, which doesn't start either while all it
/// may use are out: then with what is the matter with the one it is about.
pub(crate) async fn why_no_work(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    outcome: &PickOutcome,
) -> String {
    if let PickOutcome::NoSource {
        why: NoSource::AllOut {
            instance: Some(id),
            earliest,
        },
    } = outcome
    {
        if let Ok(Some(out)) = picker::what_stops(db, data_dir, id, None, None).await {
            let when = match earliest {
                Some(at) => format!("until {}", clock(*at, Utc::now())),
                None => "now".to_owned(),
            };
            let name = name_of(&db.conn, id).await;
            let because = before::gone(&out.reason);
            return format!("No connection of {kind} can be used {when}: {name} {because}.");
        }
    }
    why_not(&db.conn, kind, outcome).await
}

async fn names_of(conn: &DatabaseConnection, ids: &[AgentInstanceId]) -> String {
    let mut names = Vec::with_capacity(ids.len());
    for id in ids {
        names.push(name_of(conn, id).await);
    }
    names.join(", ")
}

/// A source as the interface calls it, in English; its id when nothing is
/// known of it.
#[codeg_macros::boxed_async]
pub async fn name_of(conn: &DatabaseConnection, id: &AgentInstanceId) -> String {
    let source = match agent_instance_service::get(conn, id).await {
        Ok(Some(source)) => source,
        _ => return id.to_string(),
    };
    let account = usage_limits::report_of(id).and_then(|report| report.account_label);
    named(source, account)
}

fn named(source: SourceSummary, account: Option<String>) -> String {
    let known = [
        Some(source.name),
        source.account.or(account),
        source.provider.map(|provider| provider.name),
        source.native_provider,
        source.host,
    ];
    if let Some(name) = known.into_iter().flatten().find(|name| !name.trim().is_empty()) {
        return name;
    }
    match (source.source_type, source.key_hint) {
        (SourceType::Own, _) => "Same as terminal".to_owned(),
        (_, Some(hint)) => format!("API key …{hint}"),
        (_, None) => format!("{} account", source.id.kind()),
    }
}

/// A time of day here, with the date when it isn't today. It says which zone
/// that is in: the reader may be in another one than the server.
pub fn clock(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let (at, now) = (at.with_timezone(&Local), now.with_timezone(&Local));
    let form = if at.date_naive() == now.date_naive() {
        "%H:%M UTC%:z"
    } else {
        "%Y-%m-%d %H:%M UTC%:z"
    };
    at.format(form).to_string()
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use codeg_protocol::agent::{BackgroundRule, PickReason, SourcePolicy};

    use super::super::picker::PickFor;
    use super::super::{out, route, testing};
    use super::*;
    use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
    use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
    use crate::db::test_helpers::fresh_in_memory_db;

    const KIND: AgentType = AgentType::ClaudeCode;

    fn id(slug: &str) -> AgentInstanceId {
        format!("claude_code@{slug}").parse().unwrap()
    }

    async fn db() -> AppDatabase {
        let db = fresh_in_memory_db().await;
        let claude = AgentDefaultInput {
            agent_type: KIND,
            registry_id: KIND.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(&db.conn, &[claude])
            .await
            .unwrap();
        db
    }

    async fn turn_off(db: &AppDatabase, slug: &str) {
        let off = InstancePatch {
            enabled: Some(false),
            ..InstancePatch::default()
        };
        agent_instance_service::update(&db.conn, &id(slug), off).await.unwrap();
    }

    async fn add(db: &AppDatabase, slug: &str) {
        let source = NewInstance {
            name: format!("The {slug} one"),
            ..NewInstance::login(KIND, slug)
        };
        agent_instance_service::create(&db.conn, source).await.unwrap();
    }

    fn work(fixed: Option<&AgentInstanceId>) -> PickRequest<'_> {
        PickRequest {
            kind: KIND,
            folder_id: None,
            for_whom: PickFor::Background,
            fixed,
        }
    }

    fn reason(start: Start) -> String {
        match start {
            Start::Not { why } => why,
            other => panic!("it doesn't end: {other:?}"),
        }
    }

    #[tokio::test]
    async fn work_starts_by_the_rules_or_on_the_one_it_names() {
        let db = db().await;
        let dir = tempfile::tempdir().unwrap();
        for slug in ["a", "b"] {
            add(&db, slug).await;
        }
        let Start::On(picked) = start(&db, dir.path(), work(None)).await else {
            panic!("nothing picked");
        };
        assert_eq!(picked.instance, id("a"));
        assert!(matches!(picked.reason, PickReason::Rule { .. }));
        let fixed = id("b");
        assert_eq!(
            at_once(&db, dir.path(), work(Some(&fixed))).await,
            Ok(Picked {
                instance: fixed,
                model: None,
                reason: PickReason::Fixed,
            })
        );
    }

    #[tokio::test]
    async fn work_without_a_source_ends_with_the_reason() {
        let db = db().await;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            reason(start(&db, dir.path(), work(None)).await),
            "Claude Code has no connection yet. Add one in the agent's settings."
        );
        for slug in ["a", "b"] {
            add(&db, slug).await;
        }
        agent_instance_service::tombstone(&db.conn, &id("a")).await.unwrap();
        assert_eq!(
            reason(start(&db, dir.path(), work(Some(&id("a")))).await),
            "The connection chosen for Claude Code (The a one) was removed."
        );
        turn_off(&db, "b").await;
        assert_eq!(
            reason(start(&db, dir.path(), work(Some(&id("b")))).await),
            "The connection chosen for Claude Code (The b one) is turned off."
        );
        assert_eq!(
            reason(start(&db, dir.path(), work(None)).await),
            "Every connection of Claude Code is turned off."
        );
    }

    /// The one the agent's own rules fix for background work: turned off, the
    /// work ends with that; removed, the rules pick again.
    #[tokio::test]
    async fn the_one_background_work_is_kept_to_is_never_replaced() {
        let db = db().await;
        let dir = tempfile::tempdir().unwrap();
        for slug in ["a", "b"] {
            add(&db, slug).await;
        }
        let policy = SourcePolicy {
            background: BackgroundRule::Fixed { instance: id("b") },
            ..SourcePolicy::default()
        };
        agent_instance_service::set_policy(&db.conn, KIND, &policy).await.unwrap();
        turn_off(&db, "b").await;
        assert_eq!(
            reason(start(&db, dir.path(), work(None)).await),
            "The connection chosen for Claude Code (The b one) is turned off."
        );
        agent_instance_service::tombstone(&db.conn, &id("b")).await.unwrap();
        assert!(matches!(
            start(&db, dir.path(), work(None)).await,
            Start::On(picked) if picked.instance == id("a")
        ));
    }

    #[tokio::test]
    async fn work_whose_sources_are_out_says_what_is_the_matter() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let one = testing::add(&db, KIND, "one").await;
        let route = route::route_of(&db, dir.path(), &one).await;
        out::mark(&one, route.as_ref(), OutReason::NoBalance);
        assert_eq!(
            reason(start(&db, dir.path(), work(None)).await),
            "No connection of Claude Code can be used now: one has no balance left."
        );
        out::clear(&one, route.as_ref());
        let at = testing::take_down(&db, dir.path(), &one).await;
        let back = clock(at, Utc::now());
        assert_eq!(
            start(&db, dir.path(), work(Some(&one))).await,
            Start::Later {
                at,
                why: format!(
                    "No connection of Claude Code can be used until {back}: one can't be reached."
                ),
            }
        );
    }

    /// The words for a wait name the source that is back first and when.
    #[tokio::test]
    async fn a_wait_says_until_when() {
        let db = db().await;
        add(&db, "a").await;
        let at = Utc::now() + Duration::days(2);
        let out = |earliest| PickOutcome::NoSource {
            why: NoSource::AllOut {
                instance: Some(id("a")),
                earliest,
            },
        };
        assert_eq!(
            why_not(&db.conn, KIND, &out(Some(at))).await,
            format!(
                "No connection of Claude Code can be used until {} (The a one).",
                at.with_timezone(&Local).format("%Y-%m-%d %H:%M UTC%:z")
            )
        );
        assert_eq!(
            why_not(&db.conn, KIND, &out(None)).await,
            "Claude Code has no connection that can be used now."
        );
        let ask = PickOutcome::AskUser {
            candidates: vec![id("a")],
        };
        assert!(why_not(&db.conn, KIND, &ask).await.contains("The a one"));
    }
}
