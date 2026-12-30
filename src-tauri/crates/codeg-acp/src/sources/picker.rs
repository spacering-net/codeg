//! The one place a source is picked: for a conversation the user starts, for
//! work nobody watches, for a subagent, and for a conversation whose source
//! can't be used any more.
//!
//! [`candidates`] finds out how each of a kind's sources stands; what follows
//! from that is decided by pure functions ([`new_session`], [`fixed_to`],
//! [`subagent`], [`go_on`]). What the user turned "Use automatically" off for
//! is never picked, not even as the last one left: then the answer is to ask.
//!
//! What is known of a source may be out of date, so it never locks a person
//! out: a conversation they start opens on a source that seems used up, where
//! nothing better is left, and the agent's own answer decides. Work nobody
//! watches waits instead.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, BackgroundRule, BlockReason, LastRoute, LaunchState,
    NewSessionRule, NoSource, OutReason, PickOutcome, PickReason, Picked, ResolvedLaunch, SourcePolicy,
    WhenOut,
};
use futures::future::join_all;

use super::out::{self, Out};
use super::own::{self, OwnRead};
use super::{open, route};
use crate::acp::account_moves::evidence_provider;
use crate::app_error::AppCommandError;
use crate::db::entities::agent_instance;
use crate::db::service::{agent_instance_service, folder_service};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::readiness;
use crate::usage_limits::{self, Exhaustion};

// ---------------------------------------------------------------------------
// Asking
// ---------------------------------------------------------------------------

/// Who a session is for.
#[derive(Debug, Clone, Copy)]
pub enum PickFor<'a> {
    /// A conversation the user starts.
    User,
    /// Work nobody watches: an automation, the board, a chat channel, an
    /// assistant, a commit message.
    Background,
    /// A delegated child.
    Subagent {
        /// The parent's source, and whether the user picked it by hand.
        /// `None`: the parent is another kind's.
        parent: Option<(&'a AgentInstanceId, bool)>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct PickRequest<'a> {
    pub kind: AgentType,
    pub folder_id: Option<i32>,
    pub for_whom: PickFor<'a>,
    /// The source something names itself (an automation, an assistant): this
    /// one or none.
    pub fixed: Option<&'a AgentInstanceId>,
}

/// The source of a new session.
#[codeg_macros::boxed_async]
pub async fn pick(
    db: &AppDatabase,
    data_dir: &Path,
    request: PickRequest<'_>,
) -> Result<PickOutcome, AppCommandError> {
    let policy = agent_instance_service::policy_of(&db.conn, request.kind).await?;
    let rows = agent_instance_service::list_rows(&db.conn, Some(request.kind), false).await?;
    let keep = match request.for_whom {
        PickFor::User => None,
        _ => Some(policy.keep_for_me),
    };
    let named = match (request.fixed, request.for_whom, &policy.background) {
        (Some(id), ..) => Some(id),
        (None, PickFor::User, _) => None,
        // One that is gone meanwhile no longer names any.
        (None, _, BackgroundRule::Fixed { instance }) => rows
            .iter()
            .any(|row| row.id == instance.to_string())
            .then_some(instance),
        (None, ..) => None,
    };
    if let Some(id) = named {
        // The list shows the kind's own settings and the source that is the
        // same as one, that source: its switch counts for both.
        let own_as = if id.is_default() || request.folder_id.is_some() {
            route::own_as(db, data_dir, request.kind).await
        } else {
            None
        };
        let shown = own_as.as_ref().filter(|_| id.is_default()).unwrap_or(id);
        let on = rows
            .iter()
            .any(|row| row.id == shown.to_string() && row.enabled);
        let row = match rows.iter().find(|row| row.id == id.to_string()) {
            Some(row) if on => row,
            found => {
                return Ok(no_source(NoSource::Fixed {
                    instance: id.clone(),
                    because: match found {
                        Some(_) => OutReason::TurnedOff,
                        None => OutReason::Removed,
                    },
                }))
            }
        };
        let allowed = allowed_in(db, request.folder_id, request.kind)
            .await?
            .map(|allowed| with_own(allowed, request.kind, own_as));
        let Some(source) = look_at(db, data_dir, row, allowed.as_deref()).await else {
            return Ok(no_source(NoSource::Other));
        };
        // The user waits for a subagent: only one that is used up stops it.
        let keep = match request.for_whom {
            PickFor::Subagent { .. } => Some(0),
            _ => keep,
        };
        return Ok(fixed_to(&source.candidate(None), keep));
    }
    let found = match sources_of(db, data_dir, request.kind, request.folder_id, rows).await? {
        Ok(found) => found,
        Err(why) => return Ok(no_source(why)),
    };
    let candidates: Vec<Candidate> = found.iter().map(|source| source.candidate(None)).collect();
    Ok(match request.for_whom {
        PickFor::User | PickFor::Background => new_session(&candidates, policy.new_session, keep),
        PickFor::Subagent { parent } => subagent(&candidates, &policy, parent),
    })
}

/// The source a conversation the user starts in `folder_id` would open on
/// now.
#[codeg_macros::boxed_async]
pub async fn preview(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    folder_id: Option<i32>,
) -> Result<PickOutcome, AppCommandError> {
    let request = PickRequest {
        kind,
        folder_id,
        for_whom: PickFor::User,
        fixed: None,
    };
    pick(db, data_dir, request).await
}

/// What a kind's list says of the order of its sources, `rows`: the answer of
/// [`preview`] in no folder, and the ones that are turned on, the one with the
/// most left first. That is the order [`WhenOut::SwitchMostLeft`] goes by,
/// whatever the policy is and whether or not they can be used now.
pub(super) fn next_and_by_left(
    looked: &Looked,
    kind: AgentType,
    rows: Vec<agent_instance::Model>,
    rule: NewSessionRule,
) -> (PickOutcome, Vec<AgentInstanceId>) {
    let found = match sources_in(looked, kind, rows, None) {
        Ok(found) => found,
        Err(why) => return (no_source(why), Vec::new()),
    };
    let all: Vec<Candidate> = found.iter().map(|source| source.candidate(None)).collect();
    let by_left = ranked(all.iter().collect(), NewSessionRule::MostLeft, &all);
    let by_left = by_left.into_iter().map(|c| c.instance.clone()).collect();
    (new_session(&all, rule, None), by_left)
}

/// What the sources of a kind offer, as the side that can open sessions
/// knows it.
#[async_trait]
pub trait ModelsThere: Send + Sync {
    /// `instance`'s own value of the model the conversation is on; `None`
    /// when it doesn't offer it, or it can't be told. Empty where the
    /// conversation has no model to choose: any source goes on with it.
    async fn same_model(&self, instance: &AgentInstanceId) -> Option<String>;
}

/// A conversation whose source can't be used any more.
#[derive(Clone, Copy)]
pub struct GoOnRequest<'a> {
    pub from: &'a AgentInstanceId,
    pub because: OutReason,
    /// The ones this turn was tried on already.
    pub tried: &'a [AgentInstanceId],
    pub folder_id: Option<i32>,
    /// The model the conversation is on, by name.
    pub model: Option<&'a str>,
    pub models: &'a dyn ModelsThere,
    /// Nobody watches it.
    pub unattended: bool,
}

/// What a conversation can go on with.
#[derive(Debug, Clone, PartialEq)]
pub struct GoOn {
    /// What the rules take without asking, or why there is nothing.
    pub next: PickOutcome,
    /// Everything the user can go on with, best first.
    pub offers: Vec<Offer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub instance: AgentInstanceId,
    pub model: ModelThere,
}

/// The sources a conversation can go on with. Whether it does so by itself
/// is the caller's to say, from the policy and what the conversation was told.
#[codeg_macros::boxed_async]
pub async fn go_on_from(
    db: &AppDatabase,
    data_dir: &Path,
    request: GoOnRequest<'_>,
) -> Result<GoOn, AppCommandError> {
    let kind = request.from.kind();
    let policy = agent_instance_service::policy_of(&db.conn, kind).await?;
    let rows = agent_instance_service::list_rows(&db.conn, Some(kind), false).await?;
    let mut others = match sources_of(db, data_dir, kind, request.folder_id, rows).await? {
        Ok(found) => found,
        Err(why) => return Ok(GoOn::nothing(why)),
    };
    let from = match others.iter().find(|source| source.id == *request.from) {
        Some(source) => source.bound.clone(),
        None => Bound::of(db, data_dir, request.from).await.map(Arc::new),
    };
    others.retain(|source| {
        source.id != *request.from
            && !request.tried.contains(&source.id)
            && !from
                .as_ref()
                .is_some_and(|from| from.same_account(source.bound.as_deref()))
    });
    let candidates = join_all(others.iter().map(|source| async move {
        let there = if source.in_folder && source.standing == Standing::Ready {
            source.model_there(request.models).await
        } else {
            None
        };
        source.candidate(there)
    }))
    .await;
    let keep = request.unattended.then_some(policy.keep_for_me);
    Ok(go_on(&candidates, &request, policy.when_out, keep))
}

/// Why nothing can go on with `id` in this folder until the user changes that:
/// it was removed, turned off, or the folder doesn't allow it.
#[codeg_macros::boxed_async]
pub async fn gone(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    folder_id: Option<i32>,
) -> Result<Option<OutReason>, AppCommandError> {
    let kind = id.kind();
    let row = agent_instance_service::get_row(&db.conn, id).await?;
    match &row {
        Some(row) if row.removed_at.is_some() => return Ok(Some(OutReason::Removed)),
        // Codeg may only not have looked at the kind's own settings yet.
        None if !id.is_default() => return Ok(Some(OutReason::Removed)),
        _ => {}
    }
    let allowed = allowed_in(db, folder_id, kind).await?;
    let own_as = if id.is_default() || allowed.is_some() {
        route::own_as(db, data_dir, kind).await
    } else {
        None
    };
    let shown = match own_as.as_ref().filter(|_| id.is_default()) {
        Some(same) => agent_instance_service::get_row(&db.conn, same).await?,
        None => row,
    };
    if shown.is_some_and(|row| !row.enabled) {
        return Ok(Some(OutReason::TurnedOff));
    }
    let allowed = allowed.map(|allowed| with_own(allowed, kind, own_as));
    let here = allowed.is_none_or(|allowed| allowed.contains(id));
    Ok((!here).then_some(OutReason::NotInThisFolder))
}

/// Whether "Use automatically" is on for `id`.
#[codeg_macros::boxed_async]
pub async fn is_automatic(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Result<bool, AppCommandError> {
    let same = if id.is_default() {
        route::own_as(db, data_dir, id.kind()).await
    } else {
        None
    };
    let shown = same.as_ref().unwrap_or(id);
    let row = agent_instance_service::get_row(&db.conn, shown).await?;
    // Codeg may only not have looked at the kind's own settings yet.
    Ok(row.is_none_or(|row| row.auto_use))
}

/// Why a conversation couldn't go on with `id` now, on `model` there: it is
/// [`gone`], needs signing in, can't start, or is known to be used up.
#[codeg_macros::boxed_async]
pub async fn what_stops(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    folder_id: Option<i32>,
    model: Option<&str>,
) -> Result<Option<Out>, AppCommandError> {
    let for_good = |reason| {
        Some(Out {
            reason,
            until: None,
        })
    };
    if let Some(reason) = gone(db, data_dir, id, folder_id).await? {
        return Ok(for_good(reason));
    }
    let Some(row) = agent_instance_service::get_row(&db.conn, id).await? else {
        return Ok(None);
    };
    let Some(source) = look_at(db, data_dir, &row, None).await else {
        return Ok(None);
    };
    Ok(match source.standing {
        Standing::SignedOut => for_good(OutReason::SignedOut),
        Standing::Blocked => for_good(OutReason::Other),
        Standing::Ready => {
            let there = model.map(|value| ModelThere {
                value: value.to_owned(),
                same: true,
            });
            source.candidate(there).out
        }
    })
}

// ---------------------------------------------------------------------------
// How the sources stand
// ---------------------------------------------------------------------------

/// Whether a session could start on a source at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// It could; one whose sign-in can't be told counts too.
    Ready,
    SignedOut,
    /// Something else stops it: the CLI isn't installed or is too old, its
    /// settings can't be read.
    Blocked,
}

/// The model a conversation goes on with on another source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelThere {
    /// That source's own value of it.
    pub value: String,
    /// It is the one the conversation is on.
    pub same: bool,
}

