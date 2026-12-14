//! The one place reports live: which credential locations exist, what was
//! last read from each, when each may be read again, and the figures sessions
//! report on their own. Memory only — a restart starts empty and the next look
//! at the page reads again (plan §7).
//!
//! Nothing here polls. The page asks for a refresh while it is on screen, and
//! each location decides whether it is due; a page nobody looks at sends no
//! request.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use chrono::{DateTime, Duration, Utc};
use codeg_extension::mounts::ExtensionUsageSourceRef;
use serde_json::Value;

use crate::acp::provider_binding::{accepts_provider, ResolvedBinding};
use crate::db::service::{agent_setting_service, model_provider_service};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::web::event_bridge::{emit_event, EventEmitter};

use super::backoff::Gate;
use super::model::{
    AgentUsageRow, AgentUsageStatus, ExtensionUsageOrigin, LimitHit, NotApplicable, RefreshMode,
    UsageFigures, UsageLimitsSettings, UsageLimitsSnapshot, UsageProblem, UsageReport, UsageSource,
    UsageState,
};
use super::ownership::{self, BindingView, DiskFacts, EffectiveEnv, Ownership, ProviderTarget};
use super::passive::{merge_window, PassiveBinding, REJECTIONS_KEPT};
use super::settings;
use super::sources::{
    self, antigravity::AntigravityLocation, claude::ClaudeLocation, codex::CodexLocation,
    cursor::CursorLocation, extensions::ExtensionAccount, gemini::GeminiLocation,
    grok::GrokLocation, kimi::KimiLocation, opencode::OpenCodeLocation, pi::PiLocation, Attempt,
};

pub const UPDATED_EVENT: &str = "usage-limits://updated";
/// Claude's OAuth usage endpoint has the tightest budget of all.
const CLAUDE_MIN_INTERVAL_MINS: i64 = 5;
const CLAUDE_MIN_AUTO_INTERVAL_MINS: u32 = 15;
const MIN_INTERVAL_SECS: i64 = 60;
/// Session figures kept for a location the page has not listed yet.
const STASH_LIMIT: usize = 32;

#[derive(Debug, Clone, PartialEq)]
enum Target {
    Claude(ClaudeLocation),
    Codex(CodexLocation),
    Antigravity(AntigravityLocation),
    Kimi(KimiLocation),
    Grok(GrokLocation),
    Cursor(CursorLocation),
    Gemini(GeminiLocation),
    OpenCode(OpenCodeLocation),
    /// Pi's Anthropic sign-in asks Claude's endpoint, so it keeps Claude's
    /// intervals too.
    Pi(PiLocation),
    Provider(ProviderTarget),
    /// An extension's usage source (`sources::extensions`).
    Extension(ExtensionTarget),
}

/// An extension's usage source as a read target. Two are the same target
/// when they name the same extension instance and source id: the title is
/// only carried along (the read is asked with the whole reference), so a
/// title that changes — an update, another wording — does not count as
/// another credential and does not clear the figures (`sync_entries`).
#[derive(Debug, Clone)]
struct ExtensionTarget(ExtensionUsageSourceRef);

impl PartialEq for ExtensionTarget {
    fn eq(&self, other: &Self) -> bool {
        self.0.instance == other.0.instance && self.0.id == other.0.id
    }
}

impl Target {
    /// Asks Claude's OAuth usage endpoint, whose budget is the tightest.
    fn is_claude(&self) -> bool {
        matches!(self, Self::Claude(_) | Self::Pi(_))
    }
}

#[derive(Debug, Clone)]
pub(in crate::usage_limits) struct Discovered {
    id: String,
    source: UsageSource,
    target: Target,
    refresh: RefreshMode,
    provider_name: Option<String>,
    agents: Vec<AgentType>,
}

#[derive(Debug)]
pub(in crate::usage_limits) struct Entry {
    report: UsageReport,
    /// The credential the figures belong to (plan §5.3); never leaves here.
    fingerprint: Option<String>,
    gate: Gate,
    target: Target,
    /// Whether discovery found this location last time. An entry that drops
    /// out (its agent switched off, say) is kept unlisted rather than removed,
    /// so its wait and its running read survive an off/on.
    listed: bool,
    /// When the running read started.
    fetch_started: Option<DateTime<Utc>>,
    /// When a session of this login last reported each window, changed
    /// figures or not, by window id: a read that was out meanwhile folds back
    /// only those (`apply_attempt`), not every window it would otherwise
    /// replace.
    passive_windows: HashMap<String, DateTime<Utc>>,
    /// Rises each time the location comes back from Off: a read started
    /// before that is not applied after it.
    listing: u64,
    /// An extension's source: the accounts of its last successful answer,
    /// each shown as its own report (`snapshot_of`). Empty for every
    /// built-in location.
    extension_accounts: Vec<ExtensionAccount>,
}

impl Entry {
    fn new(found: Discovered) -> Self {
        let extension = match &found.target {
            Target::Extension(ExtensionTarget(source)) => Some(ExtensionUsageOrigin {
                instance: source.instance.to_string(),
                source: source.id.clone(),
            }),
            _ => None,
        };
        Self {
            report: UsageReport {
                id: found.id,
                source: found.source,
                provider_name: found.provider_name,
                account_label: None,
                plan_label: None,
                agents: found.agents,
                state: UsageState::NotFetched,
                checked_at: None,
                succeeded_at: None,
                live_at: None,
                refresh: found.refresh,
                retry_at: None,
                next_read_at: None,
                fetching: false,
                rejections: Vec::new(),
                extension,
            },
            fingerprint: None,
            gate: Gate::default(),
            target: found.target,
            listed: true,
            fetch_started: None,
            passive_windows: HashMap::new(),
            listing: 0,
            extension_accounts: Vec::new(),
        }
    }

    /// Forget the figures and the login they belonged to — not the gate: a
    /// wait the endpoint imposed outlives a change of login.
    fn forget_figures(&mut self) {
        self.report.state = UsageState::NotFetched;
        self.report.succeeded_at = None;
        self.report.live_at = None;
        self.report.account_label = None;
        self.report.plan_label = None;
        self.report.rejections.clear();
        self.passive_windows.clear();
        self.fingerprint = None;
        self.extension_accounts.clear();
    }

    /// What the page shows of this entry: its report, or — for an
    /// extension's source that has answered — one report per account.
    fn reports(&self) -> Vec<UsageReport> {
        if self.extension_accounts.is_empty() {
            return vec![self.report.clone()];
        }
        sources::extensions::account_reports(&self.report, &self.extension_accounts)
    }
}

#[derive(Default)]
pub(in crate::usage_limits) struct State {
    revision: u64,
    /// Bumped by every settings save: a discovery that began before one
    /// does not publish what it found.
    settings_epoch: u64,
    pub(in crate::usage_limits) entries: BTreeMap<String, Entry>,
    agents: Vec<AgentUsageRow>,
    /// As last loaded; `None` until the page first asks.
    settings: Option<UsageLimitsSettings>,
    /// Rejections sessions reported for locations not listed yet.
    stash: HashMap<String, Vec<LimitHit>>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static GENERATION: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    )
});

pub(in crate::usage_limits) fn snapshot_of(state: &mut State) -> UsageLimitsSnapshot {
    state.revision += 1;
    UsageLimitsSnapshot {
        generation: GENERATION.clone(),
        revision: state.revision,
        settings: state.settings.clone().unwrap_or_default(),
        reports: state
            .entries
            .values()
            .filter(|entry| entry.listed)
            .flat_map(|entry| {
                let next_read_at = entry
                    .gate
                    .last_attempt
                    .map(|last| last + min_interval(&entry.target));
                let mut reports = entry.reports();
                for report in &mut reports {
                    report.next_read_at = next_read_at;
                }
                reports
            })
            .collect(),
        agents: state.agents.clone(),
    }
}

fn emit(emitter: &EventEmitter) {
    let snapshot = snapshot_of(&mut lock());
    emit_event(emitter, UPDATED_EVENT, snapshot);
}

// ─── Discovery ──────────────────────────────────────────────────────────

/// Every enabled built-in agent, with the report it draws on or why none.
async fn discover(
    db: &AppDatabase,
    data_dir: &Path,
    settings: &UsageLimitsSettings,
) -> (Vec<Discovered>, Vec<AgentUsageRow>) {
    let mut found: Vec<Discovered> = Vec::new();
    let mut rows = Vec::new();
    for agent in crate::acp::registry::all_acp_agents() {
        let setting = agent_setting_service::get_by_agent_type(&db.conn, agent)
            .await
            .ok()
            .flatten();
        if setting.as_ref().is_some_and(|s| !s.enabled) {
            continue;
        }
        if settings.disabled_agents.contains(&agent) {
            rows.push(AgentUsageRow {
                agent_type: agent,
                status: AgentUsageStatus::Off,
            });
            continue;
        }
        let relevant = matches!(
            agent,
            AgentType::ClaudeCode
                | AgentType::Codex
                | AgentType::Antigravity
                | AgentType::KimiCode
                | AgentType::Grok
                | AgentType::Cursor
                | AgentType::Gemini
                | AgentType::OpenCode
                | AgentType::Pi
        ) || accepts_provider(agent)
            || is_official_claude_adapter(agent);
        let status = if relevant {
            match discover_agent(db, data_dir, agent, setting.as_ref()).await {
                Ok(item) => {
                    let id = item.id.clone();
                    match found.iter_mut().find(|known| known.id == id) {
                        Some(known) => {
                            if !known.agents.contains(&agent) {
                                known.agents.push(agent);
                            }
                        }
                        None => found.push(item),
                    }
                    AgentUsageStatus::Report { report_id: id }
                }
                Err(reason) => AgentUsageStatus::NotApplicable { reason },
            }
        } else {
            AgentUsageStatus::NotApplicable {
                reason: NotApplicable::NoSource,
            }
        };
        rows.push(AgentUsageRow {
            agent_type: agent,
            status,
        });
    }
    (found, rows)
}

