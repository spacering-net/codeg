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
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, Failure as AgentFailure, FailureClass, FoundIn,
    LimitHit as AgentLimitHit,
};
use serde_json::Value;

use crate::acp::provider_binding::accepts_provider;
use crate::agents::resolver::CODEX_BUILT_IN_PROVIDER;
use crate::db::service::{agent_instance_service, agent_setting_service};
use crate::db::AppDatabase;
use crate::driver::AccountIdentity;
use crate::models::agent::AgentType;
use crate::models::model_provider::host_of;
use crate::sources::{own, route};
use crate::web::event_bridge::{emit_event, EventEmitter};

use super::backoff::Gate;
use super::evidence::{
    self, Allowance, Confirmations, EvidenceBook, EvidenceKey, Exhaustion, Observation,
    CONFIRM_TIMEOUT,
};
use super::model::{
    AgentUsageRow, AgentUsageStatus, ExtensionUsageOrigin, LimitHit, NotApplicable, RefreshMode,
    UsageBalance, UsageFigures, UsageLimitsSettings, UsageLimitsSnapshot, UsageProblem,
    UsageReport, UsageSource, UsageState,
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

/// The account a launch draws on ([`account_of`]), with where its figures are
/// read.
#[derive(Debug, Clone)]
pub(crate) struct Discovered {
    id: String,
    source: UsageSource,
    target: Target,
    refresh: RefreshMode,
    provider_name: Option<String>,
    agents: Vec<AgentType>,
    sources: Vec<AgentInstanceId>,
}

impl Discovered {
    /// The report its figures are kept under, which is also what its launches
    /// are bound to (`CredentialBinding`).
    pub(crate) fn report_id(&self) -> &str {
        &self.id
    }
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
    /// When the read whose figures are on show started: what the limit
    /// evidence weighs a reading against (a success or a hit after it).
    read_started_at: Option<DateTime<Utc>>,
    /// Rises each time the location comes back from Off, or `AuthProbe`
    /// finds another account signed in there: a read started before that is
    /// not applied after it.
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
                sources: found.sources,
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
            read_started_at: None,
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
        self.read_started_at = None;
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

    /// The figures on show as the exhaustion predicate reads them; `None`
    /// for a location not listed or without figures.
    fn observation(&self) -> Option<Observation<'_>> {
        if !self.listed {
            return None;
        }
        Some(Observation {
            source: self.report.source,
            figures: self.report.state.figures()?,
            read_at: self.read_started_at,
            reported: &self.passive_windows,
        })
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
    /// Usage limits turns hit, successes, the providers' own word and the
    /// accounts bindings are signed into (DESIGN §5C); see
    /// [`is_exhausted`].
    evidence: EvidenceBook,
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

/// Every enabled built-in agent, with the report it draws on or why none,
/// and the reports of its other sources.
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
            discover_accounts(db, data_dir, agent, &mut found).await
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

/// Adds what the sources of `agent` draw on to `found`, two that draw on one
/// login or key as one report. Answers with what the agent's row shows: the
/// first source's report that has one, else why the first has none.
async fn discover_accounts(
    db: &AppDatabase,
    data_dir: &Path,
    agent: AgentType,
    found: &mut Vec<Discovered>,
) -> AgentUsageStatus {
    let mut report_id = None;
    let mut why_none = None;
    for Drawn { account, sources } in drawn_on(db, data_dir, agent).await {
        match crate::commands::acp::usage_account_of(db, &account, data_dir).await {
            Ok(item) => {
                report_id.get_or_insert_with(|| item.id.clone());
                match found.iter_mut().find(|known| known.id == item.id) {
                    Some(known) => {
                        if !known.agents.contains(&agent) {
                            known.agents.push(agent);
                        }
                        known.sources.extend(sources);
                    }
                    None => found.push(Discovered { sources, ..item }),
                }
            }
            Err(reason) => {
                why_none.get_or_insert(reason);
            }
        }
    }
    match report_id {
        Some(report_id) => AgentUsageStatus::Report { report_id },
        None => AgentUsageStatus::NotApplicable {
            reason: why_none.unwrap_or(NotApplicable::NoSource),
        },
    }
}

/// One of an agent's accounts to read.
struct Drawn {
    account: AgentInstanceId,
    /// The sources that draw on it.
    sources: Vec<AgentInstanceId>,
}

/// The accounts the sources of `agent` that are turned on draw on: its own
/// settings, then the added ones. Its own settings are read before they are a
/// source too, but not once the user took them out, and not beside an added
/// source that is the same: then that one stands for both.
async fn drawn_on(db: &AppDatabase, data_dir: &Path, agent: AgentType) -> Vec<Drawn> {
    let own = AgentInstanceId::default_for(agent);
    let rows = match agent_instance_service::list_rows(&db.conn, Some(agent), true).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::usage_limits::service",
                %agent,
                %error,
                "usage limits: the agent's sources could not be read; only its own settings are"
            );
            Vec::new()
        }
    };
    let own_row = rows.iter().find(|row| row.slug.is_none());
    let same = match own_row {
        Some(row) if row.removed_at.is_none() => route::own_as(db, data_dir, agent).await,
        _ => None,
    };
    let mut accounts = Vec::new();
    if same.is_none() && own_row.is_none_or(|row| row.removed_at.is_none() && row.enabled) {
        accounts.push(Drawn {
            sources: own_row.map(|_| own.clone()).into_iter().collect(),
            account: own.clone(),
        });
    }
    for row in &rows {
        if row.slug.is_none() || row.removed_at.is_some() || !row.enabled {
            continue;
        }
        let Ok(account) = row.id.parse::<AgentInstanceId>() else {
            continue;
        };
        let mut sources = vec![account.clone()];
        if same.as_ref() == Some(&account) {
            sources.push(own.clone());
        }
        accounts.push(Drawn { account, sources });
    }
    accounts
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
            sources: Vec::new(),
        })
        .collect()
}

/// A custom agent that is the official claude-agent-acp
/// (`reported_usage::is_official_claude_adapter`): its sessions report Claude
/// limits.
fn is_official_claude_adapter(agent: AgentType) -> bool {
    matches!(agent, AgentType::Custom(_))
        && crate::acp::reported_usage::is_official_claude_adapter(
            agent,
            &crate::acp::registry::get_agent_meta(agent).distribution,
        )
}