/// A source as the rules see it.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub instance: AgentInstanceId,
    /// "Use automatically".
    pub auto_use: bool,
    /// The folder allows it.
    pub in_folder: bool,
    pub standing: Standing,
    /// Going on only: `None` where it has neither the conversation's model
    /// nor one to use instead.
    pub model: Option<ModelThere>,
    pub out: Option<Out>,
    /// It is out because its account had no balance a while ago: work nobody
    /// watches tries it again ([`out::is_due`]).
    pub due: bool,
    /// What is left of its tightest window, in percent, when known, and when
    /// that window starts over.
    pub left: Option<f64>,
    pub tightest_reset: Option<DateTime<Utc>>,
    /// When its longest window starts over.
    pub longest_reset: Option<DateTime<Utc>>,
    /// The sessions open on it.
    pub open: usize,
    pub last_started_at: Option<DateTime<Utc>>,
    pub last_chosen_at: Option<DateTime<Utc>>,
}

/// What a source runs with.
struct Bound {
    launch: ResolvedLaunch,
    route: Option<LastRoute>,
}

impl Bound {
    /// `None` when it can't be started.
    async fn of(db: &AppDatabase, data_dir: &Path, id: &AgentInstanceId) -> Option<Self> {
        if id.is_default() {
            let (read, launched) = own::known_launched(db, data_dir, id.kind()).await;
            let (launch, _) = launched?;
            return Some(Self {
                launch,
                route: read.route,
            });
        }
        let (launch, route) = route::launched(db, data_dir, id).await?;
        Some(Self {
            launch,
            route: Some(route),
        })
    }

