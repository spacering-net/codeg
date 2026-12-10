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
/// Activity-triggered sources (Antigravity) read at most once every 5 minutes
/// across turns so rapid follow-ups do not hammer the CLI.
const ACTIVITY_MIN_INTERVAL_MINS: i64 = 5;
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
    /// When a session of this login last reported, changed figures or not.
    passive_at: Option<DateTime<Utc>>,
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
            passive_at: None,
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
        self.passive_at = None;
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
            || custom_usage_family(agent).is_some();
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

/// Official npm version/tag token validator (mirrors
/// `reported_usage::PromptUsageMode::for_distribution`): rejects npm aliases,
/// URLs, and arbitrary package suffixes.
fn is_version_or_tag(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-+^~*".contains(&c))
}

fn matches_official_npm_package(package: &str, canonical: &str) -> bool {
    package == canonical
        || package
            .strip_prefix(canonical)
            .and_then(|suffix| suffix.strip_prefix('@'))
            .is_some_and(is_version_or_tag)
}

/// Built-in family whose official distribution a custom ACP agent runs, so
/// isolated multi-account slots (e.g. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
/// `GROK_HOME`, `GEMINI_CLI_HOME`, `OPENCODE_CONFIG_DIR`) get their own usage
/// reports with the same ownership rules as the built-in agent.
fn custom_usage_family_for_distribution(
    agent: AgentType,
    distribution: &crate::acp::registry::AgentDistribution,
) -> Option<AgentType> {
    if !matches!(agent, AgentType::Custom(_)) {
        return None;
    }
    if crate::acp::reported_usage::PromptUsageMode::for_distribution(agent, distribution)
        != crate::acp::reported_usage::PromptUsageMode::Unsupported
    {
        return Some(AgentType::ClaudeCode);
    }
    let crate::acp::registry::AgentDistribution::Npx {
        package,
        cmd,
        version,
        ..
    } = distribution
    else {
        return None;
    };
    if !is_version_or_tag(version) {
        return None;
    }
    if *cmd == "codex-acp"
        && (matches_official_npm_package(package, "@agentclientprotocol/codex-acp")
            || matches_official_npm_package(package, "@zed-industries/codex-acp"))
    {
        return Some(AgentType::Codex);
    }
    if *cmd == "grok" && matches_official_npm_package(package, "@xai-official/grok") {
        return Some(AgentType::Grok);
    }
    if *cmd == "gemini" && matches_official_npm_package(package, "@google/gemini-cli") {
        return Some(AgentType::Gemini);
    }
    if *cmd == "opencode" && matches_official_npm_package(package, "opencode-ai") {
        return Some(AgentType::OpenCode);
    }
    None
}