/// A launch as `commands::acp`'s resolver makes it, seen for whose limits its
/// turns use.
pub(crate) struct LaunchAccount<'a> {
    pub instance: &'a AgentInstanceId,
    /// The env the child gets over Codeg's own; an empty value removes.
    pub env: BTreeMap<String, String>,
    /// The arguments the source adds to its CLI's.
    pub args: &'a [String],
    /// The model provider it is bound to.
    pub bound: Option<&'a BindingView>,
}

/// The subscription login or model provider `launch`'s turns draw on, or why
/// Codeg can read no limits of it. Decided once, here: what a launch is bound
/// to and what the page reads are the same account by the same rules. The
/// answer names no source: the caller knows which draw on it.
pub(crate) async fn account_of(launch: LaunchAccount<'_>) -> Result<Discovered, NotApplicable> {
    let LaunchAccount {
        instance,
        env,
        args,
        bound,
    } = launch;
    let agent = instance.kind();
    let env = EffectiveEnv::new(env);
    // An added Codex source picks its provider on argv, whatever the
    // `config.toml` of its folder names.
    let disk = disk_facts(agent, &env, !instance.is_default()).await;
    // The official claude-agent-acp as a custom agent is Claude Code by
    // another name: the same login rules and location.
    let as_agent = if is_official_claude_adapter(agent) {
        AgentType::ClaudeCode
    } else {
        agent
    };
    let mut owner = ownership::decide(as_agent, &env, bound, &disk);
    if instance.is_default() && bound.is_none() {
        owner = by_own_settings(as_agent, &env, owner).await;
    }
    match owner {
        Ownership::NotApplicable(reason) => Err(reason),
        Ownership::Provider(target) => Ok(Discovered {
            id: sources::providers::provider_report_id(&target),
            source: target.source,
            provider_name: Some(target.provider_name.clone()),
            target: Target::Provider(target),
            refresh: RefreshMode::Auto,
            agents: vec![agent],
            sources: Vec::new(),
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
                    let location = CodexLocation::from_env(&env)
                        .ok_or(NotApplicable::NoSource)?
                        .launched_as(instance, args);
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
                sources: Vec::new(),
            })
        }
    }
}

/// `owner` of a launch on the agent's own settings, with what its CLI's files
/// say on top: a key in them is what it runs on, not the login beside it, and
/// one for a service with a balance is read as a model provider's is.
async fn by_own_settings(agent: AgentType, env: &EffectiveEnv, owner: Ownership) -> Ownership {
    let own::Uses::Endpoint(endpoint) = own::look(agent, env).await.uses else {
        return owner;
    };
    if let (Some(base_url), Some(api_key)) = (endpoint.base_url, endpoint.key) {
        let provider = BindingView {
            provider_id: 0,
            provider_name: host_of(&base_url).unwrap_or_default(),
            base_url,
            api_key,
        };
        let read = ownership::decide(agent, env, Some(&provider), &DiskFacts::default());
        if matches!(read, Ownership::Provider(_)) {
            return read;
        }
    }
    match owner {
        Ownership::NotApplicable(_) => owner,
        _ => Ownership::NotApplicable(NotApplicable::ApiKey {
            var: match endpoint.found_in {
                FoundIn::Variable { name } => name,
                FoundIn::File { path } => path,
                _ => String::new(),
            },
        }),
    }
}