    /// The same account or key, so what stopped one stops the other.
    fn same_account(&self, other: Option<&Bound>) -> bool {
        let Some(other) = other else {
            return false;
        };
        // One file of Pi's holds the logins of several vendors.
        let vendor = |bound: &Self| evidence_provider(&bound.launch, None, None);
        let one_login = usage_limits::same_account(
            &self.launch.credential_binding,
            &other.launch.credential_binding,
        ) && vendor(self) == vendor(other);
        let routes = self.route.as_ref().zip(other.route.as_ref());
        one_login || routes.is_some_and(|(a, b)| route::same(a, b))
    }
}

/// What the sources of a kind run with, each looked at once: finding it out
/// reads files. One that can't be started isn't in it.
pub(super) struct Looked(HashMap<AgentInstanceId, Arc<Bound>>);

impl Looked {
    pub(super) async fn at(db: &AppDatabase, data_dir: &Path, ids: Vec<AgentInstanceId>) -> Self {
        let bounds = join_all(ids.iter().map(|id| Bound::of(db, data_dir, id))).await;
        let looked = ids
            .into_iter()
            .zip(bounds)
            .filter_map(|(id, bound)| Some((id, Arc::new(bound?))));
        Self(looked.collect())
    }

    /// The kind's own settings, which were read already.
    pub(super) fn add_own(&mut self, launch: ResolvedLaunch, read: &OwnRead) {
        let id = launch.instance.clone();
        let route = read.route.clone();
        self.0.insert(id, Arc::new(Bound { launch, route }));
    }

    /// Where `id` leads, when that can be told.
    pub(super) fn route(&self, id: &AgentInstanceId) -> Option<&LastRoute> {
        self.0.get(id)?.route.as_ref()
    }

    /// [`usage_limits::has_balance_since`] for the account of `id`.
    pub(super) fn has_balance_since(&self, id: &AgentInstanceId, since: DateTime<Utc>) -> bool {
        self.0.get(id).is_some_and(|bound| {
            usage_limits::has_balance_since(&bound.launch.credential_binding, since)
        })
    }

    /// The first of `rows` that is the same as `kind`'s own settings, turned
    /// on or not; as [`route::own_as`], whether or not those are in the list.
    pub(super) fn twin(
        &self,
        kind: AgentType,
        rows: &[agent_instance::Model],
    ) -> Option<AgentInstanceId> {
        let own = self.route(&AgentInstanceId::default_for(kind))?;
        rows.iter().filter(|row| row.slug.is_some()).find_map(|row| {
            let id = agent_instance_service::id_of(row).ok()?;
            route::is_own(own, row, self.route(&id)).then_some(id)
        })
    }
}

/// A source with everything the rules ask about it.
struct Source {
    id: AgentInstanceId,
    row: agent_instance::Model,
    in_folder: bool,
    standing: Standing,
    /// `None`: what it runs with can't be read.
    bound: Option<Arc<Bound>>,
}

impl Source {
    fn of(
        id: AgentInstanceId,
        row: agent_instance::Model,
        bound: Option<Arc<Bound>>,
        allowed: Option<&[AgentInstanceId]>,
    ) -> Self {
        Self {
            in_folder: allowed.is_none_or(|allowed| allowed.contains(&id)),
            standing: match &bound {
                Some(_) => standing_of(&id),
                None => Standing::Blocked,
            },
            row,
            bound,
            id,
        }
    }

    async fn model_there(&self, models: &dyn ModelsThere) -> Option<ModelThere> {
        if let Some(value) = models.same_model(&self.id).await {
            return Some(ModelThere { value, same: true });
        }
        self.row.fallback_model.clone().map(|value| ModelThere {
            value,
            same: false,
        })
    }

    /// `there`: the model a conversation goes on with; a new session has the
    /// source's own.
    fn candidate(&self, there: Option<ModelThere>) -> Candidate {
        let mut candidate = Candidate {
            instance: self.id.clone(),
            auto_use: self.row.auto_use,
            in_folder: self.in_folder,
            standing: self.standing,
            model: there,
            out: None,
            due: false,
            left: None,
            tightest_reset: None,
            longest_reset: None,
            open: open::count(&self.id),
            last_started_at: self.row.last_started_at,
            last_chosen_at: self.row.last_chosen_at,
        };
        let Some(Bound { launch, route }) = self.bound.as_deref() else {
            return candidate;
        };
        let model = candidate
            .model
            .as_ref()
            .map(|there| there.value.as_str())
            .filter(|value| !value.is_empty())
            .or(self.row.default_model.as_deref());
        let binding = &launch.credential_binding;
        let provider = evidence_provider(launch, None, model);
        let topped_up = |since| usage_limits::has_balance_since(binding, since);
        candidate.out = out::find(&self.id, route.as_ref(), topped_up).or_else(|| {
            match usage_limits::is_exhausted(binding, &provider, model) {
                Exhaustion::Exhausted { until } => Some(Out {
                    reason: OutReason::UsageLimit,
                    until,
                }),
                _ => None,
            }
        });
        candidate.due = candidate
            .out
            .is_some_and(|out| out.reason == OutReason::NoBalance)
            && out::is_due(&self.id, route.as_ref());
        candidate.left = usage_limits::headroom(binding, &provider, model);
        candidate.tightest_reset = usage_limits::tightest_reset(binding, &provider, model);
        candidate.longest_reset = usage_limits::longest_reset(binding, &provider, model);
        candidate
    }
}

async fn allowed_in(
    db: &AppDatabase,
    folder_id: Option<i32>,
    kind: AgentType,
) -> Result<Option<Vec<AgentInstanceId>>, AppCommandError> {
    Ok(match folder_id {
        Some(folder) => folder_service::source_limits_for(&db.conn, folder, kind).await?,
        None => None,
    })
}

/// A folder's limit, with the kind's own settings and the source that is the
/// same (`own_as`) standing for each other: the user sees them as one.
fn with_own(
    mut allowed: Vec<AgentInstanceId>,
    kind: AgentType,
    own_as: Option<AgentInstanceId>,
) -> Vec<AgentInstanceId> {
    let Some(same) = own_as else {
        return allowed;
    };
    let own = AgentInstanceId::default_for(kind);
    match (allowed.contains(&own), allowed.contains(&same)) {
        (true, false) => allowed.push(same),
        (false, true) => allowed.push(own),
        _ => {}
    }
    allowed
}

/// `None` only for a row whose id can't be read.
async fn look_at(
    db: &AppDatabase,
    data_dir: &Path,
    row: &agent_instance::Model,
    allowed: Option<&[AgentInstanceId]>,
) -> Option<Source> {
    let id = agent_instance_service::id_of(row).ok()?;
    let bound = Bound::of(db, data_dir, &id).await.map(Arc::new);
    Some(Source::of(id, row.clone(), bound, allowed))
}

/// `kind`'s sources that are turned on, in the user's order, or why there are
/// none.
async fn sources_of(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    folder_id: Option<i32>,
    rows: Vec<agent_instance::Model>,
) -> Result<Result<Vec<Source>, NoSource>, AppCommandError> {
    // One that is turned off may be the same as the kind's own settings.
    let compared = rows.len() > 1 && rows.iter().any(|row| row.slug.is_none());
    let ids = rows
        .iter()
        .filter(|row| row.enabled || compared)
        .filter_map(|row| agent_instance_service::id_of(row).ok())
        .collect();
    let looked = Looked::at(db, data_dir, ids).await;
    let allowed = allowed_in(db, folder_id, kind).await?;
    Ok(sources_in(&looked, kind, rows, allowed))
}