/// One location per usage source of the active extensions (extensions plan
/// §8.5), after the built-in ones. They belong to no agent, so switching
/// agents off never stops their reads; the master switch does, as for the
/// built-in ones (`snapshot` does not discover while it is off).
pub(in crate::usage_limits) fn extension_discovered(
    refs: Vec<ExtensionUsageSourceRef>,
) -> Vec<Discovered> {
    refs.into_iter()
        .map(|source| Discovered {
            id: sources::extensions::source_report_id(&source.instance, &source.id),
            source: UsageSource::Extension,
            // The fallback name; the page shows the title in its language.
            provider_name: Some(source.title.resolve("en").to_owned()),
            target: Target::Extension(ExtensionTarget(source)),
            refresh: RefreshMode::Auto,
            agents: Vec::new(),
        })
        .collect()
}

/// A custom agent that is the official claude-agent-acp
/// (`reported_usage::PromptUsageMode`): its sessions report Claude limits.
fn is_official_claude_adapter(agent: AgentType) -> bool {
    matches!(agent, AgentType::Custom(_))
        && crate::acp::reported_usage::PromptUsageMode::for_distribution(
            agent,
            &crate::acp::registry::get_agent_meta(agent).distribution,
        ) != crate::acp::reported_usage::PromptUsageMode::Unsupported
}

async fn binding_view(
    db: &AppDatabase,
    agent: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
) -> Option<BindingView> {
    if !accepts_provider(agent) {
        return None;
    }
    let setting = setting?;
    let id = setting.model_provider_id?;
    let provider = model_provider_service::get_by_id(&db.conn, id)
        .await
        .ok()??;
    let resolved = ResolvedBinding::of(agent, setting, &provider)?;
    Some(BindingView {
        provider_id: provider.id,
        provider_name: provider.name.clone(),
        base_url: resolved.base_url,
        api_key: resolved.api_key,
    })
}