/// What [`ownership::decide`] needs from disk. `added_codex`: a Codex source
/// of its own, not the kind's own settings.
async fn disk_facts(agent: AgentType, env: &EffectiveEnv, added_codex: bool) -> DiskFacts {
    let mut facts = DiskFacts::default();
    match agent {
        AgentType::Codex => {
            if let Some(home) =
                crate::acp::file_system_runtime::agent_home_dir(AgentType::Codex, env.overrides())
            {
                facts.codex_config_toml = tokio::fs::read_to_string(home.join("config.toml"))
                    .await
                    .ok()
                    .map(|raw| {
                        if added_codex {
                            with_built_in_provider(&raw)
                        } else {
                            raw
                        }
                    });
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

/// `config.toml` as a Codex login of its own runs it: on OpenAI's own
/// provider at OpenAI's own addresses, which it picks on argv over the file's.
/// A file that doesn't parse stays as it is: Codex can't load it either.
fn with_built_in_provider(raw: &str) -> String {
    let Ok(mut table) = raw.parse::<toml::Table>() else {
        return raw.to_owned();
    };
    table.remove("openai_base_url");
    table.remove("chatgpt_base_url");
    table.insert(
        "model_provider".to_owned(),
        toml::Value::String(CODEX_BUILT_IN_PROVIDER.to_owned()),
    );
    toml::to_string(&table).unwrap_or_else(|_| raw.to_owned())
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
                // figures may be another credential's, and so may the
                // limits its turns hit.
                if entry.target != item.target {
                    entry.forget_figures();
                    state.evidence.forget(&item.id);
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
                entry.report.sources = item.sources;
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
            entry.read_started_at = Some(started.unwrap_or(now));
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
    fold_into(&mut lock(), id, target, listing, outcome, settings, Utc::now());
}

/// [`fold_read`] on `state` at `now`. A read that finds another login there
/// than the one before drops what was known of the old one's limits.
fn fold_into(
    state: &mut State,
    id: &str,
    target: &Target,
    listing: u64,
    outcome: ReadOutcome,
    settings: &UsageLimitsSettings,
    now: DateTime<Utc>,
) {
    let Some(entry) = state.entries.get_mut(id) else {
        return;
    };
    let current = entry.target == *target && entry.listed && entry.listing == listing;
    let login = entry.fingerprint.clone();
    finish_read(entry, outcome, current, settings, now);
    if login.is_some() && entry.fingerprint != login {
        state.evidence.forget(id);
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
    let facts = disk_facts(AgentType::Codex, &env, false).await;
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

// ─── Limit evidence (DESIGN §5C) ────────────────────────────────────────
//
// What `sources` and readiness decide on, keyed by `(credential_binding,
// provider)`. A binding is a report id, so the evidence of a credential and
// the figures of its report meet here: one source of truth for the page, the
// reset line under a failed turn and the latch.

/// A repeat of a rejection already kept is one within this many seconds.
const SAME_REJECTION_SECS: i64 = 60;
/// How often a confirmation looks whether a read someone else started is in.
const CONFIRM_POLL: std::time::Duration = std::time::Duration::from_millis(250);

static CONFIRMATIONS: LazyLock<Confirmations> = LazyLock::new(Confirmations::default);

/// A usage limit a turn hit: latched for `(binding, provider)` until
/// `reset_at` (5 h when unknown), a successful turn in its scope or a later
/// reading of its window with room; and kept with the report's rejections,
/// under `conversation_id`, for the page and the reset line under the failed
/// turn. Two accounts never share it, whatever their kind or provider.
pub fn record_hit(
    binding: &CredentialBinding,
    provider: &str,
    hit: AgentLimitHit,
    reset_at: Option<DateTime<Utc>>,
    conversation_id: Option<i32>,
    emitter: &EventEmitter,
) {
    let changed = hit_into(
        &mut lock(),
        binding,
        provider,
        hit,
        reset_at,
        conversation_id,
        Utc::now(),
    );
    if changed {
        emit(emitter);
    }
}

/// [`record_hit`] for a classified failure: a [`FailureClass::UsageLimit`]
/// with its hit, reset at `failure.reset_at`. Any other failure records
/// nothing. Returns whether it recorded.
pub fn record_failure(
    failure: &AgentFailure,
    conversation_id: Option<i32>,
    emitter: &EventEmitter,
) -> bool {
    let Some((hit, reset_at)) = usage_limit_of(failure) else {
        return false;
    };
    let binding = hit.credential_binding.clone();
    let provider = hit.provider.clone();
    record_hit(&binding, &provider, hit, reset_at, conversation_id, emitter);
    true
}

/// The hit a failure carries, with its reset: a usage limit's only.
fn usage_limit_of(failure: &AgentFailure) -> Option<(AgentLimitHit, Option<DateTime<Utc>>)> {
    if failure.class != FailureClass::UsageLimit {
        return None;
    }
    failure.limit.clone().map(|hit| (hit, failure.reset_at))
}

/// What the provider says outright about the credential (Codex
/// `ordinaryUsageAllowed`, Claude's overage status); the latest replaces the
/// last.
pub fn record_allowance(binding: &CredentialBinding, provider: &str, allowance: Allowance) {
    lock()
        .evidence
        .record_allowance(binding, provider, allowance, Utc::now());
}

/// A turn on `model` (`None`: not known) succeeded on `binding`: the latch
/// of every account-wide limit and of that model's own is over, and
/// readings taken before now no longer exhaust what the success covers.
pub fn clear_on_success(binding: &CredentialBinding, provider: &str, model: Option<&str>) {
    lock()
        .evidence
        .clear_on_success(binding, provider, model, Utc::now());
}

/// The account `binding` is signed into, as the kind's `AuthProbe` tells
/// (`None`: it could not); [`same_account`] compares them. Another account
/// than the last one it told drops what was known of the old one
/// ([`account_into`]), and nobody waits on a confirmation begun for it.
pub fn note_account(binding: &CredentialBinding, account: Option<AccountIdentity>) {
    let changed_hands = account_into(&mut lock(), binding, account);
    if changed_hands {
        CONFIRMATIONS.forget(binding);
    }
}

/// The last account [`note_account`] heard `binding` is signed into; gone once
/// a usage read finds another login there ([`fold_into`]).
pub fn noted_account(binding: &CredentialBinding) -> Option<AccountIdentity> {
    lock().evidence.last_account(binding).cloned()
}

/// As a usage read that finds another login where `binding` points.
#[cfg(test)]
pub fn forget_login(binding: &CredentialBinding) {
    lock().evidence.forget(binding.as_str());
}

/// [`note_account`] on `state`; returns whether the binding changed hands.
/// Then nothing of the old login holds for the new one: its evidence goes,
/// the figures on show go (as when a read finds another login there), and
/// the listing rises so a read still out for the old login — a confirmation
/// or the page's — only ends when it is back ([`fold_into`]).
fn account_into(
    state: &mut State,
    binding: &CredentialBinding,
    account: Option<AccountIdentity>,
) -> bool {
    if !state.evidence.note_account(binding, account) {
        return false;
    }
    if let Some(entry) = state.entries.get_mut(binding.as_str()) {
        entry.forget_figures();
        entry.listing += 1;
    }
    true
}

/// The exhaustion predicate (§5C, §16.8): whether `binding` can serve
/// `model` (`None`: the account as a whole) for `provider` right now.
/// Confirmation, candidate filtering and the pre-flight check all ask this.
pub fn is_exhausted(
    binding: &CredentialBinding,
    provider: &str,
    model: Option<&str>,
) -> Exhaustion {
    exhaustion_in(&lock(), binding, provider, model, Utc::now())
}

/// Whether a read of `binding` after `since` found money left with a service
/// paid as you go.
pub fn has_balance_since(binding: &CredentialBinding, since: DateTime<Utc>) -> bool {
    observation_of(&lock(), binding).is_some_and(|observed| {
        let left = |balance: &UsageBalance| balance.remaining.is_some_and(|left| left > 0.0);
        observed.source.is_provider()
            && observed.read_at.is_some_and(|read| read > since)
            && observed.figures.balances.iter().any(left)
    })
}

/// The room `binding` has left for `model`, in percent, when its figures
/// say; candidates with known room sort first.
pub fn headroom(binding: &CredentialBinding, provider: &str, model: Option<&str>) -> Option<f64> {
    let state = lock();
    let observed = observation_of(&state, binding);
    evidence::headroom(
        state.evidence.get(binding, provider),
        observed.as_ref(),
        provider,
        model,
        Utc::now(),
    )
}

/// When the window [`headroom`] goes by starts over, if that is ahead.
pub fn tightest_reset(
    binding: &CredentialBinding,
    provider: &str,
    model: Option<&str>,
) -> Option<DateTime<Utc>> {
    let state = lock();
    let observed = observation_of(&state, binding);
    evidence::tightest_reset(
        state.evidence.get(binding, provider),
        observed.as_ref(),
        provider,
        model,
        Utc::now(),
    )
}

/// When the longest window that meters `model` starts over, if that is ahead.
pub fn longest_reset(
    binding: &CredentialBinding,
    provider: &str,
    model: Option<&str>,
) -> Option<DateTime<Utc>> {
    let state = lock();
    let observed = observation_of(&state, binding);
    evidence::longest_reset(observed.as_ref(), provider, model, Utc::now())
}

/// The report of the source `id`, as last known; nothing is read. `None`:
/// nothing is known of its usage.
pub fn report_of(id: &AgentInstanceId) -> Option<UsageReport> {
    report_in(&lock(), id)
}

fn report_in(state: &State, id: &AgentInstanceId) -> Option<UsageReport> {
    state
        .entries
        .values()
        .find(|entry| entry.listed && entry.report.sources.contains(id))
        .map(|entry| entry.report.clone())
}

/// Whether two bindings are one account (§5C, §16.8): the same credential,
/// two homes `AuthProbe` found signed into the same account, or — when it
/// could not tell — two homes whose usage reads named the same login.
pub fn same_account(a: &CredentialBinding, b: &CredentialBinding) -> bool {
    same_account_in(&lock(), a, b)
}

/// Confirm an ambiguous failure (§5C: Codex `rateLimitExceeded`, a Pi 429
/// after its retries, a Claude `rate_limit` with no rejected event): one
/// usage read of `binding`'s report, waited for at most [`CONFIRM_TIMEOUT`]
/// and shared by everyone asking about the same `(binding, provider)`
/// meanwhile, then the predicate for `model`. A read the location may not
/// make now (its minimum interval, an endpoint's wait, a source read only by
/// hand) is not forced and the figures on hand decide; a failed or late read
/// changes nothing.
pub async fn confirm(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    binding: &CredentialBinding,
    provider: &str,
    model: Option<&str>,
) -> Exhaustion {
    CONFIRMATIONS
        .run(EvidenceKey::new(binding, provider), || {
            confirmation_read(db, emitter, data_dir, binding)
        })
        .await;
    is_exhausted(binding, provider, model)
}

async fn confirmation_read(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    binding: &CredentialBinding,
) {
    let deadline = tokio::time::Instant::now() + CONFIRM_TIMEOUT;
    let id = binding.as_str();
    let listed = lock().entries.get(id).is_some_and(|entry| entry.listed);
    // Not listed since the start (nobody has opened the page): find the
    // locations as the page would.
    if !listed
        && tokio::time::timeout_at(deadline, snapshot(db, data_dir))
            .await
            .is_err()
    {
        return;
    }
    loop {
        match start_confirmation_read(id, emitter, Utc::now()) {
            ConfirmationRead::Started(task) => {
                // Late: the read goes on and folds in when it is back.
                let _ = tokio::time::timeout_at(deadline, task).await;
                return;
            }
            ConfirmationRead::Running
                if tokio::time::Instant::now() + CONFIRM_POLL < deadline =>
            {
                tokio::time::sleep(CONFIRM_POLL).await;
            }
            ConfirmationRead::Running | ConfirmationRead::Skipped => return,
        }
    }
}

enum ConfirmationRead {
    Started(tokio::task::JoinHandle<()>),
    /// A read someone else started is out: wait for it.
    Running,
    Skipped,
}

/// Start a confirmation read of the location `id`, as [`refresh`] starts
/// one, unless the location may not be read now.
fn start_confirmation_read(
    id: &str,
    emitter: &EventEmitter,
    now: DateTime<Utc>,
) -> ConfirmationRead {
    let (target, listing, settings) = match begin_confirmation_read(&mut lock(), id, now) {
        Ok(read) => read,
        Err(not_started) => return not_started,
    };
    let id = id.to_string();
    let task_emitter = emitter.clone();
    let task = tokio::spawn(async move {
        let outcome = read(&target).await;
        fold_read(&id, &target, listing, outcome, &settings);
        emit(&task_emitter);
    });
    emit(emitter);
    ConfirmationRead::Started(task)
}

/// The bookkeeping of [`start_confirmation_read`] on `state`: what to read
/// and the listing it is for — an answer folds in only while that holds
/// ([`fold_into`]) — or why no read starts.
fn begin_confirmation_read(
    state: &mut State,
    id: &str,
    now: DateTime<Utc>,
) -> Result<(Target, u64, UsageLimitsSettings), ConfirmationRead> {
    let settings = state.settings.clone().unwrap_or_default();
    let Some(entry) = state.entries.get_mut(id) else {
        return Err(ConfirmationRead::Skipped);
    };
    // Switched off, read only when the user asks (Antigravity), or no
    // agent's credential.
    if !settings.enabled
        || !entry.listed
        || all_off(&entry.report.agents, &settings)
        || entry.report.refresh == RefreshMode::Manual
        || matches!(entry.target, Target::Extension(_))
    {
        return Err(ConfirmationRead::Skipped);
    }
    if entry.report.fetching {
        return Err(ConfirmationRead::Running);
    }
    if !entry.gate.may_attempt(now, min_interval(&entry.target)) {
        return Err(ConfirmationRead::Skipped);
    }
    entry.gate.started(now);
    entry.fetch_started = Some(now);
    entry.report.fetching = true;
    Ok((entry.target.clone(), entry.listing, settings))
}

/// [`record_hit`] on `state` at `now`; returns whether the page changed.
fn hit_into(
    state: &mut State,
    binding: &CredentialBinding,
    provider: &str,
    hit: AgentLimitHit,
    reset_at: Option<DateTime<Utc>>,
    conversation_id: Option<i32>,
    now: DateTime<Utc>,
) -> bool {
    let rejection = LimitHit {
        conversation_id,
        window_id: evidence::page_window_id(&hit),
        resets_at: reset_at,
        at: now,
    };
    state
        .evidence
        .record_hit(binding, provider, hit, reset_at, now);
    // The page's part follows its switches, as a session's own report does.
    let Some(settings) = state.settings.as_ref().filter(|settings| settings.enabled) else {
        return false;
    };
    let id = binding.as_str();
    match state.entries.get_mut(id) {
        Some(entry) => {
            !all_off(&entry.report.agents, settings)
                && keep_rejection(&mut entry.report.rejections, rejection)
        }
        // Not listed yet: it waits for the page, as a session's does.
        None => {
            if state.stash.len() >= STASH_LIMIT && !state.stash.contains_key(id) {
                return false;
            }
            keep_rejection(state.stash.entry(id.to_string()).or_default(), rejection)
        }
    }
}

/// Keep a rejection unless it is one already kept — the same window and
/// reset reported again within a minute (a session's own report and the
/// turn's classified failure; another conversation's report of the same
/// moment lacking its id) — filling in the conversation or the reset a first
/// report lacked. Returns whether anything changed.
fn keep_rejection(rejections: &mut Vec<LimitHit>, hit: LimitHit) -> bool {
    let near = |a: DateTime<Utc>, b: DateTime<Utc>| {
        (a - b).num_seconds().abs() <= SAME_REJECTION_SECS
    };
    let same = rejections.iter_mut().rev().find(|known| {
        let same_reset = match (known.resets_at, hit.resets_at) {
            (Some(a), Some(b)) => near(a, b),
            (None, _) => true,
            (Some(_), None) => false,
        };
        known.window_id == hit.window_id
            && same_reset
            && near(known.at, hit.at)
            && (known.conversation_id.is_none()
                || hit.conversation_id.is_none()
                || known.conversation_id == hit.conversation_id)
    });
    if let Some(known) = same {
        let before = (known.conversation_id, known.resets_at);
        known.conversation_id = known.conversation_id.or(hit.conversation_id);
        known.resets_at = known.resets_at.or(hit.resets_at);
        return (known.conversation_id, known.resets_at) != before;
    }
    rejections.push(hit);
    let over = rejections.len().saturating_sub(REJECTIONS_KEPT);
    rejections.drain(..over);
    true
}

fn observation_of<'a>(state: &'a State, binding: &CredentialBinding) -> Option<Observation<'a>> {
    state
        .entries
        .get(binding.as_str())
        .and_then(|entry| entry.observation())
}

/// [`is_exhausted`] on `state` at `now`.
fn exhaustion_in(
    state: &State,
    binding: &CredentialBinding,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Exhaustion {
    let observed = observation_of(state, binding);
    evidence::exhaustion(
        state.evidence.get(binding, provider),
        observed.as_ref(),
        provider,
        model,
        now,
    )
}

/// [`same_account`] on `state`. `AuthProbe`'s identities decide when both
/// are known; otherwise the logins the usage reads named (a fingerprint of
/// the account, or of the credential itself).
fn same_account_in(state: &State, a: &CredentialBinding, b: &CredentialBinding) -> bool {
    if a == b {
        return true;
    }
    if let (Some(x), Some(y)) = (state.evidence.account(a), state.evidence.account(b)) {
        return x == y;
    }
    let login = |binding: &CredentialBinding| {
        state
            .entries
            .get(binding.as_str())
            .and_then(|entry| entry.fingerprint.clone())
    };
    matches!((login(a), login(b)), (Some(x), Some(y)) if x == y)
}

/// A Codex location as discovery finds it, for the tests of other modules
/// (`sources::extensions`) that put a built-in report beside theirs.
#[cfg(test)]
pub(in crate::usage_limits) fn test_codex_found() -> Discovered {
    Discovered {
        id: "codex:1".into(),
        source: UsageSource::Codex,
        target: Target::Codex(CodexLocation {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            home: std::path::PathBuf::from("/h/.codex"),
            overrides: BTreeMap::new(),
            args: Vec::new(),
        }),
        refresh: RefreshMode::Auto,
        provider_name: None,
        agents: vec![AgentType::Codex],
        sources: vec![AgentInstanceId::default_for(AgentType::Codex)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::agent_setting_service::ProviderBindingColumns;
    use crate::db::service::model_provider_service;
    use crate::models::model_provider::ProviderProtocol;
    use crate::usage_limits::model::{UsageWindow, WindowKind};
    use crate::usage_limits::sources::{Failure, Fetched};
    use codeg_protocol::agent::AccountMode;
    use std::path::PathBuf;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn codex_entry() -> Entry {
        Entry::new(Discovered {
            id: "codex:1".into(),
            source: UsageSource::Codex,
            target: Target::Codex(CodexLocation {
                instance: AgentInstanceId::default_for(AgentType::Codex),
                home: PathBuf::from("/h/.codex"),
                overrides: BTreeMap::new(),
                args: Vec::new(),
            }),
            refresh: RefreshMode::Auto,
            provider_name: None,
            agents: vec![AgentType::Codex],
            sources: vec![AgentInstanceId::default_for(AgentType::Codex)],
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
            sources: vec![AgentInstanceId::default_for(AgentType::ClaudeCode)],
        })
    }

    /// The kind's row, enabled, with `env` for all its sources.
    async fn add_kind(db: &AppDatabase, kind: AgentType, env: &[(&str, &str)]) {
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[agent_setting_service::AgentDefaultInput {
                agent_type: kind,
                registry_id: kind.as_wire().into_owned(),
                default_sort_order: 0,
            }],
        )
        .await
        .unwrap();
        let env: BTreeMap<&str, &str> = env.iter().copied().collect();
        let env_json = serde_json::to_string(&env).unwrap();
        agent_setting_service::update_preferences(&db.conn, kind, true, Some(env_json))
            .await
            .unwrap();
    }

    async fn add_account(
        db: &AppDatabase,
        kind: AgentType,
        slug: &str,
        account_mode: AccountMode,
        home: Option<&Path>,
    ) -> AgentInstanceId {
        agent_instance_service::create(
            &db.conn,
            agent_instance_service::NewInstance {
                name: format!("Account {slug}"),
                account_mode,
                home_dir: home.map(|home| home.display().to_string()),
                ..agent_instance_service::NewInstance::login(kind, slug)
            },
        )
        .await
        .unwrap();
        AgentInstanceId::new(kind, slug).unwrap()
    }

    /// An added Codex account sharing the history of the kind's own folder
    /// signs in on its own: its report is its home's, read by its own codex
    /// with the arguments its sessions get, whatever provider the shared
    /// `config.toml` names.
    #[tokio::test]
    async fn an_added_codex_account_has_a_report_read_the_way_it_launches() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let base = tmp.path().join("codex-base");
        let shadow_home = data.join("agent-homes").join("codex@shadow");
        for home in [&base, &shadow_home] {
            std::fs::create_dir_all(home).unwrap();
            // The shadow's is a link to the base's.
            std::fs::write(
                home.join("config.toml"),
                "model_provider = \"codeg\"\nopenai_base_url = \"https://gw.example/v1\"\n",
            )
            .unwrap();
        }
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let base_text = base.display().to_string();
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", base_text.as_str())]).await;
        let shadow = add_account(
            &db,
            AgentType::Codex,
            "shadow",
            AccountMode::ShareHistory,
            None,
        )
        .await;
        let off_home = tmp.path().join("codex-off");
        let off = add_account(
            &db,
            AgentType::Codex,
            "off",
            AccountMode::SeparateFolder,
            Some(&off_home),
        )
        .await;
        agent_instance_service::update(
            &db.conn,
            &off,
            agent_instance_service::InstancePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut found = Vec::new();
        let status = discover_accounts(&db, &data, AgentType::Codex, &mut found).await;
        assert!(
            matches!(status, AgentUsageStatus::Report { .. }),
            "{status:?}"
        );
        let report = |home: &Path| sources::report_id("codex", &home.display().to_string());
        let item = found
            .iter()
            .find(|item| item.id == report(&shadow_home))
            .expect("the added account's report");
        assert_eq!(item.agents, [AgentType::Codex]);
        assert_eq!(item.sources, std::slice::from_ref(&shadow));
        let Target::Codex(location) = &item.target else {
            panic!("not a Codex login: {item:?}");
        };
        assert_eq!(location.instance, shadow);
        assert_eq!(location.home, shadow_home);
        assert!(location
            .args
            .windows(2)
            .any(|pair| pair == ["-c", "cli_auth_credentials_store=\"file\""]));
        assert_eq!(
            location.overrides.get("CODEX_SQLITE_HOME"),
            Some(&base_text)
        );
        // An account turned off isn't read.
        assert!(!found.iter().any(|item| item.id == report(&off_home)));
    }

    /// The agent's row shows an added account's login when its own settings
    /// have none to show.
    #[tokio::test]
    async fn an_agents_row_falls_back_to_an_added_accounts_report() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let default_home = tmp.path().join("claude-default").display().to_string();
        let work_home = tmp.path().join("claude-work");
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        add_kind(
            &db,
            AgentType::ClaudeCode,
            &[
                ("CLAUDE_CONFIG_DIR", default_home.as_str()),
                ("ANTHROPIC_API_KEY", "sk-test"),
            ],
        )
        .await;
        let mut found = Vec::new();
        let alone = discover_accounts(&db, &data, AgentType::ClaudeCode, &mut found).await;
        assert_eq!(
            alone,
            AgentUsageStatus::NotApplicable {
                reason: NotApplicable::ApiKey {
                    var: "ANTHROPIC_API_KEY".into()
                }
            }
        );
        assert!(found.is_empty());

        add_account(
            &db,
            AgentType::ClaudeCode,
            "work",
            AccountMode::SeparateFolder,
            Some(&work_home),
        )
        .await;
        let status = discover_accounts(&db, &data, AgentType::ClaudeCode, &mut found).await;
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            status,
            AgentUsageStatus::Report {
                report_id: found[0].id.clone()
            }
        );
        let Target::Claude(location) = &found[0].target else {
            panic!("not a Claude login: {:?}", found[0]);
        };
        assert_eq!(location.config_dir, work_home);
    }

    /// Claude Code with `settings` as its own, in a folder under `tmp`.
    async fn claude_with(tmp: &Path, settings: &str) -> AppDatabase {
        let home = tmp.join("claude");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("settings.json"), settings).unwrap();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let home = home.display().to_string();
        add_kind(
            &db,
            AgentType::ClaudeCode,
            &[("CLAUDE_CONFIG_DIR", home.as_str())],
        )
        .await;
        db
    }

    /// The agent's own settings and a model provider with the same key are one
    /// report, which names both.
    #[tokio::test]
    async fn one_key_is_one_report_of_every_source_that_has_it() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let db = claude_with(
            tmp.path(),
            r#"{"env": {
                "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic/",
                "ANTHROPIC_AUTH_TOKEN": "sk-ds"
            }}"#,
        )
        .await;
        let kind = AgentType::ClaudeCode;
        let own = AgentInstanceId::default_for(kind);

        // Read before they are a source, for none.
        let mut found = Vec::new();
        discover_accounts(&db, &data, kind, &mut found).await;
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].source, UsageSource::DeepSeek);
        assert!(found[0].sources.is_empty());
        let report = found[0].id.clone();

        agent_instance_service::put_own(&db.conn, kind, true)
            .await
            .unwrap();
        found.clear();
        discover_accounts(&db, &data, kind, &mut found).await;
        assert_eq!(found[0].sources, std::slice::from_ref(&own));

        let provider = model_provider_service::create_single(
            &db.conn,
            "DeepSeek",
            ProviderProtocol::AnthropicMessages,
            "https://api.deepseek.com/anthropic",
            "sk-ds",
        )
        .await;
        let binding = ProviderBindingColumns {
            provider_id: Some(provider.id),
            protocol: Some("anthropic_messages".to_owned()),
            model: None,
        };
        let new = agent_instance_service::NewInstance::provider(kind, "ds", binding);
        agent_instance_service::create(&db.conn, new).await.unwrap();
        let added = AgentInstanceId::new(kind, "ds").unwrap();
        found.clear();
        let status = discover_accounts(&db, &data, kind, &mut found).await;
        assert_eq!(
            status,
            AgentUsageStatus::Report {
                report_id: report.clone()
            }
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].id, report);
        assert_eq!(found[0].provider_name.as_deref(), Some("DeepSeek"));
        assert_eq!(found[0].sources, [added.clone(), own.clone()]);

        // Taken out of the list, neither is read.
        for id in [&added, &own] {
            agent_instance_service::tombstone(&db.conn, id).await.unwrap();
        }
        found.clear();
        let status = discover_accounts(&db, &data, kind, &mut found).await;
        assert_eq!(
            status,
            AgentUsageStatus::NotApplicable {
                reason: NotApplicable::NoSource
            }
        );
        assert!(found.is_empty());
    }

    /// A key in the CLI's settings is what it runs on; the login beside it has
    /// limits that say nothing about it. The page names the variable that is
    /// set there, or the file where none is (a command hands the key out).
    #[tokio::test]
    async fn a_key_in_the_own_settings_is_no_login_to_read() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("claude").join("settings.json");
        let db = claude_with(tmp.path(), "{}").await;
        let data = tmp.path().join("data");
        for (settings, named) in [
            (
                r#"{"env": {
                    "ANTHROPIC_BASE_URL": "https://gw.example",
                    "ANTHROPIC_AUTH_TOKEN": "sk-gw"
                }}"#,
                "ANTHROPIC_AUTH_TOKEN".to_owned(),
            ),
            (r#"{"apiKeyHelper": "/bin/key"}"#, file.display().to_string()),
        ] {
            std::fs::write(&file, settings).unwrap();
            let mut found = Vec::new();
            let status = discover_accounts(&db, &data, AgentType::ClaudeCode, &mut found).await;
            assert_eq!(
                status,
                AgentUsageStatus::NotApplicable {
                    reason: NotApplicable::ApiKey { var: named }
                }
            );
            assert!(found.is_empty());
        }
    }

    #[test]
    fn a_report_names_the_sources_it_is_of() {
        let work = AgentInstanceId::new(AgentType::Codex, "work").unwrap();
        let mut state = State::default();
        let found = || found_of(&codex_entry());
        sync_entries(&mut state, vec![found()]);
        let own = AgentInstanceId::default_for(AgentType::Codex);
        assert_eq!(report_in(&state, &own).unwrap().id, "codex:1");
        assert!(report_in(&state, &work).is_none());
        // Another source came to the same login.
        let both = Discovered {
            sources: vec![own.clone(), work.clone()],
            ..found()
        };
        sync_entries(&mut state, vec![both]);
        assert_eq!(report_in(&state, &work).unwrap().sources, [own, work.clone()]);
        // No longer there.
        sync_entries(&mut state, Vec::new());
        assert!(report_in(&state, &work).is_none());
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
            sources: entry.report.sources.clone(),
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

    // ─── Limit evidence ─────────────────────────────────────────────────

    use codeg_protocol::agent::{LimitKind, LimitScope};

    const ANTHROPIC: &str = "anthropic";
    const OPUS: &str = "claude-opus-5-5";

    fn limit(binding: &CredentialBinding, window: &str) -> AgentLimitHit {
        AgentLimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: Some(window.into()),
            credential_binding: binding.clone(),
            provider: ANTHROPIC.into(),
        }
    }

    #[test]
    fn a_usage_limit_latches_its_binding_and_joins_its_rejections() {
        let settings = UsageLimitsSettings::default();
        let mut state = State {
            settings: Some(settings.clone()),
            ..State::default()
        };
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        state.entries.insert("claude:1".into(), entry);
        let ours = CredentialBinding::new("claude:1");
        let theirs = CredentialBinding::new("claude:2");
        assert_eq!(
            exhaustion_in(&state, &ours, ANTHROPIC, Some(OPUS), at(10)),
            Exhaustion::Available
        );

        let hit = limit(&ours, "five_hour");
        assert!(hit_into(
            &mut state,
            &ours,
            ANTHROPIC,
            hit.clone(),
            Some(at(3_600)),
            Some(7),
            at(20)
        ));
        // The same moment again, as another report without its conversation:
        // still one rejection, and one latch.
        assert!(!hit_into(
            &mut state,
            &ours,
            ANTHROPIC,
            hit,
            Some(at(3_600)),
            None,
            at(25)
        ));
        let rejections = &state.entries["claude:1"].report.rejections;
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].conversation_id, Some(7));
        assert_eq!(rejections[0].window_id, "five_hour");
        assert_eq!(rejections[0].resets_at, Some(at(3_600)));
        assert_eq!(state.evidence.get(&ours, ANTHROPIC).unwrap().hits().len(), 1);

        assert_eq!(
            exhaustion_in(&state, &ours, ANTHROPIC, Some(OPUS), at(30)),
            Exhaustion::Exhausted {
                until: Some(at(3_600))
            }
        );
        // Another account on the same provider is untouched.
        assert_eq!(
            exhaustion_in(&state, &theirs, ANTHROPIC, Some(OPUS), at(30)),
            Exhaustion::Unknown
        );
        // Past the reset: the latch and the read's period are both over.
        assert_eq!(
            exhaustion_in(&state, &ours, ANTHROPIC, Some(OPUS), at(3_601)),
            Exhaustion::Available
        );
    }

    /// Codex names no reset; a usage read does a moment later.
    #[test]
    fn a_reset_learned_later_joins_its_rejection() {
        let mut state = State {
            settings: Some(UsageLimitsSettings::default()),
            ..State::default()
        };
        let ours = CredentialBinding::new("claude:1");
        state.entries.insert("claude:1".into(), claude_entry());
        let mut report = |reset, now| {
            let hit = limit(&ours, "five_hour");
            hit_into(&mut state, &ours, ANTHROPIC, hit, reset, Some(7), now)
        };
        assert!(report(None, at(0)));
        assert!(report(Some(at(3_600)), at(5)));
        let rejections = &state.entries["claude:1"].report.rejections;
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].resets_at, Some(at(3_600)));
        assert_eq!(
            exhaustion_in(&state, &ours, ANTHROPIC, Some(OPUS), at(3_601)),
            Exhaustion::Unknown
        );
    }

    #[test]
    fn a_hit_before_the_page_lists_its_location_waits_like_a_sessions() {
        let mut state = State {
            settings: Some(UsageLimitsSettings::default()),
            ..State::default()
        };
        let ours = CredentialBinding::new("claude:1");
        assert!(hit_into(
            &mut state,
            &ours,
            ANTHROPIC,
            limit(&ours, "weekly"),
            None,
            Some(3),
            at(0)
        ));
        sync_entries(&mut state, vec![found_of(&claude_entry())]);
        let rejections = &state.entries["claude:1"].report.rejections;
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].window_id, "weekly");
        // Switched off: the latch still holds, the page takes nothing.
        let mut state = State {
            settings: Some(UsageLimitsSettings {
                enabled: false,
                ..UsageLimitsSettings::default()
            }),
            ..State::default()
        };
        assert!(!hit_into(
            &mut state,
            &ours,
            ANTHROPIC,
            limit(&ours, "weekly"),
            None,
            None,
            at(0)
        ));
        assert!(state.stash.is_empty());
        assert!(exhaustion_in(&state, &ours, ANTHROPIC, None, at(10)).is_exhausted());
    }

    #[test]
    fn only_a_usage_limit_failure_carries_a_hit_to_record() {
        let ours = CredentialBinding::new("claude:1");
        let mut failure = AgentFailure::new(FailureClass::UsageLimit, "You've hit your limit");
        assert_eq!(usage_limit_of(&failure), None);
        failure.limit = Some(limit(&ours, "five_hour"));
        failure.reset_at = Some(at(3_600));
        assert_eq!(
            usage_limit_of(&failure),
            Some((limit(&ours, "five_hour"), Some(at(3_600))))
        );
        // Throttled, or a gateway's 401 (`Auth`, §16.9): never a latch.
        for class in [FailureClass::RateLimited, FailureClass::Auth] {
            failure.class = class;
            assert_eq!(usage_limit_of(&failure), None);
        }
    }

    #[test]
    fn another_login_at_the_location_drops_the_old_ones_evidence() {
        let settings = UsageLimitsSettings::default();
        let mut state = State::default();
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 40.0), &settings, at(0));
        let target = entry.target.clone();
        state.entries.insert("claude:1".into(), entry);
        let ours = CredentialBinding::new("claude:1");
        state.evidence.record_hit(
            &ours,
            ANTHROPIC,
            limit(&ours, "five_hour"),
            Some(at(3_600)),
            at(10),
        );
        state
            .evidence
            .note_account(&ours, Some(AccountIdentity("acct".into())));
        // The same login read again, still full: kept.
        let full = Some((ok(Some("acc"), 100.0), None));
        fold_into(&mut state, "claude:1", &target, 0, full, &settings, at(20));
        assert!(exhaustion_in(&state, &ours, ANTHROPIC, None, at(30)).is_exhausted());
        // Someone else signed in there.
        let other = Some((ok(Some("other"), 10.0), None));
        fold_into(&mut state, "claude:1", &target, 0, other, &settings, at(40));
        assert_eq!(
            exhaustion_in(&state, &ours, ANTHROPIC, None, at(50)),
            Exhaustion::Available
        );
        assert!(state.evidence.account(&ours).is_none());
    }

    #[test]
    fn another_way_into_the_location_drops_its_evidence() {
        let mut state = State::default();
        let entry = claude_entry();
        let mut found = found_of(&entry);
        state.entries.insert("claude:1".into(), entry);
        let ours = CredentialBinding::new("claude:1");
        state
            .evidence
            .record_hit(&ours, ANTHROPIC, limit(&ours, "five_hour"), None, at(0));
        // Found again as it was: kept.
        sync_entries(&mut state, vec![found.clone()]);
        assert!(state.evidence.get(&ours, ANTHROPIC).is_some());
        if let Target::Claude(location) = &mut found.target {
            location.keychain_account = "v".into();
        }
        sync_entries(&mut state, vec![found]);
        assert!(state.evidence.get(&ours, ANTHROPIC).is_none());
    }

    #[test]
    fn the_same_account_is_known_by_its_identity_or_its_login() {
        let mut state = State::default();
        let a = CredentialBinding::new("claude:a");
        let b = CredentialBinding::new("claude:b");
        let c = CredentialBinding::new("claude:c");
        assert!(same_account_in(&state, &a, &a));
        assert!(!same_account_in(&state, &a, &b));
        // Two homes whose reads named one login.
        for id in ["claude:a", "claude:b"] {
            let mut entry = claude_entry();
            entry.report.id = id.into();
            entry.fingerprint = Some("acc".into());
            state.entries.insert(id.into(), entry);
        }
        assert!(same_account_in(&state, &a, &b));
        // `AuthProbe`'s identities decide when both are known.
        state
            .evidence
            .note_account(&a, Some(AccountIdentity("one".into())));
        state
            .evidence
            .note_account(&b, Some(AccountIdentity("two".into())));
        assert!(!same_account_in(&state, &a, &b));
        state
            .evidence
            .note_account(&c, Some(AccountIdentity("one".into())));
        assert!(same_account_in(&state, &a, &c));
    }

    #[test]
    fn a_read_begun_for_the_old_account_folds_nothing_into_the_new_ones() {
        let settings = UsageLimitsSettings::default();
        let mut state = State {
            settings: Some(settings.clone()),
            ..State::default()
        };
        let mut entry = claude_entry();
        apply_attempt(&mut entry, ok(Some("acc"), 100.0), &settings, at(0));
        state.entries.insert("claude:1".into(), entry);
        let ours = CredentialBinding::new("claude:1");
        let one = Some(AccountIdentity("one".into()));
        // First sighting: what is known stays.
        assert!(!account_into(&mut state, &ours, one));
        assert!(exhaustion_in(&state, &ours, ANTHROPIC, None, at(10)).is_exhausted());

        // A confirmation goes out for the account signed in now…
        let Ok((target, listing, _)) = begin_confirmation_read(&mut state, "claude:1", at(20))
        else {
            panic!("a confirmation read should start");
        };
        assert!(state.entries["claude:1"].report.fetching);
        // …and another account signs in there before it is back.
        let two = Some(AccountIdentity("two".into()));
        assert!(account_into(&mut state, &ours, two));
        assert_eq!(state.entries["claude:1"].report.state, UsageState::NotFetched);
        let old = Some((ok(Some("acc"), 100.0), None));
        fold_into(&mut state, "claude:1", &target, listing, old, &settings, at(30));
        // The old login's answer only ended the read.
        let entry = &state.entries["claude:1"];
        assert!(!entry.report.fetching);
        assert_eq!(entry.report.state, UsageState::NotFetched);
        assert_eq!(
            exhaustion_in(&state, &ours, ANTHROPIC, None, at(40)),
            Exhaustion::Unknown
        );

        // The next confirmation reads afresh, and its answer counts.
        let later = CLAUDE_MIN_INTERVAL_MINS * 60 + 20;
        let Ok((_, fresh, _)) = begin_confirmation_read(&mut state, "claude:1", at(later)) else {
            panic!("a fresh confirmation read should start");
        };
        assert_eq!(fresh, listing + 1);
        let new = Some((ok(Some("acc2"), 100.0), None));
        fold_into(&mut state, "claude:1", &target, fresh, new, &settings, at(later));
        assert!(matches!(
            state.entries["claude:1"].report.state,
            UsageState::Available(_)
        ));
    }
}