/// [`sources_of`] from what was looked at already. The kind's own settings are
/// left out while another source is the same account or key: the list shows
/// them as one.
fn sources_in(
    looked: &Looked,
    kind: AgentType,
    rows: Vec<agent_instance::Model>,
    allowed: Option<Vec<AgentInstanceId>>,
) -> Result<Vec<Source>, NoSource> {
    if rows.is_empty() {
        return Err(NoSource::NotSetUp);
    }
    let own_listed = rows.iter().any(|row| row.slug.is_none());
    let own_as = own_listed.then(|| looked.twin(kind, &rows)).flatten();
    // The user has one last choice; none before it takes its place where it is
    // turned off now.
    let last_choice = rows.iter().filter_map(|row| row.last_chosen_at).max();
    let on: Vec<agent_instance::Model> = rows
        .into_iter()
        .filter(|row| row.enabled && (row.slug.is_some() || own_as.is_none()))
        .map(|mut row| {
            row.last_chosen_at = row.last_chosen_at.filter(|at| Some(*at) == last_choice);
            row
        })
        .collect();
    if on.is_empty() {
        return Err(NoSource::AllOff);
    }
    let allowed = allowed.map(|allowed| with_own(allowed, kind, own_as));
    let found = on.into_iter().filter_map(|row| {
        let id = agent_instance_service::id_of(&row).ok()?;
        let bound = looked.0.get(&id).cloned();
        Some(Source::of(id, row, bound, allowed.as_deref()))
    });
    Ok(found.collect())
}

/// What readiness knows; nothing known, or a check still under way, stops
/// nobody.
pub(crate) fn standing_of(id: &AgentInstanceId) -> Standing {
    let Some(snapshot) = readiness::running().and_then(|service| service.snapshot(id)) else {
        return Standing::Ready;
    };
    match snapshot.launch {
        LaunchState::Blocked {
            reason: BlockReason::NeedsSignIn,
        } => Standing::SignedOut,
        LaunchState::Blocked { .. } => Standing::Blocked,
        _ if snapshot.auth == AuthState::SignedOut => Standing::SignedOut,
        _ => Standing::Ready,
    }
}

// ---------------------------------------------------------------------------
// The rules
// ---------------------------------------------------------------------------

/// How far a source gets; the furthest any gets is why there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    NotInFolder,
    Blocked,
    SignedOut,
    NoModel,
    Out,
    Fits,
}

impl Candidate {
    /// `keep`: what background work leaves to the user, in percent.
    fn stage(&self, goes_on: bool, keep: Option<u8>) -> Stage {
        if !self.in_folder {
            Stage::NotInFolder
        } else if self.standing == Standing::Blocked {
            Stage::Blocked
        } else if self.standing == Standing::SignedOut {
            Stage::SignedOut
        } else if goes_on && self.model.is_none() {
            Stage::NoModel
        } else if self.out.is_some() || self.is_kept(keep) {
            Stage::Out
        } else {
            Stage::Fits
        }
    }

    /// What is left of it is the user's.
    fn is_kept(&self, keep: Option<u8>) -> bool {
        match (self.left, keep) {
            (Some(left), Some(keep)) => left < f64::from(keep),
            _ => false,
        }
    }

    /// When one that is out can be used again.
    fn back_at(&self) -> Option<DateTime<Utc>> {
        match self.out {
            Some(out) => out.until,
            None => self.tightest_reset,
        }
    }

    fn picked(&self, reason: PickReason) -> PickOutcome {
        PickOutcome::Picked(Picked {
            instance: self.instance.clone(),
            model: self
                .model
                .as_ref()
                .map(|there| there.value.clone())
                .filter(|value| !value.is_empty()),
            reason,
        })
    }
}

fn no_source(why: NoSource) -> PickOutcome {
    PickOutcome::NoSource { why }
}

/// The one that is back first; the first of the list where none says when.
fn back_first<'a>(out: &[&'a Candidate]) -> Option<&'a Candidate> {
    out.iter()
        .copied()
        .min_by_key(|candidate| (candidate.back_at().is_none(), candidate.back_at()))
}

fn all_out(out: &[&Candidate]) -> NoSource {
    let first = back_first(out);
    NoSource::AllOut {
        instance: first.map(|candidate| candidate.instance.clone()),
        earliest: first.and_then(Candidate::back_at),
    }
}

/// The one of `out` that work nobody watches tries again. Not while the time is
/// known when another one is back: the work waits for that.
fn due<'a>(out: &[&'a Candidate]) -> Option<&'a Candidate> {
    let waits = out.iter().any(|candidate| candidate.back_at().is_some());
    out.iter().copied().find(|candidate| candidate.due && !waits)
}

/// `of`, some of `all`, by `rule`, best first. The list's order settles a
/// tie, and what a rule can't tell of a source puts it after the others.
fn ranked<'a>(
    mut of: Vec<&'a Candidate>,
    rule: NewSessionRule,
    all: &[Candidate],
) -> Vec<&'a Candidate> {
    match rule {
        NewSessionRule::InOrder => {}
        // Where the last one can't be used, none before it takes its place.
        NewSessionRule::LastUsed => {
            let last = all.iter().filter_map(|c| c.last_chosen_at).max();
            of.sort_by_key(|c| last.is_none() || c.last_chosen_at != last);
        }
        NewSessionRule::MostLeft => of.sort_by_key(|c| match c.left {
            // Within ten percent they have as much left: the one with fewer
            // sessions on it, so that several opened at once are spread.
            Some(left) => (false, Reverse((left / 10.0).clamp(0.0, 9.0) as u8), c.open),
            None => (true, Reverse(0), 0),
        }),
        NewSessionRule::SoonestReset => {
            of.sort_by_key(|c| (c.longest_reset.is_none(), c.longest_reset));
        }
        NewSessionRule::TakeTurns => of.sort_by_key(|c| c.last_started_at),
    }
    of
}