fn custom_usage_family(agent: AgentType) -> Option<AgentType> {
    if !matches!(agent, AgentType::Custom(_)) {
        return None;
    }
    custom_usage_family_for_distribution(
        agent,
        &crate::acp::registry::get_agent_meta(agent).distribution,
    )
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
    // Merge the agent's registry / custom-spec distribution env beneath
    // `runtime_env`, matching the spawn path (`connection::merge_agent_env`),
    // so custom isolated slots expose `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, etc.
    let effective_overrides =
        crate::acp::connection::effective_agent_env_overrides(agent, &runtime_env);
    let env = EffectiveEnv::new(effective_overrides);
    let as_agent = custom_usage_family(agent).unwrap_or(agent);
    let binding = binding_view(db, agent, setting).await;
    let disk = disk_facts(as_agent, &env).await;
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
                        RefreshMode::OnActivity,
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
    if entry.report.refresh == RefreshMode::OnActivity {
        // Seed once on first look in this process run; later automatic reads
        // happen only on real agent activity (`note_activity`), never on idle
        // ticks.
        return entry.report.checked_at.is_none();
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
            // A session reported while the read was out: its figures are
            // newer than the answer's. Fold them back in — same period only
            // rises, a later period wins — rather than let the answer erase
            // them.
            let reported_since = match (entry.passive_at, started) {
                (Some(live), Some(started)) => live >= started,
                _ => false,
            };
            if reported_since {
                if let Some(previous) = entry.report.state.figures() {
                    for window in previous.windows.clone() {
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
    // Defense-in-depth location guard: refuse to attach either rejections or
    // live figures if the binding's resolved config dir disagrees with the
    // target report's own location.
    if let (Target::Claude(location), Some(bound_dir)) =
        (&entry.target, binding.location_key.as_deref())
    {
        if location.config_dir.as_path() != std::path::Path::new(bound_dir) {
            return false;
        }
    }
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
    entry.passive_at = Some(now);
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

/// A turn just finished on `agent`: refresh any listed [`RefreshMode::OnActivity`]
/// report for that agent (such as Antigravity) once the activity cooldown has
/// elapsed, without polling while the agent is idle.
pub fn note_activity(agent: AgentType, emitter: &EventEmitter) {
    let now = Utc::now();
    let (settings, started): (UsageLimitsSettings, Vec<(String, Target, u64)>) = {
        let mut state = lock();
        let Some(settings) = state.settings.clone() else {
            return;
        };
        if !settings.enabled || settings.disabled_agents.contains(&agent) {
            return;
        }
        let mut started = Vec::new();
        for (id, entry) in state.entries.iter_mut() {
            if !entry.listed
                || entry.report.fetching
                || entry.report.refresh != RefreshMode::OnActivity
                || !entry.report.agents.contains(&agent)
                || all_off(&entry.report.agents, &settings)
                || !entry
                    .gate
                    .may_attempt(now, Duration::minutes(ACTIVITY_MIN_INTERVAL_MINS))
            {
                continue;
            }
            entry.gate.started(now);
            entry.fetch_started = Some(now);
            entry.report.fetching = true;
            started.push((id.clone(), entry.target.clone(), entry.listing));
        }
        (settings, started)
    };
    if started.is_empty() {
        return;
    }
    emit(emitter);
    for (id, target, listing) in started {
        let emitter = emitter.clone();
        let settings = settings.clone();
        tokio::spawn(async move {
            let outcome = read(&target).await;
            fold_read(&id, &target, listing, outcome, &settings);
            emit(&emitter);
        });
    }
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
        location_key: Some(location.config_dir.to_string_lossy().into_owned()),
        fingerprint: sources::claude::current_fingerprint(&location).await,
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
            location_key: Some("/h/.claude".into()),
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
            location_key: Some("/h/.claude".into()),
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
            location_key: Some("/h/.claude".into()),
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
            location_key: Some("/h/.claude".into()),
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
            location_key: Some("/h/.claude".into()),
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
            location_key: Some("/h/.claude".into()),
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

    #[test]
    fn on_activity_source_seeds_once_then_waits_for_activity_or_manual_refresh() {
        let settings = UsageLimitsSettings::default();
        let mut entry = codex_entry();
        entry.report.refresh = RefreshMode::OnActivity;
        // First look: due once even when `manual == false`.
        assert!(due(&entry, &settings, at(0), false));
        entry.gate.started(at(0));
        apply_attempt(&mut entry, ok(Some("acc"), 20.0), &settings, at(0));
        // After the seed read, idle ticks never poll again.
        assert!(!due(&entry, &settings, at(3600), false));
        // Manual refresh still obeys the 60s minimum interval.
        assert!(!due(&entry, &settings, at(30), true));
        assert!(due(&entry, &settings, at(60), true));
    }

    #[test]
    fn passive_updates_and_rejections_refuse_a_mismatched_location_key() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        state.entries.insert("claude:1".into(), entry);
        let wrong_home = PassiveBinding {
            agent: AgentType::Custom("claude-code-2"),
            report_id: "claude:1".into(),
            location_key: Some("/h/.claude-2".into()),
            fingerprint: Some("acc".into()),
        };
        assert!(!apply_passive(
            &mut state,
            &wrong_home,
            window("five_hour", 100.0),
            Some(Some(7)),
            at(10)
        ));
        let report = &state.entries["claude:1"].report;
        assert_eq!(
            report.state.figures().unwrap().windows[0].used_percent,
            40.0
        );
        assert!(report.rejections.is_empty());
    }

    #[test]
    fn custom_usage_family_matches_only_official_distributions() {
        use crate::acp::registry::AgentDistribution;
        let npx = |package: &'static str, cmd: &'static str, version: &'static str| {
            AgentDistribution::Npx {
                package,
                cmd,
                version,
                args: &[],
                env: &[],
                node_required: None,
            }
        };
        let slot = AgentType::Custom("slot-2");
        assert_eq!(
            custom_usage_family_for_distribution(
                slot,
                &npx(
                    "@agentclientprotocol/claude-agent-acp@0.115.1",
                    "claude-agent-acp",
                    "custom"
                )
            ),
            Some(AgentType::ClaudeCode)
        );
        assert_eq!(
            custom_usage_family_for_distribution(
                slot,
                &npx(
                    "@agentclientprotocol/codex-acp@1.1.9",
                    "codex-acp",
                    "custom"
                )
            ),
            Some(AgentType::Codex)
        );
        assert_eq!(
            custom_usage_family_for_distribution(
                slot,
                &npx("@zed-industries/codex-acp@0.9.0", "codex-acp", "0.9.0")
            ),
            Some(AgentType::Codex)
        );
        assert_eq!(
            custom_usage_family_for_distribution(
                slot,
                &npx("@xai-official/grok@1.0.4", "grok", "custom")
            ),
            Some(AgentType::Grok)
        );
        assert_eq!(
            custom_usage_family_for_distribution(
                slot,
                &npx("@google/gemini-cli@0.55.1", "gemini", "custom")
            ),
            Some(AgentType::Gemini)
        );
        assert_eq!(
            custom_usage_family_for_distribution(
                slot,
                &npx("opencode-ai@2.4.6", "opencode", "custom")
            ),
            Some(AgentType::OpenCode)
        );
        // Reject forks, aliases, and mismatched commands.
        for bad in [
            npx("@example/codex-acp", "codex-acp", "1.0.0"),
            npx(
                "@agentclientprotocol/codex-acp@npm:evil",
                "codex-acp",
                "latest",
            ),
            npx("@agentclientprotocol/codex-acp", "other-cmd", "1.0.0"),
            npx("opencode-ai-fork", "opencode", "1.0.0"),
        ] {
            assert_eq!(custom_usage_family_for_distribution(slot, &bad), None);
        }
    }

    #[test]
    fn custom_claude_and_codex_homes_produce_distinct_report_ids() {
        let claude_dir = std::env::temp_dir().join("codeg-test-claude-2");
        let codex_dir = std::env::temp_dir().join("codeg-test-codex-2");
        let base_claude = EffectiveEnv::with_parent(BTreeMap::new(), HashMap::new());
        let slot_claude = EffectiveEnv::with_parent(
            BTreeMap::from([(
                "CLAUDE_CONFIG_DIR".into(),
                claude_dir.to_string_lossy().into_owned(),
            )]),
            HashMap::new(),
        );
        assert_ne!(
            ClaudeLocation::from_env(&base_claude).unwrap().report_id(),
            ClaudeLocation::from_env(&slot_claude).unwrap().report_id()
        );

        let base_codex = EffectiveEnv::with_parent(BTreeMap::new(), HashMap::new());
        let slot_codex = EffectiveEnv::with_parent(
            BTreeMap::from([(
                "CODEX_HOME".into(),
                codex_dir.to_string_lossy().into_owned(),
            )]),
            HashMap::new(),
        );
        assert_ne!(
            CodexLocation::from_env(&base_codex).unwrap().report_id(),
            CodexLocation::from_env(&slot_codex).unwrap().report_id()
        );
    }
}