async fn discover_agent(
    db: &AppDatabase,
    data_dir: &Path,
    agent: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
) -> Result<Discovered, NotApplicable> {
    let runtime_env =
        crate::commands::acp::build_runtime_env_for_agent(db, agent, None, data_dir, true)
            .await
            .map_err(|_| NotApplicable::NoSource)?;
    let env = EffectiveEnv::new(runtime_env);
    let binding = binding_view(db, agent, setting).await;
    let disk = disk_facts(agent, &env).await;
    // The official claude-agent-acp as a custom agent is Claude Code by
    // another name: the same login rules and location.
    let as_agent = if is_official_claude_adapter(agent) {
        AgentType::ClaudeCode
    } else {
        agent
    };
    match ownership::decide(as_agent, &env, binding.as_ref(), &disk) {
        Ownership::NotApplicable(reason) => Err(reason),
        Ownership::Provider(target) => Ok(Discovered {
            id: sources::providers::provider_report_id(&target),
            source: target.source,
            provider_name: Some(target.provider_name.clone()),
            target: Target::Provider(target),
            refresh: RefreshMode::Auto,
            agents: vec![agent],
        }),
        Ownership::Subscription(source) => {
            let (id, target, refresh) = match source {
                UsageSource::Claude => {
                    let location = ClaudeLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    (
                        location.report_id(),
                        Target::Claude(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::Codex => {
                    let location = CodexLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    (
                        location.report_id(),
                        Target::Codex(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::Antigravity => {
                    let location =
                        AntigravityLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    (
                        location.report_id(),
                        Target::Antigravity(location),
                        RefreshMode::Manual,
                    )
                }
                UsageSource::Kimi => {
                    let location = KimiLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    let config = tokio::fs::read_to_string(location.config_path()).await.ok();
                    if let Some(reason) =
                        sources::kimi::not_subscription_by_config(&location, config.as_deref())
                    {
                        return Err(reason);
                    }
                    (
                        location.report_id(),
                        Target::Kimi(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::Grok => {
                    let location = GrokLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    (
                        location.report_id(),
                        Target::Grok(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::Cursor => {
                    let location = CursorLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    (
                        location.report_id(),
                        Target::Cursor(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::Gemini => {
                    let location = GeminiLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    let settings = tokio::fs::read_to_string(location.settings_path())
                        .await
                        .ok();
                    if let Some(reason) =
                        sources::gemini::not_subscription(&env, settings.as_deref())
                    {
                        return Err(reason);
                    }
                    (
                        location.report_id(),
                        Target::Gemini(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::OpenCode => {
                    let location =
                        OpenCodeLocation::from_env(&env).ok_or(NotApplicable::NoSource)?;
                    // Only an OpenCode Go key has limits to read.
                    if !sources::opencode::has_login(&location).await {
                        return Err(NotApplicable::NoSource);
                    }
                    (
                        location.report_id(),
                        Target::OpenCode(location),
                        RefreshMode::Auto,
                    )
                }
                UsageSource::Pi => {
                    let location = PiLocation::from_env(&env)?;
                    // Only the Anthropic and openai-codex sign-ins have limits.
                    if !sources::pi::has_login(&location).await {
                        return Err(NotApplicable::NoSource);
                    }
                    (
                        location.report_id(),
                        Target::Pi(location),
                        RefreshMode::Auto,
                    )
                }
                _ => return Err(NotApplicable::NoSource),
            };
            Ok(Discovered {
                id,
                source,
                target,
                refresh,
                provider_name: None,
                agents: vec![agent],
            })
        }
    }
}

async fn disk_facts(agent: AgentType, env: &EffectiveEnv) -> DiskFacts {
    let mut facts = DiskFacts::default();
    match agent {
        AgentType::Codex => {
            if let Some(home) =
                crate::acp::file_system_runtime::agent_home_dir(AgentType::Codex, env.overrides())
            {
                facts.codex_config_toml = tokio::fs::read_to_string(home.join("config.toml"))
                    .await
                    .ok();
            }
        }
        AgentType::Antigravity => {
            facts.antigravity_relocated =
                crate::acp::connection::antigravity_gemini_dir_arg(env.overrides()).is_some();
            facts.antigravity_cache =
                crate::acp::connection::resolve_antigravity_launch_gemini_home(env.overrides())
                    .map(|home| crate::acp::connection::read_antigravity_cached_auth_state(&home));
        }
        _ => {}
    }
    facts
}

// ─── State changes (pure, so the tests can drive them) ──────────────────

fn interval(settings: &UsageLimitsSettings, target: &Target) -> Duration {
    let mins = settings.interval_mins.max(5);
    let mins = if target.is_claude() {
        mins.max(CLAUDE_MIN_AUTO_INTERVAL_MINS)
    } else {
        mins
    };
    Duration::minutes(mins as i64)
}

fn min_interval(target: &Target) -> Duration {
    if target.is_claude() {
        Duration::minutes(CLAUDE_MIN_INTERVAL_MINS)
    } else {
        Duration::seconds(MIN_INTERVAL_SECS)
    }
}

/// Bring the entries in line with what discovery found. Locations no
/// longer found stay, unlisted (see [`Entry::listed`]).
pub(in crate::usage_limits) fn sync_entries(state: &mut State, found: Vec<Discovered>) {
    let mut was_listed: HashMap<String, bool> = HashMap::new();
    for (id, entry) in state.entries.iter_mut() {
        was_listed.insert(id.clone(), entry.listed);
        entry.listed = false;
    }
    for item in found {
        match state.entries.get_mut(&item.id) {
            Some(entry) => {
                // Same location, another way of reaching it — another
                // provider key, another keychain account, other env: the
                // figures may be another credential's.
                if entry.target != item.target {
                    entry.forget_figures();
                }
                // Back after being switched off: who is signed in there may
                // have changed meanwhile, unseen.
                if was_listed.get(&item.id) == Some(&false) {
                    entry.forget_figures();
                    entry.listing += 1;
                }
                entry.listed = true;
                entry.target = item.target;
                entry.report.agents = item.agents;
                entry.report.provider_name = item.provider_name;
                entry.report.refresh = item.refresh;
            }
            None => {
                let id = item.id.clone();
                let mut entry = Entry::new(item);
                if let Some(rejections) = state.stash.remove(&id) {
                    entry.report.rejections = rejections;
                }
                state.entries.insert(id, entry);
            }
        }
    }
}

/// Whether `entry` should be read now. `manual` skips only the schedule —
/// never the minimum interval or a wait (plan §7).
fn due(entry: &Entry, settings: &UsageLimitsSettings, now: DateTime<Utc>, manual: bool) -> bool {
    if !entry.listed
        || entry.report.fetching
        || !entry.gate.may_attempt(now, min_interval(&entry.target))
    {
        return false;
    }
    if manual {
        return true;
    }
    if entry.report.refresh == RefreshMode::Manual {
        return false;
    }
    match entry.report.succeeded_at {
        Some(at) => now - at >= interval(settings, &entry.target),
        None => true,
    }
}

/// Fold one read into its entry.
fn apply_attempt(
    entry: &mut Entry,
    attempt: Attempt,
    settings: &UsageLimitsSettings,
    now: DateTime<Utc>,
) {
    entry.report.fetching = false;
    entry.report.checked_at = Some(now);
    let started = entry.fetch_started.take();
    // Another login than the figures' own: they are not this account's, and
    // are not kept as "last known" either.
    if attempt.fingerprint != entry.fingerprint {
        entry.forget_figures();
        entry.fingerprint = attempt.fingerprint.clone();
    }
    match attempt.result {
        Ok(mut fetched) => {
            // A session reported while the read was out: the windows it
            // named are newer than the answer's. Fold those back in — same
            // period only rises, a later period wins — rather than let the
            // answer erase them. Only those: every other window of the
            // previous figures is older than the answer (a spend figure with
            // no reset would otherwise replace the fresh one). A model's
            // weekly window takes the answer's id for that model, which the
            // session may have named differently (`quota_window_for_report`).
            if let Some(started) = started {
                if let Some(previous) = entry.report.state.figures() {
                    for mut window in previous.windows.clone() {
                        let reported = entry
                            .passive_windows
                            .get(&window.id)
                            .is_some_and(|at| *at >= started);
                        if !reported {
                            continue;
                        }
                        if !window.model_scope.is_empty() {
                            if let Some(known) = fetched.figures.windows.iter().find(|known| {
                                known.id.starts_with("weekly_model:")
                                    && known.model_scope == window.model_scope
                            }) {
                                window.id = known.id.clone();
                                window.label = known.label.clone();
                                window.scope_label = known.scope_label.clone();
                            }
                        }
                        // Checked against the answer's own row, once the id
                        // is resolved: a reading with no reset does not undo
                        // a fresher dated one.
                        let answered = fetched.figures.windows.iter().find(|w| w.id == window.id);
                        if answered
                            .is_some_and(|known| undated_reading_sets_back(known, &window, now))
                        {
                            continue;
                        }
                        merge_window(&mut fetched.figures, window, now);
                    }
                }
            }
            entry.gate.succeeded();
            entry.report.retry_at = None;
            entry.report.succeeded_at = Some(now);
            entry.report.state = UsageState::Available(fetched.figures);
            if fetched.account_label.is_some() {
                entry.report.account_label = fetched.account_label;
            }
            if fetched.plan_label.is_some() {
                entry.report.plan_label = fetched.plan_label;
            }
        }
        Err(failure) => {
            let until = if failure.claude_rate_limited {
                entry
                    .gate
                    .claude_rate_limited(now, failure.retry_after_secs)
            } else {
                entry.gate.failed(
                    now,
                    interval(settings, &entry.target),
                    failure.retry_after_secs,
                )
            };
            let problem = if failure.claude_rate_limited || failure.retry_after_secs > 0 {
                UsageProblem::RateLimited { until }
            } else {
                failure.problem
            };
            // With no visible credential nothing ties old figures to this
            // login (Codex in the keyring, Antigravity): show none.
            let last = match entry.fingerprint {
                Some(_) => entry.report.state.figures().cloned(),
                None => None,
            };
            entry.report.retry_at = Some(until);
            entry.report.state = UsageState::Unavailable { problem, last };
        }
    }
}

/// Fold one read into its entry: the attempt, then — after an extension
/// source's successful answer — the accounts it listed. A failure keeps the
/// accounts the kept figures belong to (unless the attempt forgot them).
pub(in crate::usage_limits) fn apply_read(
    entry: &mut Entry,
    attempt: Attempt,
    accounts: Option<Vec<ExtensionAccount>>,
    settings: &UsageLimitsSettings,
    now: DateTime<Utc>,
) {
    let succeeded = attempt.result.is_ok();
    apply_attempt(entry, attempt, settings, now);
    if succeeded {
        if let Some(accounts) = accounts {
            entry.extension_accounts = accounts;
        }
    }
}

/// The gate part of a read whose figures are dropped: an endpoint's own wait
/// (a 429, a `Retry-After`) still binds the location.
fn keep_wait(
    entry: &mut Entry,
    attempt: &Attempt,
    settings: &UsageLimitsSettings,
    now: DateTime<Utc>,
) {
    if let Err(failure) = &attempt.result {
        if failure.claude_rate_limited {
            entry.report.retry_at = Some(
                entry
                    .gate
                    .claude_rate_limited(now, failure.retry_after_secs),
            );
        } else if failure.retry_after_secs > 0 {
            entry.report.retry_at = Some(entry.gate.failed(
                now,
                interval(settings, &entry.target),
                failure.retry_after_secs,
            ));
        }
    }
}

/// Fold a session's window into its report (or the stash). Returns whether
/// anything changed.
fn apply_passive(
    state: &mut State,
    binding: &PassiveBinding,
    window: super::model::UsageWindow,
    rejected: Option<Option<i32>>,
    now: DateTime<Utc>,
) -> bool {
    // Turned away: the failed turn's own window and reset, whatever model
    // or surface it is scoped to. It describes that session's turn, not the
    // card, so it is kept whatever login the card shows.
    let hit = rejected.map(|conversation_id| LimitHit {
        conversation_id,
        window_id: window.id.clone(),
        resets_at: window.resets_at,
        at: now,
    });
    let keep = |rejections: &mut Vec<LimitHit>, hit: Option<LimitHit>| {
        if let Some(hit) = hit {
            rejections.push(hit);
            let over = rejections.len().saturating_sub(REJECTIONS_KEPT);
            rejections.drain(..over);
        }
    };
    let Some(entry) = state.entries.get_mut(&binding.report_id) else {
        // Not listed yet: only the turn's rejection waits for the page; no
        // read has named the login, so the figures are not kept.
        if hit.is_none()
            || (state.stash.len() >= STASH_LIMIT && !state.stash.contains_key(&binding.report_id))
        {
            return false;
        }
        let slot = state.stash.entry(binding.report_id.clone()).or_default();
        keep(slot, hit);
        return true;
    };
    let rejected = hit.is_some();
    keep(&mut entry.report.rejections, hit);
    // Only the login the report's figures belong to, as its last read saw
    // it: a session of another account, or of an unknown one, never fills
    // or extends the card. A report with no read behind it yet (or one just
    // emptied for a change of credential) waits for one.
    match (entry.fingerprint.as_deref(), binding.fingerprint.as_deref()) {
        (Some(known), Some(session)) if known == session => {}
        _ => return rejected,
    }
    entry.passive_windows.insert(window.id.clone(), now);
    let changed = match &mut entry.report.state {
        UsageState::Available(figures) => merge_window(figures, window, now),
        UsageState::Unavailable { last, .. } => {
            let figures = last.get_or_insert_with(UsageFigures::default);
            merge_window(figures, window, now)
        }
        UsageState::NotFetched => {
            let mut figures = UsageFigures::default();
            merge_window(&mut figures, window, now);
            entry.report.state = UsageState::Available(figures);
            true
        }
    };
    if changed {
        entry.report.live_at = Some(now);
    }
    changed || rejected
}

/// Every agent of a report is switched off: its location is not read.
fn all_off(agents: &[AgentType], settings: &UsageLimitsSettings) -> bool {
    !agents.is_empty()
        && agents
            .iter()
            .all(|agent| settings.disabled_agents.contains(agent))
}

// ─── Entry points ───────────────────────────────────────────────────────

/// What a page draws, after bringing the list of locations up to date; reads
/// nothing.
#[codeg_macros::boxed_async]
pub async fn snapshot(db: &AppDatabase, data_dir: &Path) -> UsageLimitsSnapshot {
    let epoch = lock().settings_epoch;
    let settings = settings::load(&db.conn).await;
    let (found, rows) = if settings.enabled {
        let (mut found, rows) = discover(db, data_dir, &settings).await;
        // The extensions' sources (none while extensions are off). A change
        // to them shows on the next snapshot; nothing pushes one.
        found.extend(extension_discovered(
            sources::extensions::extension_sources(),
        ));
        (found, rows)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut state = lock();
    // Settings were saved while this looked: what it found follows the old
    // ones, and the save publishes its own.
    if state.settings_epoch != epoch {
        return snapshot_of(&mut state);
    }
    state.settings = Some(settings);
    sync_entries(&mut state, found);
    state.agents = rows;
    snapshot_of(&mut state)
}

/// Read every due location (or only `ids`), in the background; answers at
/// once with the state the reads start from and emits [`UPDATED_EVENT`] as
/// each finishes.
#[codeg_macros::boxed_async]
pub async fn refresh(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    ids: Option<Vec<String>>,
    manual: bool,
) -> UsageLimitsSnapshot {
    let snapshot_before = snapshot(db, data_dir).await;
    let now = Utc::now();
    let (settings, started): (UsageLimitsSettings, Vec<(String, Target, u64)>) = {
        let mut state = lock();
        let settings = state.settings.clone().unwrap_or_default();
        if !settings.enabled {
            return snapshot_before;
        }
        let mut started = Vec::new();
        for (id, entry) in state.entries.iter_mut() {
            // An extension account's report is read through its source's
            // entry.
            if ids.as_ref().is_some_and(|ids| {
                !ids.iter()
                    .any(|wanted| sources::extensions::entry_id_of(wanted) == id.as_str())
            }) {
                continue;
            }
            if !due(entry, &settings, now, manual) || all_off(&entry.report.agents, &settings) {
                continue;
            }
            entry.gate.started(now);
            entry.fetch_started = Some(now);
            entry.report.fetching = true;
            started.push((id.clone(), entry.target.clone(), entry.listing));
        }
        (settings, started)
    };
    for (id, target, listing) in &started {
        let id = id.clone();
        let target = target.clone();
        let listing = *listing;
        let emitter = emitter.clone();
        let settings = settings.clone();
        tokio::spawn(async move {
            // An extension's answer counts only while the activation asked
            // is still current (extensions plan §8.5): taken now, checked
            // where the answer is folded in.
            let ticket = ticket_for(&target);
            let outcome = read(&target).await;
            let fold = |outcome: ReadOutcome| fold_read(&id, &target, listing, outcome, &settings);
            let folded = match &ticket {
                None => {
                    fold(outcome);
                    true
                }
                Some(ticket) => {
                    sources::extensions::commit_read(ticket, Box::new(move || fold(outcome)))
                }
            };
            if !folded {
                // Stale: it only ends the read.
                fold(None);
            }
            emit(&emitter);
        });
    }
    if !started.is_empty() {
        emit(emitter);
    }
    snapshot_of(&mut lock())
}

/// What a read produced: the attempt and an extension source's accounts, or
/// `None` for an answer that came back stale.
type ReadOutcome = Option<(Attempt, Option<Vec<ExtensionAccount>>)>;

/// The ticket of a read of an extension's source starting now; `None` for
/// a built-in location.
fn ticket_for(target: &Target) -> Option<sources::extensions::ReadTicket> {
    match target {
        Target::Extension(ExtensionTarget(source)) => {
            Some(sources::extensions::read_ticket(&source.instance))
        }
        _ => None,
    }
}

/// Fold a finished read of `target` into the entry `id`. A location whose
/// target changed while it was read (another provider key), that was
/// unlisted or listed again meanwhile keeps nothing of the read.
fn fold_read(
    id: &str,
    target: &Target,
    listing: u64,
    outcome: ReadOutcome,
    settings: &UsageLimitsSettings,
) {
    let mut state = lock();
    if let Some(entry) = state.entries.get_mut(id) {
        let current = entry.target == *target && entry.listed && entry.listing == listing;
        finish_read(entry, outcome, current, settings, Utc::now());
    }
}

/// Fold a finished read into its entry. `current`: the entry is still the
/// one the read was for (same target, listed, same listing).
/// Otherwise nothing of the read is shown — but a wait the endpoint asked
/// for still holds for the location. A stale answer (`None`) only ends the
/// read.
fn finish_read(
    entry: &mut Entry,
    outcome: ReadOutcome,
    current: bool,
    settings: &UsageLimitsSettings,
    now: DateTime<Utc>,
) {
    match outcome {
        Some((attempt, accounts)) if current => apply_read(entry, attempt, accounts, settings, now),
        Some((attempt, _)) => {
            entry.report.fetching = false;
            entry.fetch_started = None;
            keep_wait(entry, &attempt, settings, now);
        }
        None => {
            entry.report.fetching = false;
            entry.fetch_started = None;
        }
    }
}

/// One read of `target`, and — for an extension's source — the accounts
/// its answer listed; `None` for an extension's answer that came back stale
/// (`sources::extensions::read_of`).
async fn read(target: &Target) -> ReadOutcome {
    let now = Utc::now();
    let attempt = match target {
        Target::Claude(location) => sources::claude::fetch(location, now).await,
        Target::Codex(location) => sources::codex::fetch(location, now).await,
        Target::Antigravity(location) => sources::antigravity::fetch(location).await,
        Target::Kimi(location) => sources::kimi::fetch(location, now).await,
        Target::Grok(location) => sources::grok::fetch(location, now).await,
        Target::Cursor(location) => sources::cursor::fetch(location, now).await,
        Target::Gemini(location) => sources::gemini::fetch(location, now).await,
        Target::OpenCode(location) => sources::opencode::fetch(location, now).await,
        Target::Pi(location) => sources::pi::fetch(location, now).await,
        Target::Provider(target) => sources::providers::fetch(target, now).await,
        Target::Extension(ExtensionTarget(source)) => {
            let result = sources::extensions::fetch(source).await;
            return sources::extensions::read_of(source, result);
        }
    };
    Some((attempt, None))
}

/// Load the saved settings at startup, so a switch saved Off holds from the
/// first Claude session on, before anyone opens the page.
#[codeg_macros::boxed_async]
pub async fn init(conn: &sea_orm::DatabaseConnection) {
    let settings = settings::load(conn).await;
    lock().settings = Some(settings);
}

#[codeg_macros::boxed_async]
pub async fn save_settings(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    next: UsageLimitsSettings,
) -> Result<UsageLimitsSnapshot, crate::db::error::DbError> {
    let saved = settings::save(&db.conn, next).await?;
    {
        let mut state = lock();
        state.settings_epoch += 1;
        for entry in state.entries.values_mut() {
            if !saved.enabled || all_off(&entry.report.agents, &saved) {
                entry.listed = false;
            }
        }
        if !saved.enabled {
            state.agents.clear();
        }
        state.settings = Some(saved);
    }
    let snapshot = snapshot(db, data_dir).await;
    emit_event(emitter, UPDATED_EVENT, snapshot.clone());
    Ok(snapshot)
}

/// The report a Claude session's own figures go to, or `None` when they do
/// not belong to a subscription codeg reads (a key, a gateway, switched off).
pub async fn claude_binding(
    agent: AgentType,
    runtime_env: &BTreeMap<String, String>,
) -> Option<PassiveBinding> {
    {
        let state = lock();
        match &state.settings {
            Some(settings) if settings.enabled && !settings.disabled_agents.contains(&agent) => {}
            _ => return None,
        }
    }
    let env = EffectiveEnv::new(runtime_env.clone());
    let decided = ownership::decide(AgentType::ClaudeCode, &env, None, &DiskFacts::default());
    if decided != Ownership::Subscription(UsageSource::Claude) {
        return None;
    }
    let location = ClaudeLocation::from_env(&env)?;
    Some(PassiveBinding {
        agent,
        report_id: location.report_id(),
        fingerprint: sources::claude::current_fingerprint(&location).await,
    })
}

/// The report a Codex session's own figures go to, or `None` when they do not
/// belong to the ChatGPT plan codeg reads (an API key, another provider, a
/// login kept in the keyring, switched off). Decided as discovery decides the
/// configured account, on the env the process actually got, so a model
/// provider (`MODEL_PROVIDER` / `CODEX_CONFIG`) or a moved `CODEX_HOME` is
/// seen for what it is.
pub async fn codex_binding(
    agent: AgentType,
    runtime_env: &BTreeMap<String, String>,
) -> Option<PassiveBinding> {
    {
        let state = lock();
        match &state.settings {
            Some(settings) if settings.enabled && !settings.disabled_agents.contains(&agent) => {}
            _ => return None,
        }
    }
    let env = EffectiveEnv::new(runtime_env.clone());
    let facts = disk_facts(AgentType::Codex, &env).await;
    let decided = ownership::decide(AgentType::Codex, &env, None, &facts);
    if decided != Ownership::Subscription(UsageSource::Codex) {
        return None;
    }
    let location = CodexLocation::from_env(&env)?;
    Some(PassiveBinding {
        agent,
        report_id: location.report_id(),
        fingerprint: sources::codex::current_fingerprint(&location).await,
    })
}

/// A session's `SDKRateLimitInfo`, from a `usage_update` or a failed prompt.
pub fn observe_claude(
    binding: &PassiveBinding,
    conversation_id: Option<i32>,
    info: &Value,
    emitter: &EventEmitter,
) {
    let Some(window) = sources::claude::stream_window(info) else {
        return;
    };
    // A rejection is kept with the conversation that was turned away.
    let rejected =
        (info.get("status").and_then(Value::as_str) == Some("rejected")).then_some(conversation_id);
    let changed = {
        let mut state = lock();
        // Switched off since the session started — all of it, or this agent.
        if !state
            .settings
            .as_ref()
            .is_some_and(|s| s.enabled && !s.disabled_agents.contains(&binding.agent))
        {
            return;
        }
        apply_passive(&mut state, binding, window, rejected, Utc::now())
    };
    if changed {
        emit(emitter);
    }
}

/// A session's `quota/status_update` (claude-agent-acp 0.117.0+): every
/// window the adapter knows, read after each `rate_limit_event`, folded in
/// like [`observe_claude`]'s single window. No rejection is kept from it: a
/// spent window there is a state, not a turn that was turned away, which the
/// failed prompt reports on its own.
pub fn observe_claude_quota(binding: &PassiveBinding, status: &Value, emitter: &EventEmitter) {
    observe_quota(binding, sources::claude::quota_windows(status), emitter);
}

/// A Codex session's `quota/status_update` (codex-acp 2.14.0+, #865): the
/// `codex` bucket's windows and the monthly spend cap from codex's own
/// rate-limit snapshots, pushed whenever they change (each turn's
/// `account/rateLimits/updated`), folded in like Claude's. A session on
/// another provider has no binding, so its pools never reach here.
///
/// The snapshot is the account the adapter runs on *now*: a login or logout
/// while the connection is open (which rewrites `auth.json`) switches it, the
/// adapter clears its snapshot (`{pools: []}`, which changes nothing) and the
/// next push is the new account's. So the login is read again for each push
/// and must still be the one the session started on — else another account's
/// figures would land on the card of the first until its next read.
pub async fn observe_codex_quota(binding: &PassiveBinding, status: &Value, emitter: &EventEmitter) {
    let windows = sources::codex::quota_windows(status);
    if windows.is_empty() {
        return;
    }
    let location = {
        let state = lock();
        match state.entries.get(&binding.report_id).map(|e| &e.target) {
            Some(Target::Codex(location)) => location.clone(),
            // Not listed: nothing would take the figures anyway.
            _ => return,
        }
    };
    if sources::codex::current_fingerprint(&location).await != binding.fingerprint {
        return;
    }
    observe_quota(binding, windows, emitter);
}

fn observe_quota(
    binding: &PassiveBinding,
    windows: Vec<super::model::UsageWindow>,
    emitter: &EventEmitter,
) {
    if windows.is_empty() {
        return;
    }
    let changed = {
        let mut state = lock();
        if !state
            .settings
            .as_ref()
            .is_some_and(|s| s.enabled && !s.disabled_agents.contains(&binding.agent))
        {
            return;
        }
        let now = Utc::now();
        let mut changed = false;
        for window in windows {
            let Some(window) = quota_window_for_report(&state, binding, window, now) else {
                continue;
            };
            changed |= apply_passive(&mut state, binding, window, None, now);
        }
        changed
    };
    if changed {
        emit(emitter);
    }
}

/// A `quota/status_update` window as the report should take it, or `None`
/// when it would only set the report back.
///
/// * The snapshot names a model's weekly window by its display name only. The
///   usage endpoint can name the same window by an id
///   (`limits[].scope.model.id`), which [`sources::claude::parse_usage`]
///   prefers, so a window the report already holds for that model keeps its
///   id and label instead of a second row appearing beside it.
/// * The adapter re-sends its last good usage read with every changed
///   snapshot, so a window can come back older than the report's own read. A
///   window with no reset names no period to compare (`merge_window` takes it
///   as it is): it is skipped while the report's window has a reset still
///   ahead, or neither has one and the report's shows more.
fn quota_window_for_report(
    state: &State,
    binding: &PassiveBinding,
    mut window: super::model::UsageWindow,
    now: DateTime<Utc>,
) -> Option<super::model::UsageWindow> {
    let figures = state
        .entries
        .get(&binding.report_id)
        .and_then(|entry| entry.report.state.figures());
    if !window.model_scope.is_empty() {
        let known = figures.and_then(|figures| {
            figures.windows.iter().find(|known| {
                known.id.starts_with("weekly_model:") && known.model_scope == window.model_scope
            })
        });
        if let Some(known) = known {
            window.id = known.id.clone();
            window.label = known.label.clone();
            window.scope_label = known.scope_label.clone();
        }
    }
    // Stricter than the fold-back's rule: the adapter keeps an undated
    // reading (a rejection with no reset included) and resends it with every
    // changed snapshot, so here it may not even rise over a window whose
    // period is still running. A live rejection reaches the report through
    // `observe_claude`, not here.
    let known = figures.and_then(|figures| figures.windows.iter().find(|w| w.id == window.id));
    if window.resets_at.is_none()
        && known.is_some_and(|known| match known.resets_at {
            Some(reset) => reset > now,
            None => known.used_percent > window.used_percent,
        })
    {
        return None;
    }
    Some(window)
}

/// For `apply_attempt`'s fold-back: whether `incoming`, a session's reading
/// with no reset, would only set the answer's `known` row back: it shows less
/// while `known`'s period is still running, or while neither names one. A reading with a reset is left to `merge_window`, and so is one
/// that shows as much or more (a session turned away with no reset reads
/// 100 %, which must stand) or whose known period is over.
fn undated_reading_sets_back(
    known: &super::model::UsageWindow,
    incoming: &super::model::UsageWindow,
    now: DateTime<Utc>,
) -> bool {
    incoming.resets_at.is_none()
        && incoming.used_percent < known.used_percent
        && known.resets_at.is_none_or(|reset| reset > now)
}

/// A Codex location as discovery finds it, for the tests of other modules
/// (`sources::extensions`) that put a built-in report beside theirs.
#[cfg(test)]
pub(in crate::usage_limits) fn test_codex_found() -> Discovered {
    Discovered {
        id: "codex:1".into(),
        source: UsageSource::Codex,
        target: Target::Codex(CodexLocation {
            home: std::path::PathBuf::from("/h/.codex"),
            overrides: BTreeMap::new(),
        }),
        refresh: RefreshMode::Auto,
        provider_name: None,
        agents: vec![AgentType::Codex],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limits::model::{UsageWindow, WindowKind};
    use crate::usage_limits::sources::{Failure, Fetched};
    use std::path::PathBuf;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn codex_entry() -> Entry {
        Entry::new(Discovered {
            id: "codex:1".into(),
            source: UsageSource::Codex,
            target: Target::Codex(CodexLocation {
                home: PathBuf::from("/h/.codex"),
                overrides: BTreeMap::new(),
            }),
            refresh: RefreshMode::Auto,
            provider_name: None,
            agents: vec![AgentType::Codex],
        })
    }

    fn claude_entry() -> Entry {
        Entry::new(Discovered {
            id: "claude:1".into(),
            source: UsageSource::Claude,
            target: Target::Claude(ClaudeLocation {
                config_dir: PathBuf::from("/h/.claude"),
                global_config: PathBuf::from("/h/.claude.json"),
                keychain_service: "Claude Code-credentials".into(),
                keychain_account: "u".into(),
            }),
            refresh: RefreshMode::Auto,
            provider_name: None,
            agents: vec![AgentType::ClaudeCode],
        })
    }

    fn window(id: &str, used: f64) -> UsageWindow {
        UsageWindow {
            id: id.into(),
            kind: WindowKind::Session,
            label: "Session".into(),
            scope_label: None,
            used_percent: used,
            resets_at: Some(at(3600)),
            duration_mins: Some(300),
            model_scope: Vec::new(),
        }
    }

    fn ok(fingerprint: Option<&str>, used: f64) -> Attempt {
        Attempt {
            fingerprint: fingerprint.map(str::to_string),
            result: Ok(Fetched {
                figures: UsageFigures {
                    windows: vec![window("five_hour", used)],
                    ..UsageFigures::default()
                },
                account_label: Some("a@example.com".into()),
                plan_label: None,
            }),
        }
    }

    fn failed(fingerprint: Option<&str>) -> Attempt {
        Attempt {
            fingerprint: fingerprint.map(str::to_string),
            result: Err(Failure::failed("boom")),
        }
    }

    #[test]
    fn a_failure_keeps_the_last_figures_of_the_same_login() {
        let settings = UsageLimitsSettings::default();
        let mut entry = codex_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        apply_attempt(&mut entry, failed(Some("acc")), &settings, at(700));
        match &entry.report.state {
            UsageState::Unavailable {
                last: Some(last), ..
            } => {
                assert_eq!(last.windows[0].used_percent, 40.0)
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(entry.report.retry_at, Some(at(730)));
    }

    #[test]
    fn another_login_drops_the_old_figures() {
        let settings = UsageLimitsSettings::default();
        let mut entry = codex_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        apply_attempt(&mut entry, failed(Some("other")), &settings, at(700));
        assert!(matches!(
            entry.report.state,
            UsageState::Unavailable { last: None, .. }
        ));
        assert_eq!(entry.report.account_label, None);
    }

    #[test]
    fn an_invisible_login_keeps_nothing_on_failure() {
        let settings = UsageLimitsSettings::default();
        let mut entry = codex_entry();
        apply_attempt(&mut entry, ok(None, 40.0), &settings, at(0));
        assert!(matches!(entry.report.state, UsageState::Available(_)));
        apply_attempt(&mut entry, failed(None), &settings, at(700));
        assert!(matches!(
            entry.report.state,
            UsageState::Unavailable { last: None, .. }
        ));
    }

    #[test]
    fn a_claude_429_waits_on_the_ladder_and_says_until_when() {
        let settings = UsageLimitsSettings::default();
        let mut entry = claude_entry();
        let attempt = Attempt {
            fingerprint: Some("acc".into()),
            result: Err(Failure {
                problem: UsageProblem::Failed {
                    message: "rate limited".into(),
                },
                retry_after_secs: 0,
                claude_rate_limited: true,
            }),
        };
        apply_attempt(&mut entry, attempt, &settings, at(0));
        assert_eq!(entry.report.retry_at, Some(at(300)));
        match &entry.report.state {
            UsageState::Unavailable {
                problem: UsageProblem::RateLimited { until },
                ..
            } => assert_eq!(*until, at(300)),
            other => panic!("{other:?}"),
        }
        // Even a manual refresh waits.
        assert!(!due(&entry, &settings, at(299), true));
        assert!(due(&entry, &settings, at(300), true));
    }

    #[test]
    fn manual_refresh_skips_the_schedule_but_not_the_minimum_interval() {
        let settings = UsageLimitsSettings::default();
        let mut entry = codex_entry();
        entry.gate.started(at(0));
        apply_attempt(&mut entry, ok(Some("acc"), 1.0), &settings, at(0));
        assert!(!due(&entry, &settings, at(30), true));
        assert!(due(&entry, &settings, at(60), true));
        assert!(!due(&entry, &settings, at(60), false));
        assert!(due(&entry, &settings, at(600), false));
        // Claude: five minutes apart at least, fifteen on the schedule.
        let mut claude = claude_entry();
        claude.gate.started(at(0));
        apply_attempt(&mut claude, ok(Some("acc"), 1.0), &settings, at(0));
        assert!(!due(&claude, &settings, at(120), true));
        assert!(due(&claude, &settings, at(300), true));
        assert!(!due(&claude, &settings, at(600), false));
        assert!(due(&claude, &settings, at(900), false));
    }

    #[test]
    fn the_snapshot_says_when_a_location_may_be_read_again() {
        let mut state = State::default();
        let fresh = codex_entry();
        let mut codex = codex_entry();
        codex.report.id = "codex:2".into();
        codex.gate.started(at(0));
        let mut claude = claude_entry();
        claude.gate.started(at(0));
        state.entries.insert("codex:1".into(), fresh);
        state.entries.insert("codex:2".into(), codex);
        state.entries.insert("claude:1".into(), claude);
        let snapshot = snapshot_of(&mut state);
        let next = |id: &str| {
            snapshot
                .reports
                .iter()
                .find(|report| report.id == id)
                .unwrap()
                .next_read_at
        };
        // Never read: nothing to wait for.
        assert_eq!(next("codex:1"), None);
        // The minimum interval after the last read, per source.
        assert_eq!(next("codex:2"), Some(at(60)));
        assert_eq!(next("claude:1"), Some(at(300)));
    }

    #[test]
    fn a_manual_source_is_read_only_when_asked() {
        let settings = UsageLimitsSettings::default();
        let mut entry = codex_entry();
        entry.report.refresh = RefreshMode::Manual;
        assert!(!due(&entry, &settings, at(0), false));
        assert!(due(&entry, &settings, at(0), true));
    }

    #[test]
    fn session_figures_join_only_their_own_login() {
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(
            &mut entry,
            ok(Some("acc"), 40.0),
            &UsageLimitsSettings::default(),
            at(0),
        );
        state.entries.insert("claude:1".into(), entry);
        let ours = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let theirs = PassiveBinding {
            fingerprint: Some("other".into()),
            ..ours.clone()
        };
        assert!(!apply_passive(
            &mut state,
            &theirs,
            window("five_hour", 90.0),
            None,
            at(10)
        ));
        assert!(apply_passive(
            &mut state,
            &ours,
            window("five_hour", 90.0),
            None,
            at(10)
        ));
        let report = &state.entries["claude:1"].report;
        assert_eq!(
            report.state.figures().unwrap().windows[0].used_percent,
            90.0
        );
        assert_eq!(report.live_at, Some(at(10)));
    }

    #[test]
    fn before_the_page_lists_a_location_only_rejections_wait() {
        let mut state = State::default();
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        // Figures from a login no read has named: not kept.
        assert!(!apply_passive(
            &mut state,
            &binding,
            window("five_hour", 70.0),
            None,
            at(5)
        ));
        assert!(apply_passive(
            &mut state,
            &binding,
            window("five_hour", 100.0),
            Some(Some(1)),
            at(6)
        ));
        let entry = claude_entry();
        sync_entries(&mut state, vec![found_of(&entry)]);
        let entry = &state.entries["claude:1"];
        assert_eq!(entry.fingerprint, None);
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert_eq!(entry.report.rejections.len(), 1);
        assert!(state.stash.is_empty());
    }

    fn found_of(entry: &Entry) -> Discovered {
        Discovered {
            id: entry.report.id.clone(),
            source: entry.report.source,
            target: entry.target.clone(),
            refresh: entry.report.refresh,
            provider_name: entry.report.provider_name.clone(),
            agents: entry.report.agents.clone(),
        }
    }

    #[test]
    fn a_location_switched_off_and_on_keeps_its_wait_and_its_read() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = codex_entry();
        let found = found_of(&entry);
        entry.gate.started(at(0));
        entry.report.fetching = true;
        state.entries.insert("codex:1".into(), entry);
        sync_entries(&mut state, Vec::new());
        let mut snap = State::default();
        std::mem::swap(&mut snap, &mut state);
        assert!(snapshot_of(&mut snap).reports.is_empty());
        std::mem::swap(&mut snap, &mut state);
        sync_entries(&mut state, vec![found]);
        let entry = &state.entries["codex:1"];
        assert!(entry.listed);
        // Still reading: no second app-server for the same home.
        assert!(!due(entry, &settings, at(600), true));
    }

    #[test]
    fn another_provider_key_forgets_the_old_balance() {
        let target = |key: &str| ProviderTarget {
            source: UsageSource::DeepSeek,
            provider_id: 1,
            provider_name: "DS".into(),
            host: "api.deepseek.com".into(),
            api_key: key.into(),
        };
        let mut entry = codex_entry();
        entry.target = Target::Provider(target("k1"));
        apply_attempt(
            &mut entry,
            ok(Some("k1"), 10.0),
            &UsageLimitsSettings::default(),
            at(0),
        );
        let mut found = found_of(&entry);
        found.target = Target::Provider(target("k2"));
        let mut state = State::default();
        state.entries.insert("codex:1".into(), entry);
        sync_entries(&mut state, vec![found]);
        let entry = &state.entries["codex:1"];
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert_eq!(entry.fingerprint, None);
    }

    #[test]
    fn a_read_does_not_erase_what_a_session_reported_meanwhile() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        entry.fetch_started = Some(at(100));
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let mut weekly = window("weekly", 30.0);
        weekly.kind = WindowKind::Weekly;
        assert!(apply_passive(
            &mut state,
            &binding,
            window("five_hour", 100.0),
            Some(Some(1)),
            at(110)
        ));
        assert!(apply_passive(&mut state, &binding, weekly, None, at(110)));
        let entry = state.entries.get_mut("claude:1").unwrap();
        assert_eq!(
            entry
                .report
                .rejections
                .last()
                .map(|hit| hit.window_id.as_str()),
            Some("five_hour")
        );
        // The answer was taken before the session hit the limit.
        apply_attempt(entry, ok(Some("acc"), 70.0), &settings, at(120));
        let windows = &entry.report.state.figures().unwrap().windows;
        assert_eq!(windows[0].used_percent, 100.0);
        assert!(windows.iter().any(|w| w.id == "weekly"));
    }

    /// A `quota/status_update` names a model's weekly window by its display
    /// name; a window the usage endpoint gave an id keeps that id, so the
    /// snapshot updates it rather than adding a second Fable row.
    #[test]
    fn a_quota_snapshot_updates_the_model_window_the_report_already_has() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        if let UsageState::Available(figures) = &mut entry.report.state {
            figures.windows.push(UsageWindow {
                id: "weekly_model:claude_fable_5".into(),
                kind: WindowKind::Weekly,
                label: "Weekly · Fable 5".into(),
                scope_label: Some("Fable 5".into()),
                used_percent: 20.0,
                resets_at: Some(at(7200)),
                duration_mins: Some(10_080),
                model_scope: vec!["fable".into()],
            });
        }
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let snapshot = serde_json::json!({"pools": [
            {"poolId": "seven_day_fable", "label": "Fable weekly", "state": "available",
             "meters": [{"meterId": "seven_day", "usedPercent": 35.5,
                         "resetsAt": at(7200).to_rfc3339()}]},
            {"poolId": "seven_day_haiku", "label": "Haiku weekly", "state": "available",
             "meters": [{"meterId": "seven_day", "usedPercent": 5}]}
        ]});
        for window in sources::claude::quota_windows(&snapshot) {
            let window = quota_window_for_report(&state, &binding, window, at(100)).unwrap();
            assert!(apply_passive(&mut state, &binding, window, None, at(100)));
        }
        let entry = &state.entries["claude:1"];
        assert!(entry.report.rejections.is_empty());
        let windows = &entry.report.state.figures().unwrap().windows;
        let fable: Vec<_> = windows
            .iter()
            .filter(|w| w.model_scope == ["fable"])
            .collect();
        assert_eq!(fable.len(), 1);
        assert_eq!(fable[0].id, "weekly_model:claude_fable_5");
        assert_eq!(fable[0].label, "Weekly · Fable 5");
        assert_eq!(fable[0].used_percent, 35.5);
        // A model the report had no window for is added under its own id.
        assert!(windows.iter().any(|w| w.id == "weekly_model:haiku"));
    }

    /// A Codex session's `quota/status_update` (codex-acp 2.14.0+) moves the
    /// windows its login's read put on the card and adds the spend cap; a
    /// session of another ChatGPT login changes nothing.
    #[test]
    fn a_codex_quota_push_updates_its_logins_card() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = codex_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        state.entries.insert("codex:1".into(), entry);
        let push = serde_json::json!({"pools": [
            {"poolId": "codex", "state": "available", "meters": [
                {"meterId": "primary", "usedPercent": 55, "window": "PT5H",
                 "resetsAt": at(3600).to_rfc3339()},
                {"meterId": "secondary", "usedPercent": 12, "window": "P7D",
                 "resetsAt": at(86_400).to_rfc3339()}
            ]},
            {"poolId": "credits", "label": "Credits", "meters": [
                {"meterId": "spend_cap", "window": "P1M", "unit": "USD",
                 "used": 30, "limit": 120}
            ]}
        ]});
        let fold = |state: &mut State, binding: &PassiveBinding| {
            let mut changed = false;
            for window in sources::codex::quota_windows(&push) {
                if let Some(window) = quota_window_for_report(state, binding, window, at(100)) {
                    changed |= apply_passive(state, binding, window, None, at(100));
                }
            }
            changed
        };
        let other = PassiveBinding {
            agent: AgentType::Codex,
            report_id: "codex:1".into(),
            fingerprint: Some("someone-else".into()),
        };
        assert!(!fold(&mut state, &other));
        let binding = PassiveBinding {
            fingerprint: Some("acc".into()),
            ..other
        };
        assert!(fold(&mut state, &binding));
        let entry = &state.entries["codex:1"];
        assert!(entry.report.rejections.is_empty());
        let mut seen: Vec<(String, f64)> = entry
            .report
            .state
            .figures()
            .unwrap()
            .windows
            .iter()
            .map(|w| (w.id.clone(), w.used_percent))
            .collect();
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            seen,
            [
                ("five_hour".to_string(), 55.0),
                ("monthly_spend".to_string(), 25.0),
                ("weekly".to_string(), 12.0)
            ]
        );
    }

    /// The adapter re-sends its last good usage read with every changed
    /// snapshot. A window there with no reset (a model's 0 % before its week
    /// starts) must not wipe the report's newer figure and reset.
    #[test]
    fn a_resent_quota_window_without_a_reset_does_not_set_the_report_back() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        if let UsageState::Available(figures) = &mut entry.report.state {
            figures.windows.push(UsageWindow {
                id: "weekly_model:fable".into(),
                kind: WindowKind::Weekly,
                label: "Weekly · Fable".into(),
                scope_label: Some("Fable".into()),
                used_percent: 62.0,
                resets_at: Some(at(7200)),
                duration_mins: Some(10_080),
                model_scope: vec!["fable".into()],
            });
        }
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let stale = sources::claude::quota_windows(&serde_json::json!({"pools": [
            {"poolId": "seven_day_fable", "label": "Fable weekly", "state": "available",
             "meters": [{"meterId": "seven_day", "usedPercent": 0}]}
        ]}));
        assert_eq!(stale.len(), 1);
        assert!(quota_window_for_report(&state, &binding, stale[0].clone(), at(100)).is_none());
        // Nor does a resent undated rejection over a window whose period runs.
        let mut spent = stale[0].clone();
        spent.used_percent = 100.0;
        assert!(quota_window_for_report(&state, &binding, spent, at(100)).is_none());
        // A window the report does not have yet is taken, reset or not.
        let fresh = sources::claude::quota_windows(&serde_json::json!({"pools": [
            {"poolId": "seven_day_haiku", "label": "Haiku weekly", "state": "available",
             "meters": [{"meterId": "seven_day", "usedPercent": 0}]}
        ]}));
        assert!(quota_window_for_report(&state, &binding, fresh[0].clone(), at(100)).is_some());
        // Once the report's week is over, the reading stands, even at 0 %:
        // a spent window that expired must not stay spent.
        assert!(quota_window_for_report(&state, &binding, stale[0].clone(), at(9000)).is_some());
    }

    /// A read that was out while a session reported folds back only the
    /// windows the session named: the previous spend figure (no reset) does
    /// not replace the fresh one, and a model window the session named by its
    /// display name lands on the answer's own row for that model.
    #[test]
    fn an_overlapping_read_folds_back_only_the_windows_a_session_named() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        let spend = |used: f64| UsageWindow {
            id: "monthly_spend".into(),
            kind: WindowKind::Monthly,
            label: "Monthly spend".into(),
            scope_label: None,
            used_percent: used,
            resets_at: None,
            duration_mins: Some(43_200),
            model_scope: Vec::new(),
        };
        let mut first = ok(Some("acc"), 40.0);
        if let Ok(fetched) = &mut first.result {
            fetched.figures.windows.push(spend(10.0));
        }
        apply_attempt(&mut entry, first, &settings, at(0));
        entry.fetch_started = Some(at(100));
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let snapshot = serde_json::json!({"pools": [
            {"poolId": "plan", "label": "Plan usage", "state": "available",
             "meters": [{"meterId": "five_hour", "usedPercent": 55,
                         "resetsAt": at(3600).to_rfc3339()}]},
            {"poolId": "seven_day_fable", "label": "Fable weekly", "state": "available",
             "meters": [{"meterId": "seven_day", "usedPercent": 30,
                         "resetsAt": at(7200).to_rfc3339()}]}
        ]});
        for window in sources::claude::quota_windows(&snapshot) {
            let window = quota_window_for_report(&state, &binding, window, at(110)).unwrap();
            assert!(apply_passive(&mut state, &binding, window, None, at(110)));
        }
        let entry = state.entries.get_mut("claude:1").unwrap();
        // The answer, taken before the snapshot: more spent, and the Fable row
        // under the id the endpoint gives it.
        let mut answer = ok(Some("acc"), 50.0);
        if let Ok(fetched) = &mut answer.result {
            fetched.figures.windows.push(spend(25.0));
            fetched.figures.windows.push(UsageWindow {
                id: "weekly_model:claude_fable_5".into(),
                kind: WindowKind::Weekly,
                label: "Weekly · Fable 5".into(),
                scope_label: Some("Fable 5".into()),
                used_percent: 20.0,
                resets_at: Some(at(7200)),
                duration_mins: Some(10_080),
                model_scope: vec!["fable".into()],
            });
        }
        apply_attempt(entry, answer, &settings, at(120));
        let windows = &entry.report.state.figures().unwrap().windows;
        let by_id = |id: &str| windows.iter().find(|w| w.id == id).map(|w| w.used_percent);
        assert_eq!(by_id("five_hour"), Some(55.0));
        assert_eq!(by_id("monthly_spend"), Some(25.0));
        assert_eq!(by_id("weekly_model:claude_fable_5"), Some(30.0));
        assert_eq!(by_id("weekly_model:fable"), None);
    }

    /// A model window the report did not have, pushed with no reset while a
    /// read was out, does not undo the answer's dated figure for that model
    /// once both land on the answer's id.
    #[test]
    fn an_undated_pushed_window_does_not_undo_the_answers_dated_one() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        entry.fetch_started = Some(at(100));
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let cached = sources::claude::quota_windows(&serde_json::json!({"pools": [
            {"poolId": "seven_day_fable", "label": "Fable weekly", "state": "available",
             "meters": [{"meterId": "seven_day", "usedPercent": 0}]}
        ]}));
        let window = quota_window_for_report(&state, &binding, cached[0].clone(), at(110)).unwrap();
        assert!(apply_passive(&mut state, &binding, window, None, at(110)));
        let entry = state.entries.get_mut("claude:1").unwrap();
        let mut answer = ok(Some("acc"), 50.0);
        if let Ok(fetched) = &mut answer.result {
            fetched.figures.windows.push(UsageWindow {
                id: "weekly_model:claude_fable_5".into(),
                kind: WindowKind::Weekly,
                label: "Weekly · Fable 5".into(),
                scope_label: Some("Fable 5".into()),
                used_percent: 62.0,
                resets_at: Some(at(7200)),
                duration_mins: Some(10_080),
                model_scope: vec!["fable".into()],
            });
        }
        apply_attempt(entry, answer, &settings, at(120));
        let windows = &entry.report.state.figures().unwrap().windows;
        let fable: Vec<_> = windows
            .iter()
            .filter(|w| w.model_scope == ["fable"])
            .collect();
        assert_eq!(fable.len(), 1);
        assert_eq!(fable[0].id, "weekly_model:claude_fable_5");
        assert_eq!(fable[0].used_percent, 62.0);
        assert_eq!(fable[0].resets_at, Some(at(7200)));
    }

    /// A session turned away with no reset reads 100 % undated. A read that
    /// sampled the window before the rejection and lands after it does not
    /// put the window back to "available".
    #[test]
    fn a_rejection_while_a_read_was_out_outlives_the_answer() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        entry.fetch_started = Some(at(100));
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        let rejected = sources::claude::stream_window(
            &serde_json::json!({"status": "rejected", "rateLimitType": "five_hour"}),
        )
        .unwrap();
        assert!(rejected.resets_at.is_none());
        assert!(apply_passive(
            &mut state,
            &binding,
            rejected,
            Some(Some(1)),
            at(110)
        ));
        let entry = state.entries.get_mut("claude:1").unwrap();
        apply_attempt(entry, ok(Some("acc"), 62.0), &settings, at(120));
        let windows = &entry.report.state.figures().unwrap().windows;
        assert_eq!(
            windows
                .iter()
                .find(|w| w.id == "five_hour")
                .map(|w| w.used_percent),
            Some(100.0)
        );
    }

    #[test]
    fn a_repeated_session_reading_still_outranks_a_late_answer() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        state.entries.insert("claude:1".into(), entry);
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        assert!(apply_passive(
            &mut state,
            &binding,
            window("five_hour", 100.0),
            None,
            at(50)
        ));
        state.entries.get_mut("claude:1").unwrap().fetch_started = Some(at(100));
        // The same reading again: nothing changes, but it is news.
        assert!(!apply_passive(
            &mut state,
            &binding,
            window("five_hour", 100.0),
            None,
            at(110)
        ));
        let entry = state.entries.get_mut("claude:1").unwrap();
        apply_attempt(entry, ok(Some("acc"), 70.0), &settings, at(120));
        assert_eq!(
            entry.report.state.figures().unwrap().windows[0].used_percent,
            100.0
        );
    }

    #[test]
    fn a_location_back_from_off_starts_over() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = codex_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        let found = found_of(&entry);
        state.entries.insert("codex:1".into(), entry);
        sync_entries(&mut state, Vec::new());
        sync_entries(&mut state, vec![found]);
        let entry = &state.entries["codex:1"];
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert_eq!(entry.report.succeeded_at, None);
    }

    #[test]
    fn rejections_keep_the_latest_few() {
        let mut state = State::default();
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("acc".into()),
        };
        for i in 0..(REJECTIONS_KEPT as i64 + 3) {
            apply_passive(
                &mut state,
                &binding,
                window("five_hour", 100.0),
                Some(Some(1)),
                at(i),
            );
        }
        let entry = claude_entry();
        sync_entries(&mut state, vec![found_of(&entry)]);
        let rejections = &state.entries["claude:1"].report.rejections;
        assert_eq!(rejections.len(), REJECTIONS_KEPT);
        assert_eq!(
            rejections.last().unwrap().at,
            at(REJECTIONS_KEPT as i64 + 2)
        );
    }

    #[test]
    fn a_report_whose_agents_are_all_off_is_not_read() {
        let settings = UsageLimitsSettings {
            disabled_agents: vec![AgentType::Codex],
            ..UsageLimitsSettings::default()
        };
        assert!(all_off(&[AgentType::Codex], &settings));
        assert!(!all_off(&[AgentType::Codex, AgentType::Pi], &settings));
        assert!(!all_off(&[], &settings));
    }

    #[test]
    fn a_routine_rediscovery_keeps_what_was_read() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = codex_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        let found = found_of(&entry);
        state.entries.insert("codex:1".into(), entry);
        sync_entries(&mut state, vec![found.clone()]);
        sync_entries(&mut state, vec![found]);
        let entry = &state.entries["codex:1"];
        assert!(matches!(entry.report.state, UsageState::Available(_)));
        assert_eq!(entry.listing, 0);
    }

    #[test]
    fn a_dropped_read_still_leaves_its_wait() {
        let settings = UsageLimitsSettings::default();
        let mut entry = claude_entry();
        let attempt = Attempt {
            fingerprint: Some("b".into()),
            result: Err(Failure {
                problem: UsageProblem::Failed {
                    message: "the sign-in changed during the read".into(),
                },
                retry_after_secs: 1800,
                claude_rate_limited: true,
            }),
        };
        keep_wait(&mut entry, &attempt, &settings, at(0));
        assert_eq!(entry.report.retry_at, Some(at(1800)));
        assert!(!due(&entry, &settings, at(300), true));
    }

    #[test]
    fn another_keychain_account_forgets_the_old_figures() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        let mut found = found_of(&entry);
        if let Target::Claude(location) = &mut found.target {
            location.keychain_account = "someone-else".into();
        }
        state.entries.insert("claude:1".into(), entry);
        sync_entries(&mut state, vec![found]);
        let entry = &state.entries["claude:1"];
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert_eq!(entry.report.succeeded_at, None);
    }

    #[test]
    fn a_report_without_a_known_login_takes_no_session_figures() {
        let mut state = State::default();
        state.entries.insert("claude:1".into(), claude_entry());
        let binding = PassiveBinding {
            agent: AgentType::ClaudeCode,
            report_id: "claude:1".into(),
            fingerprint: Some("x".into()),
        };
        assert!(!apply_passive(
            &mut state,
            &binding,
            window("five_hour", 90.0),
            None,
            at(0)
        ));
        let unknown = PassiveBinding {
            fingerprint: None,
            ..binding
        };
        assert!(!apply_passive(
            &mut state,
            &unknown,
            window("five_hour", 90.0),
            None,
            at(0)
        ));
        assert_eq!(
            state.entries["claude:1"].report.state,
            UsageState::NotFetched
        );
    }

    fn extension_source(title: &str) -> ExtensionUsageSourceRef {
        ExtensionUsageSourceRef {
            instance: codeg_extension::testing::instance("acme.usage"),
            id: "acme".into(),
            title: codeg_extension::LocalizedText::new([("en", title)]).unwrap(),
        }
    }

    #[test]
    fn extension_sources_are_read_whatever_agents_are_switched_off() {
        let settings = UsageLimitsSettings {
            disabled_agents: vec![AgentType::Codex, AgentType::ClaudeCode],
            ..UsageLimitsSettings::default()
        };
        let mut state = State::default();
        sync_entries(
            &mut state,
            extension_discovered(vec![extension_source("Acme AI")]),
        );
        let entry = &state.entries["ext:acme.usage:acme"];
        assert!(entry.report.agents.is_empty());
        assert!(!all_off(&entry.report.agents, &settings));
        assert!(due(entry, &settings, at(0), false));
        // Not Claude's budget: a minute apart at least.
        assert_eq!(min_interval(&entry.target), Duration::seconds(60));
    }

    #[test]
    fn an_extension_source_renamed_keeps_its_figures() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        sync_entries(
            &mut state,
            extension_discovered(vec![extension_source("Acme AI")]),
        );
        let entry = state.entries.get_mut("ext:acme.usage:acme").unwrap();
        let (attempt, accounts) = sources::extensions::read_of(
            &extension_source("Acme AI"),
            Ok(codeg_extension::mounts::UsageReportResult {
                accounts: vec![codeg_extension::mounts::ExtensionUsageAccount {
                    id: "team".into(),
                    label: "Team".into(),
                    plan: None,
                    windows: Vec::new(),
                    balances: Vec::new(),
                }],
            }),
        )
        .expect("not stale");
        apply_read(entry, attempt, accounts, &settings, at(0));
        sync_entries(
            &mut state,
            extension_discovered(vec![extension_source("Acme")]),
        );
        let entry = &state.entries["ext:acme.usage:acme"];
        assert!(matches!(entry.report.state, UsageState::Available(_)));
        assert_eq!(entry.extension_accounts.len(), 1);
        assert_eq!(entry.report.provider_name.as_deref(), Some("Acme"));
        // Gone with the extension, then back: it starts over.
        sync_entries(&mut state, Vec::new());
        sync_entries(
            &mut state,
            extension_discovered(vec![extension_source("Acme")]),
        );
        let entry = &state.entries["ext:acme.usage:acme"];
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert!(entry.extension_accounts.is_empty());
    }

    #[test]
    fn a_stale_or_unoffered_extension_answer_changes_nothing_but_the_read() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        sync_entries(
            &mut state,
            extension_discovered(vec![extension_source("Acme AI")]),
        );
        let entry = state.entries.get_mut("ext:acme.usage:acme").unwrap();
        let answer = || {
            sources::extensions::read_of(
                &extension_source("Acme AI"),
                Ok(codeg_extension::mounts::UsageReportResult::default()),
            )
        };
        // Stale: the read ends, nothing else.
        entry.report.fetching = true;
        finish_read(entry, None, true, &settings, at(0));
        assert!(!entry.report.fetching);
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert_eq!(entry.report.checked_at, None);
        // Not the entry's read any more: dropped the same way.
        entry.report.fetching = true;
        finish_read(entry, answer(), false, &settings, at(10));
        assert!(!entry.report.fetching);
        assert_eq!(entry.report.state, UsageState::NotFetched);
        // Offered and current: applied.
        finish_read(entry, answer(), true, &settings, at(20));
        assert!(matches!(entry.report.state, UsageState::Available(_)));
        assert_eq!(entry.report.succeeded_at, Some(at(20)));
    }
}