/// The source of a new session. `keep`: `None` for a conversation the user
/// starts, else what the work leaves to them, in percent.
fn new_session(candidates: &[Candidate], rule: NewSessionRule, keep: Option<u8>) -> PickOutcome {
    if candidates.is_empty() {
        return no_source(NoSource::NotSetUp);
    }
    let attended = keep.is_none();
    let at = |stage: Stage, auto_use: bool| -> Vec<&Candidate> {
        candidates
            .iter()
            .filter(|c| c.auto_use == auto_use && c.stage(false, keep) == stage)
            .collect()
    };
    let pick = |candidate: &Candidate| {
        candidate.picked(match candidates.len() {
            1 => PickReason::Only,
            _ => PickReason::Rule { rule },
        })
    };
    let ask = |of: Vec<&Candidate>| PickOutcome::AskUser {
        candidates: of.into_iter().map(|c| c.instance.clone()).collect(),
    };

    if let Some(best) = ranked(at(Stage::Fits, true), rule, candidates).first() {
        return pick(best);
    }
    let out = at(Stage::Out, true);
    if !attended && !out.is_empty() {
        return match due(&out) {
            Some(candidate) => pick(candidate),
            None => no_source(all_out(&out)),
        };
    }
    let by_hand = at(Stage::Fits, false);
    if !by_hand.is_empty() {
        return ask(by_hand);
    }
    if let Some(first) = back_first(&out) {
        return pick(first);
    }
    // The launch says what is wrong with it, and how to put it right.
    if let Some(first) = at(Stage::Blocked, true).first() {
        return pick(first);
    }
    let mut by_hand = at(Stage::Out, false);
    by_hand.extend(at(Stage::Blocked, false));
    if !by_hand.is_empty() {
        return ask(by_hand);
    }
    no_source(if candidates.iter().any(|c| c.in_folder) {
        NoSource::SignInNeeded
    } else {
        NoSource::NotInThisFolder
    })
}

/// The one source something names, or why it can't be used. `keep` as in
/// [`new_session`].
fn fixed_to(candidate: &Candidate, keep: Option<u8>) -> PickOutcome {
    let blocked = |because| {
        no_source(NoSource::Fixed {
            instance: candidate.instance.clone(),
            because,
        })
    };
    match candidate.stage(false, keep) {
        Stage::NotInFolder => blocked(OutReason::NotInThisFolder),
        Stage::SignedOut => blocked(OutReason::SignedOut),
        Stage::Out if keep.is_some() && !candidate.due => no_source(all_out(&[candidate])),
        _ => candidate.picked(PickReason::Fixed),
    }
}

/// The source of a delegated child: its parent's where the user picked that
/// by hand or asked for it, else one by the rule of new sessions. What
/// background work leaves to the user only makes it prefer another one:
/// a conversation the user waits for doesn't stand still for that.
fn subagent(
    candidates: &[Candidate],
    policy: &SourcePolicy,
    parent: Option<(&AgentInstanceId, bool)>,
) -> PickOutcome {
    let follows = |by_hand: bool| by_hand || policy.background == BackgroundRule::AsParent;
    let parent = parent
        .filter(|(_, by_hand)| follows(*by_hand))
        .and_then(|(id, _)| candidates.iter().find(|c| c.instance == *id))
        .filter(|c| c.stage(false, None) == Stage::Fits);
    if let Some(parent) = parent {
        return parent.picked(PickReason::AsParent);
    }
    let picked = new_session(candidates, policy.new_session, Some(policy.keep_for_me));
    if policy.keep_for_me == 0 || matches!(picked, PickOutcome::Picked(_)) {
        return picked;
    }
    new_session(candidates, policy.new_session, Some(0))
}

impl GoOn {
    fn nothing(why: NoSource) -> Self {
        Self {
            next: no_source(why),
            offers: Vec::new(),
        }
    }
}

/// What a conversation can go on with: the ones used automatically first, by
/// `when_out`'s rule, then the others in the list's order.
fn go_on(
    candidates: &[Candidate],
    request: &GoOnRequest<'_>,
    when_out: WhenOut,
    keep: Option<u8>,
) -> GoOn {
    let fits = |auto_use: bool| -> Vec<&Candidate> {
        candidates
            .iter()
            .filter(|c| c.auto_use == auto_use && c.stage(true, keep) == Stage::Fits)
            .collect()
    };
    let rule = match when_out {
        WhenOut::SwitchMostLeft => NewSessionRule::MostLeft,
        _ => NewSessionRule::InOrder,
    };
    let by_itself = ranked(fits(true), rule, candidates);
    let by_hand = fits(false);
    let offers: Vec<Offer> = by_itself
        .iter()
        .chain(&by_hand)
        .filter_map(|c| {
            Some(Offer {
                instance: c.instance.clone(),
                model: c.model.clone()?,
            })
        })
        .collect();
    let next = if let Some(best) = by_itself.first() {
        best.picked(PickReason::Switched {
            from: request.from.clone(),
            because: request.because,
        })
    } else if !by_hand.is_empty() {
        PickOutcome::AskUser {
            candidates: by_hand.iter().map(|c| c.instance.clone()).collect(),
        }
    } else {
        no_source(
            match candidates.iter().map(|c| c.stage(true, keep)).max() {
                None => NoSource::NoOther,
                Some(Stage::NotInFolder) => NoSource::NotInThisFolder,
                Some(Stage::SignedOut) => NoSource::SignInNeeded,
                Some(Stage::NoModel) => NoSource::NoModel {
                    model: request.model.map(str::to_owned),
                },
                Some(Stage::Out) => {
                    let out: Vec<&Candidate> = candidates
                        .iter()
                        .filter(|c| c.stage(true, keep) == Stage::Out)
                        .collect();
                    all_out(&out)
                }
                Some(Stage::Blocked | Stage::Fits) => NoSource::Other,
            },
        )
    };
    GoOn { next, offers }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::db::service::agent_instance_service::NewInstance;
    use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
    use crate::db::test_helpers::fresh_in_memory_db;

    fn id(slug: &str) -> AgentInstanceId {
        format!("claude_code@{slug}").parse().unwrap()
    }

    fn source(slug: &str) -> Candidate {
        Candidate {
            instance: id(slug),
            auto_use: true,
            in_folder: true,
            standing: Standing::Ready,
            model: None,
            out: None,
            due: false,
            left: None,
            tightest_reset: None,
            longest_reset: None,
            open: 0,
            last_started_at: None,
            last_chosen_at: None,
        }
    }

    fn now() -> DateTime<Utc> {
        "2026-12-26T12:00:00Z".parse().unwrap()
    }

    fn in_hours(hours: i64) -> Option<DateTime<Utc>> {
        Some(now() + Duration::hours(hours))
    }

    fn used_up(slug: &str, until: Option<DateTime<Utc>>) -> Candidate {
        Candidate {
            out: Some(Out {
                reason: OutReason::UsageLimit,
                until,
            }),
            left: Some(0.0),
            ..source(slug)
        }
    }

    fn by_hand_only(candidate: Candidate) -> Candidate {
        Candidate {
            auto_use: false,
            ..candidate
        }
    }

    fn there(value: &str, same: bool) -> Option<ModelThere> {
        Some(ModelThere {
            value: value.to_owned(),
            same,
        })
    }

    fn picked(outcome: &PickOutcome) -> &str {
        match outcome {
            PickOutcome::Picked(picked) => picked.instance.slug().unwrap_or_default(),
            other => panic!("nothing picked: {other:?}"),
        }
    }

    fn reason(outcome: PickOutcome) -> PickReason {
        match outcome {
            PickOutcome::Picked(picked) => picked.reason,
            other => panic!("nothing picked: {other:?}"),
        }
    }

    fn by(rule: NewSessionRule, candidates: &[Candidate]) -> String {
        picked(&new_session(candidates, rule, None)).to_owned()
    }

    #[test]
    fn a_new_session_takes_the_first_that_can_be_used() {
        let candidates = [
            used_up("a", in_hours(2)),
            Candidate {
                standing: Standing::SignedOut,
                ..source("b")
            },
            by_hand_only(source("c")),
            source("d"),
            source("e"),
        ];
        let outcome = new_session(&candidates, NewSessionRule::InOrder, None);
        assert_eq!(picked(&outcome), "d");
        assert_eq!(
            reason(outcome),
            PickReason::Rule {
                rule: NewSessionRule::InOrder
            }
        );
        let one = new_session(&candidates[3..4], NewSessionRule::MostLeft, None);
        assert_eq!(reason(one), PickReason::Only);
    }

    #[test]
    fn the_last_one_used_is_the_users_last() {
        let candidates = [
            Candidate {
                last_chosen_at: in_hours(-3),
                ..source("a")
            },
            Candidate {
                last_chosen_at: in_hours(-1),
                ..source("b")
            },
            source("c"),
        ];
        assert_eq!(by(NewSessionRule::LastUsed, &candidates), "b");
        // Used up, the next is by the list, not the one used before it.
        let mut out = candidates.clone();
        out[1].out = used_up("b", None).out;
        out.swap(0, 2);
        assert_eq!(by(NewSessionRule::LastUsed, &out), "c");
        assert_eq!(
            by(NewSessionRule::LastUsed, &[source("x"), source("y")]),
            "x"
        );
    }

    #[test]
    fn most_left_goes_by_tens_then_by_open_sessions() {
        let with = |slug: &str, left: Option<f64>, open: usize| Candidate {
            left,
            open,
            ..source(slug)
        };
        let rule = NewSessionRule::MostLeft;
        assert_eq!(
            by(
                rule,
                &[
                    with("unknown", None, 0),
                    with("a", Some(31.0), 0),
                    with("b", Some(62.0), 3),
                ]
            ),
            "b"
        );
        // 62 and 68 are the same; the one with fewer sessions takes it.
        assert_eq!(
            by(rule, &[with("a", Some(68.0), 2), with("b", Some(62.0), 1)]),
            "b"
        );
        assert_eq!(
            by(rule, &[with("a", Some(91.0), 1), with("b", Some(100.0), 1)]),
            "a"
        );
        assert_eq!(by(rule, &[with("a", None, 4), with("b", None, 0)]), "a");
    }

    #[test]
    fn soonest_reset_and_taking_turns() {
        let resets = |slug: &str, at| Candidate {
            longest_reset: at,
            ..source(slug)
        };
        assert_eq!(
            by(
                NewSessionRule::SoonestReset,
                &[
                    resets("a", None),
                    resets("b", in_hours(90)),
                    resets("c", in_hours(20)),
                ]
            ),
            "c"
        );
        let started = |slug: &str, at| Candidate {
            last_started_at: at,
            ..source(slug)
        };
        assert_eq!(
            by(
                NewSessionRule::TakeTurns,
                &[started("a", in_hours(-1)), started("b", in_hours(-5))]
            ),
            "b"
        );
        assert_eq!(
            by(
                NewSessionRule::TakeTurns,
                &[started("a", in_hours(-1)), started("b", None)]
            ),
            "b"
        );
    }

    #[test]
    fn one_turned_off_for_automatic_use_is_only_offered() {
        let zhipu = by_hand_only(source("zhipu"));
        let ask = PickOutcome::AskUser {
            candidates: vec![id("zhipu")],
        };
        let candidates = [used_up("a", in_hours(2)), zhipu.clone()];
        assert_eq!(
            new_session(&candidates, NewSessionRule::InOrder, None),
            ask
        );
        // Not even as the last one.
        assert_eq!(new_session(&[zhipu], NewSessionRule::InOrder, None), ask);
        // Work nobody watches waits for the one it may use.
        assert_eq!(
            new_session(&candidates, NewSessionRule::InOrder, Some(0)),
            no_source(NoSource::AllOut {
                instance: Some(id("a")),
                earliest: in_hours(2)
            })
        );
    }

    #[test]
    fn a_person_is_never_locked_out_by_what_is_known() {
        let out = [
            used_up("a", None),
            used_up("b", in_hours(5)),
            used_up("c", in_hours(2)),
        ];
        assert_eq!(by(NewSessionRule::InOrder, &out), "c");
        let blocked = [Candidate {
            standing: Standing::Blocked,
            ..source("a")
        }];
        assert_eq!(by(NewSessionRule::InOrder, &blocked), "a");
        let work = new_session(&blocked, NewSessionRule::InOrder, Some(0));
        assert_eq!(picked(&work), "a");
    }

    #[test]
    fn work_tries_an_account_without_balance_again_as_the_last_resort() {
        let unpaid = |slug: &str, due: bool| Candidate {
            out: Some(Out {
                reason: OutReason::NoBalance,
                until: None,
            }),
            due,
            ..source(slug)
        };
        let work =
            |candidates: &[Candidate]| new_session(candidates, NewSessionRule::InOrder, Some(0));
        let out = no_source(NoSource::AllOut {
            instance: Some(id("a")),
            earliest: None,
        });
        assert_eq!(work(&[unpaid("a", false)]), out);
        assert_eq!(fixed_to(&unpaid("a", false), Some(0)), out);
        assert_eq!(picked(&work(&[unpaid("a", false), unpaid("b", true)])), "b");
        assert_eq!(picked(&fixed_to(&unpaid("a", true), Some(0))), "a");
        // Not before one that can be used, or whose time is known.
        assert_eq!(picked(&work(&[unpaid("a", true), source("b")])), "b");
        assert_eq!(
            work(&[unpaid("a", true), used_up("b", in_hours(2))]),
            no_source(NoSource::AllOut {
                instance: Some(id("b")),
                earliest: in_hours(2)
            })
        );
    }

    #[test]
    fn a_folder_limit_sees_the_own_settings_and_its_equal_as_one() {
        let kind = AgentType::ClaudeCode;
        let own = AgentInstanceId::default_for(kind);
        let with = |allowed: &[&AgentInstanceId], own_as: Option<AgentInstanceId>| {
            with_own(allowed.iter().map(|id| (*id).clone()).collect(), kind, own_as)
        };
        let (work, home) = (id("work"), id("home"));
        assert_eq!(with(&[&own], Some(work.clone())), [own.clone(), work.clone()]);
        assert_eq!(with(&[&work], Some(work.clone())), [work.clone(), own.clone()]);
        assert_eq!(with(&[&home], Some(work.clone())), [home]);
        assert_eq!(with(&[&own], None), std::slice::from_ref(&own));
    }

    #[test]
    fn why_there_is_none() {
        let why = |candidates: &[Candidate]| {
            new_session(candidates, NewSessionRule::InOrder, None)
        };
        assert_eq!(why(&[]), no_source(NoSource::NotSetUp));
        let elsewhere = Candidate {
            in_folder: false,
            ..source("a")
        };
        assert_eq!(
            why(std::slice::from_ref(&elsewhere)),
            no_source(NoSource::NotInThisFolder)
        );
        let signed_out = Candidate {
            standing: Standing::SignedOut,
            ..source("b")
        };
        assert_eq!(
            why(&[elsewhere, signed_out]),
            no_source(NoSource::SignInNeeded)
        );
    }

    #[test]
    fn background_work_leaves_the_user_their_share() {
        let low = Candidate {
            left: Some(12.0),
            tightest_reset: in_hours(1),
            ..source("a")
        };
        let other = Candidate {
            left: Some(40.0),
            ..source("b")
        };
        let rule = NewSessionRule::InOrder;
        let both = [low.clone(), other];
        assert_eq!(picked(&new_session(&both, rule, Some(20))), "b");
        assert_eq!(picked(&new_session(&both, rule, None)), "a");
        assert_eq!(picked(&new_session(&both, rule, Some(0))), "a");
        assert_eq!(
            new_session(std::slice::from_ref(&low), rule, Some(20)),
            no_source(NoSource::AllOut {
                instance: Some(id("a")),
                earliest: in_hours(1)
            })
        );
        // One whose usage isn't known has nothing to leave.
        assert_eq!(picked(&new_session(&[source("c")], rule, Some(50))), "c");
    }

    #[test]
    fn a_fixed_one_is_the_only_one() {
        let out = used_up("a", in_hours(2));
        // A person sees what comes of it; work waits.
        assert_eq!(reason(fixed_to(&out, None)), PickReason::Fixed);
        assert_eq!(
            fixed_to(&out, Some(0)),
            no_source(NoSource::AllOut {
                instance: Some(id("a")),
                earliest: in_hours(2)
            })
        );
        let because = |candidate: Candidate| match fixed_to(&candidate, Some(0)) {
            PickOutcome::NoSource {
                why: NoSource::Fixed { because, .. },
            } => because,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            because(Candidate {
                in_folder: false,
                ..source("a")
            }),
            OutReason::NotInThisFolder
        );
        assert_eq!(
            because(Candidate {
                standing: Standing::SignedOut,
                ..source("a")
            }),
            OutReason::SignedOut
        );
        // "Use automatically" is about picking; this one was named.
        assert_eq!(
            reason(fixed_to(&by_hand_only(source("a")), Some(0))),
            PickReason::Fixed
        );
    }

    #[test]
    fn a_subagent_follows_a_parent_picked_by_hand() {
        let candidates = [source("a"), by_hand_only(source("b"))];
        let policy = SourcePolicy::default();
        let b = id("b");
        let outcome = subagent(&candidates, &policy, Some((&b, true)));
        assert_eq!(picked(&outcome), "b");
        assert_eq!(reason(outcome), PickReason::AsParent);
        assert_eq!(
            picked(&subagent(&candidates, &policy, Some((&b, false)))),
            "a"
        );
        let as_parent = SourcePolicy {
            background: BackgroundRule::AsParent,
            ..SourcePolicy::default()
        };
        assert_eq!(
            picked(&subagent(&candidates, &as_parent, Some((&b, false)))),
            "b"
        );
        assert_eq!(picked(&subagent(&candidates, &as_parent, None)), "a");
        // The parent's is used up: by the rules.
        let candidates = [source("a"), used_up("b", None)];
        assert_eq!(
            picked(&subagent(&candidates, &policy, Some((&b, true)))),
            "a"
        );
    }

    #[test]
    fn a_subagent_takes_the_users_share_before_it_waits() {
        let low = |slug: &str| Candidate {
            left: Some(12.0),
            tightest_reset: in_hours(1),
            ..source(slug)
        };
        let policy = SourcePolicy {
            keep_for_me: 20,
            ..SourcePolicy::default()
        };
        assert_eq!(
            picked(&subagent(&[low("a"), source("b")], &policy, None)),
            "b"
        );
        assert_eq!(picked(&subagent(&[low("a")], &policy, None)), "a");
        assert!(matches!(
            subagent(&[used_up("a", in_hours(2))], &policy, None),
            PickOutcome::NoSource {
                why: NoSource::AllOut { .. }
            }
        ));
    }

    struct NoModels;

    #[async_trait]
    impl ModelsThere for NoModels {
        async fn same_model(&self, _instance: &AgentInstanceId) -> Option<String> {
            None
        }
    }

    fn after_limit(candidates: &[Candidate], when_out: WhenOut, keep: Option<u8>) -> GoOn {
        let from = id("from");
        let request = GoOnRequest {
            from: &from,
            because: OutReason::UsageLimit,
            tried: &[],
            folder_id: None,
            model: Some("claude-opus-5-5"),
            models: &NoModels,
            unattended: keep.is_some(),
        };
        go_on(candidates, &request, when_out, keep)
    }

    fn offered(go_on: &GoOn) -> Vec<&str> {
        go_on
            .offers
            .iter()
            .map(|offer| offer.instance.slug().unwrap_or_default())
            .collect()
    }

    #[test]
    fn going_on_takes_the_automatic_ones_first_and_offers_all() {
        let with = |slug: &str, left: f64| Candidate {
            left: Some(left),
            model: there("opus", true),
            ..source(slug)
        };
        let candidates = [
            by_hand_only(Candidate {
                model: there("glm-5.2", false),
                ..source("zhipu")
            }),
            with("a", 20.0),
            with("b", 80.0),
        ];
        let in_order = after_limit(&candidates, WhenOut::SwitchInOrder, None);
        assert_eq!(offered(&in_order), ["a", "b", "zhipu"]);
        assert_eq!(
            in_order.next,
            PickOutcome::Picked(Picked {
                instance: id("a"),
                model: Some("opus".to_owned()),
                reason: PickReason::Switched {
                    from: id("from"),
                    because: OutReason::UsageLimit
                },
            })
        );
        let most_left = after_limit(&candidates, WhenOut::SwitchMostLeft, None);
        assert_eq!(offered(&most_left), ["b", "a", "zhipu"]);
        let only_by_hand = after_limit(&candidates[..1], WhenOut::SwitchInOrder, None);
        assert_eq!(
            only_by_hand.next,
            PickOutcome::AskUser {
                candidates: vec![id("zhipu")]
            }
        );
        assert!(!only_by_hand.offers[0].model.same);
    }

    #[test]
    fn why_a_conversation_cannot_go_on() {
        let why = |candidates: &[Candidate]| match after_limit(
            candidates,
            WhenOut::SwitchInOrder,
            None,
        ) {
            GoOn {
                next: PickOutcome::NoSource { why },
                offers,
            } if offers.is_empty() => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(why(&[]), NoSource::NoOther);
        let no_model = NoSource::NoModel {
            model: Some("claude-opus-5-5".to_owned()),
        };
        assert_eq!(why(&[source("a")]), no_model);
        let signed_out = Candidate {
            standing: Standing::SignedOut,
            ..source("b")
        };
        assert_eq!(
            why(std::slice::from_ref(&signed_out)),
            NoSource::SignInNeeded
        );
        // The one that came closest says why.
        let out = Candidate {
            model: there("opus", true),
            ..used_up("c", in_hours(3))
        };
        assert_eq!(
            why(&[source("a"), signed_out, out]),
            NoSource::AllOut {
                instance: Some(id("c")),
                earliest: in_hours(3)
            }
        );
    }

    async fn login(db: &AppDatabase, slug: &str) {
        let new = NewInstance::login(AgentType::ClaudeCode, slug);
        agent_instance_service::create(&db.conn, new).await.unwrap();
    }

    async fn by_left(db: &AppDatabase, data_dir: &Path, kind: AgentType) -> Vec<AgentInstanceId> {
        let rows = agent_instance_service::list_rows(&db.conn, Some(kind), false);
        let rows = rows.await.unwrap();
        let ids = rows
            .iter()
            .map(|row| agent_instance_service::id_of(row).unwrap())
            .collect();
        let looked = Looked::at(db, data_dir, ids).await;
        next_and_by_left(&looked, kind, rows, NewSessionRule::InOrder).1
    }

    /// The ids are this test's alone: what is known of usage is the process's.
    #[tokio::test]
    async fn by_what_is_left_every_source_that_is_on_has_its_place() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let kind = AgentType::ClaudeCode;
        let claude = AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(&db.conn, &[claude])
            .await
            .unwrap();
        let ranking = || by_left(&db, dir.path(), kind);
        assert!(ranking().await.is_empty());

        for slug in ["left-unknown", "left-off", "left-none"] {
            login(&db, slug).await;
        }
        for (slug, enabled, auto_use) in [("left-off", false, true), ("left-none", true, false)] {
            let patch = agent_instance_service::InstancePatch {
                enabled: Some(enabled),
                auto_use: Some(auto_use),
                ..Default::default()
            };
            agent_instance_service::update(&db.conn, &id(slug), patch)
                .await
                .unwrap();
        }
        let (unknown, none) = (id("left-unknown"), id("left-none"));
        assert_eq!(ranking().await, [unknown.clone(), none.clone()]);

        // What is known, if only that nothing is left, goes before what isn't.
        let bound = Bound::of(&db, dir.path(), &none).await.expect("what it runs with");
        let spent = usage_limits::Allowance {
            plan_allowed: Some(false),
            ..Default::default()
        };
        let provider = evidence_provider(&bound.launch, None, None);
        usage_limits::record_allowance(&bound.launch.credential_binding, &provider, spent);
        assert_eq!(ranking().await, [none, unknown]);
    }

    #[tokio::test]
    async fn the_stored_list_is_what_is_picked_from() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let kind = AgentType::ClaudeCode;
        let conn = &db.conn;
        let claude = AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(conn, &[claude])
            .await
            .unwrap();
        let next = || preview(&db, dir.path(), kind, None);
        assert_eq!(next().await.unwrap(), no_source(NoSource::NotSetUp));

        login(&db, "one").await;
        login(&db, "two").await;
        assert_eq!(picked(&next().await.unwrap()), "one");
        agent_instance_service::reorder(conn, kind, &[id("two"), id("one")])
            .await
            .unwrap();
        assert_eq!(picked(&next().await.unwrap()), "two");

        // Turned off, one something names isn't replaced.
        let off = agent_instance_service::InstancePatch {
            enabled: Some(false),
            ..Default::default()
        };
        agent_instance_service::update(conn, &id("two"), off)
            .await
            .unwrap();
        assert_eq!(reason(next().await.unwrap()), PickReason::Only);
        let two = id("two");
        let request = PickRequest {
            kind,
            folder_id: None,
            for_whom: PickFor::Background,
            fixed: Some(&two),
        };
        assert_eq!(
            pick(&db, dir.path(), request).await.unwrap(),
            no_source(NoSource::Fixed {
                instance: two.clone(),
                because: OutReason::TurnedOff
            })
        );

        agent_instance_service::tombstone(conn, &id("one"))
            .await
            .unwrap();
        assert_eq!(next().await.unwrap(), no_source(NoSource::AllOff));
    }

    /// Turned off, the last one used leaves its place to the first of the
    /// list, not to the one used before it.
    #[tokio::test]
    async fn a_last_choice_that_is_turned_off_is_still_the_last() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let kind = AgentType::ClaudeCode;
        let conn = &db.conn;
        let claude = AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(conn, &[claude])
            .await
            .unwrap();
        for slug in ["first", "older", "latest"] {
            login(&db, slug).await;
        }
        let policy = SourcePolicy {
            new_session: NewSessionRule::LastUsed,
            ..Default::default()
        };
        agent_instance_service::set_policy(conn, kind, &policy)
            .await
            .unwrap();
        for (slug, hours) in [("older", -3), ("latest", -1)] {
            agent_instance_service::mark_chosen(conn, &id(slug), in_hours(hours).unwrap())
                .await
                .unwrap();
        }
        let next = || preview(&db, dir.path(), kind, None);
        assert_eq!(picked(&next().await.unwrap()), "latest");
        let off = agent_instance_service::InstancePatch {
            enabled: Some(false),
            ..Default::default()
        };
        agent_instance_service::update(conn, &id("latest"), off)
            .await
            .unwrap();
        assert_eq!(picked(&next().await.unwrap()), "first");
    }

    #[tokio::test]
    async fn what_keeps_a_conversation_from_going_on() {
        use crate::db::test_helpers::seed_folder;
        use crate::sources::testing;

        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let kind = AgentType::ClaudeCode;
        let folder = seed_folder(&db, "/work/limited").await;
        let one = testing::add(&db, kind, "gone-one").await;
        let two = testing::add(&db, kind, "gone-two").await;
        let why = |id: &AgentInstanceId, folder| {
            let (db, dir, id) = (&db, dir.path(), id.clone());
            async move { gone(db, dir, &id, folder).await.unwrap() }
        };
        assert_eq!(why(&one, Some(folder)).await, None);
        // Nothing was found in the kind's own settings yet.
        let own = AgentInstanceId::default_for(kind);
        assert_eq!(why(&own, None).await, None);
        assert_eq!(why(&id("never-there"), None).await, Some(OutReason::Removed));

        folder_service::set_source_limits(&db.conn, folder, kind, std::slice::from_ref(&two))
            .await
            .unwrap();
        assert_eq!(why(&one, Some(folder)).await, Some(OutReason::NotInThisFolder));
        assert_eq!(why(&one, None).await, None);
        assert_eq!(why(&two, Some(folder)).await, None);

        // Down is no reason to choose another one, but stops a switch.
        let until = testing::take_down(&db, dir.path(), &two).await;
        assert_eq!(why(&two, Some(folder)).await, None);
        let stops = |id: &AgentInstanceId| {
            let (db, dir, id) = (&db, dir.path(), id.clone());
            async move { what_stops(db, dir, &id, Some(folder), None).await.unwrap() }
        };
        assert_eq!(
            stops(&two).await,
            Some(Out {
                reason: OutReason::ServiceDown,
                until: Some(until),
            })
        );
        testing::bring_back(&db, dir.path(), &two).await;
        assert_eq!(stops(&two).await, None);

        testing::turn_off(&db, &two).await;
        assert_eq!(why(&two, Some(folder)).await, Some(OutReason::TurnedOff));
        testing::remove(&db, &two).await;
        assert_eq!(why(&two, Some(folder)).await, Some(OutReason::Removed));
        let removed = stops(&two).await.expect("it can't be used");
        assert_eq!(removed.reason, OutReason::Removed);
    }
}
