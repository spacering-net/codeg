//! What v0.60.0 saved about what an agent runs on, made into sources. The
//! part SQL can do is the migration `m20261226_000001_sources`.
//!
//! It kept a model provider picked for an agent, and variables: ones the user
//! typed, and copies of what the CLI's own settings and the provider said, so
//! the database alone can't tell which counted. [`ran_on`] lays them over each
//! other as a launch did, beside the CLI's own files, and [`plan`] judges by
//! the outcome alone:
//!
//! - it ran on the provider: a source on that provider, first in the list;
//! - on an address or a key the CLI doesn't have itself: the model provider
//!   that has both, a new one when there is none, or the vendor's key for an
//!   agent that takes no other;
//! - on the CLI's own settings: nothing, `sources::own` finds those. A
//!   provider that was picked and not used is listed behind them. A key of
//!   Codeg's environment counts among them: it is never saved, and an address
//!   it was sent to stays in the agent's variables.
//!
//! What moved leaves the agent's variables, and so do copies of the CLI's own
//! settings, which would hide a change made there. Conversations, automations
//! and the rest that ran on the agent as it was go on with the source it
//! became, and remember where it leads ([`remember_routes`]). What a CLI's own
//! files hold stays, but for a provider's key in Codex's `auth.json` beside a
//! ChatGPT login ([`codex::move_key`]).
//!
//! # When it runs
//!
//! [`run`] at startup, before any agent can launch, until it has succeeded
//! once ([`DONE_KEY`]). Each agent's rows are one transaction, which notes that
//! they are done ([`AGENTS_DONE_KEY`]): what was saved for it is gone then, and
//! judged a second time it could come out differently. Codex's files go before
//! its rows: they say the same afterwards, so one broken off between the two
//! comes to the same result when it is done again. What failed is tried again
//! at the next start.
//!
//! What changes is copied first, and nothing changes without the copy. Until
//! an agent's row is converted it names the provider picked for it, and the
//! resolver refuses to start the agent (`Availability::NotConverted`): without
//! that provider it would run on whatever else there is.
//!
//! A restored backup from before brings no marker. A config-sync import ends
//! with [`carry_imported`], in the import's own transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use codeg_protocol::agent::{AccountMode, AgentInstanceId, KeyForm, LastRoute, SourceType};

use crate::acp::claude_model_picker as picker;
use crate::acp::codex_catalog_commit::{CatalogError, AUTH_REL, CODEG_PROVIDER, CONFIG_REL};
use crate::acp::provider_binding::ResolvedBinding;
use crate::agents::catalog;
use crate::agents::resolver::is_credential_var;
use crate::app_error::AppCommandError;
use crate::commands::sources::free_id;
use crate::db::entities::{
    agent_instance, agent_setting, app_metadata, conversation, conversation_source, folder,
    model_provider,
};
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{
    self, account_mode_wire, id_of, InstancePatch, NewInstance,
};
use crate::db::service::agent_setting_service::{self, ProviderBindingColumns};
use crate::db::service::model_provider_service::{self, ProviderFields};
use crate::db::service::{app_metadata_service, conversation_source_service};
use crate::db::{begin_write, AppDatabase};
use crate::models::agent::AgentType;
use crate::models::model_provider::{endpoint_url, host_of, key_hint, ProviderEndpoint};
use crate::parsers::codex::CodexParser;
use crate::sources::route;
use ran_on::{
    by_itself, goes_along, is_route, names, same_url, Endpoint, Env, Host, Launch, Terminal,
};

mod codex;
mod ran_on;
#[cfg(test)]
mod tests;

/// `app_metadata` key: [`run`] has converted this database.
pub const DONE_KEY: &str = "source_conversion";

/// `app_metadata` key, until [`DONE_KEY`] is there: the agents whose rows are
/// converted.
pub const AGENTS_DONE_KEY: &str = "source_conversion.agents";

/// `app_metadata` keys, one per agent that changed: what its page tells the
/// user once.
const NOTE_PREFIX: &str = "sources.upgrade_note.";

/// Under the data directory: what was there before, one folder per run that
/// changed something. It holds keys, as the database does.
const BACKUPS_DIR: &str = "before-sources";

/// `(table, column)`: where a source is named that work is fixed to.
const FIXED: &[(&str, &str)] = &[
    ("automation", "agent_instance"),
    ("assistant", "agent_instance"),
    ("chat_channel_sender_context", "current_agent_instance"),
    ("personal_agent", "agent_instance"),
    ("personal_agent", "work_agent_instance"),
];

/// How many conversations one statement names.
const AT_ONCE: usize = 500;

/// The providers the interface knows by name (`src/lib/provider-presets.ts`),
/// for the ones made here: `(preset, name, address)`.
const PRESETS: &[(&str, &str, &str)] = &[
    ("anthropic", "Anthropic", "https://api.anthropic.com"),
    ("openai", "OpenAI", "https://api.openai.com/v1"),
    (
        "gemini",
        "Google Gemini",
        "https://generativelanguage.googleapis.com",
    ),
    ("deepseek", "DeepSeek", "https://api.deepseek.com/anthropic"),
    ("moonshot-cn", "Kimi", "https://api.moonshot.cn/anthropic"),
    ("moonshot", "Kimi", "https://api.moonshot.ai/anthropic"),
    (
        "zhipu",
        "Zhipu GLM",
        "https://open.bigmodel.cn/api/anthropic",
    ),
    ("zai", "Z.ai", "https://api.z.ai/api/anthropic"),
    (
        "bailian",
        "Alibaba Bailian (Qwen)",
        "https://dashscope.aliyuncs.com/apps/anthropic",
    ),
    (
        "qwen",
        "Alibaba Model Studio (Qwen)",
        "https://dashscope-intl.aliyuncs.com/apps/anthropic",
    ),
    (
        "minimax-cn",
        "MiniMax",
        "https://api.minimaxi.com/anthropic",
    ),
    ("minimax", "MiniMax", "https://api.minimax.io/anthropic"),
    ("openrouter", "OpenRouter", "https://openrouter.ai/api"),
];

#[derive(Debug, thiserror::Error)]
enum ConversionError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("{}: {message}", path.display())]
    File { path: PathBuf, message: String },
    #[error("Codex's files: {0}")]
    Codex(CatalogError),
}

/// Convert this database, once. Call it as soon as the database is open and
/// `native_cutover::run` is through, before anything can launch an agent.
/// Never fails a start: what could not be converted is logged and tried again
/// at the next one.
#[codeg_macros::boxed_async]
pub async fn run(conn: &DatabaseConnection, data_dir: &Path) {
    match app_metadata_service::get_value(conn, DONE_KEY).await {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::source_conversion", %error, "could not tell whether the agents were converted to sources");
            return;
        }
    }
    let Some(host) = Host::this() else {
        tracing::warn!(target: "codeg_lib::source_conversion", "no home directory: the agents are converted to sources at a later start");
        return;
    };
    if !convert(conn, data_dir, &host).await {
        return;
    }
    if let Err(error) = remember_routes(conn, data_dir).await {
        tracing::warn!(target: "codeg_lib::source_conversion", %error, "what the conversations ran on was not kept; trying again at the next start");
        return;
    }
    if let Err(error) = finish(conn).await {
        tracing::warn!(target: "codeg_lib::source_conversion", %error, "could not record that the agents were converted to sources");
    }
}

/// Everything is converted: one marker says so for all agents.
async fn finish(conn: &DatabaseConnection) -> Result<(), DbError> {
    let tx = begin_write(conn).await?;
    app_metadata_service::upsert_value(&tx, DONE_KEY, "done").await?;
    app_metadata::Entity::delete_many()
        .filter(app_metadata::Column::Key.eq(AGENTS_DONE_KEY))
        .exec(&tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// The agents whose rows are converted, as [`AgentType::as_wire`] names them.
async fn agents_done(conn: &DatabaseConnection) -> Result<BTreeSet<String>, DbError> {
    let raw = app_metadata_service::get_value(conn, AGENTS_DONE_KEY).await?;
    Ok(raw
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default())
}

/// [`run`] on a computer of the caller's; `false` when something is left.
async fn convert(conn: &DatabaseConnection, data_dir: &Path, host: &Host) -> bool {
    let rows = match agent_setting_service::list(conn).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::source_conversion", %error, "agents not converted to sources; trying again at the next start");
            return false;
        }
    };
    let mut backup = Backup::in_dir(data_dir);
    let mut complete = true;
    for row in rows {
        let Ok(kind) = serde_json::from_str::<AgentType>(&row.agent_type) else {
            continue;
        };
        if let Err(error) = convert_agent(conn, data_dir, kind, row, host, &mut backup).await {
            complete = false;
            tracing::warn!(target: "codeg_lib::source_conversion", agent = %kind.as_wire(), %error, "not converted to sources; trying again at the next start");
        }
    }
    if let Err(error) = convert_accounts(conn, &mut backup).await {
        complete = false;
        tracing::warn!(target: "codeg_lib::source_conversion", %error, "added accounts with a key not converted; trying again at the next start");
    }
    if let Err(error) = attribute_codex_conversations(conn, host).await {
        complete = false;
        tracing::warn!(target: "codeg_lib::source_conversion", %error, "Codex conversations not told apart; trying again at the next start");
    }
    complete
}

async fn convert_agent(
    conn: &DatabaseConnection,
    data_dir: &Path,
    kind: AgentType,
    row: agent_setting::Model,
    host: &Host,
    backup: &mut Backup,
) -> Result<(), ConversionError> {
    let saved = Saved::read(conn, kind, row).await?;
    let terminal = Terminal::read(kind, &saved.env, host);
    // Files nobody can write to are no reason to leave the rows as they are,
    // nor are converted rows one to leave the files.
    let moved = match &terminal.codex {
        Some(files) => move_codex_key(conn, files, &saved, backup).await,
        None => Ok(()),
    };
    let mut done = agents_done(conn).await?;
    if !done.insert(kind.as_wire().into_owned()) {
        return moved;
    }
    let plan = plan(&saved, &terminal);
    let changes = plan.changes(&saved);
    if changes {
        let sources = agent_instance_service::list_rows(conn, Some(kind), true).await?;
        backup.rows(&file_name(kind), Some(&saved.row), &sources)?;
    }
    let tx = begin_write(conn).await.map_err(DbError::from)?;
    if changes {
        carry(&tx, data_dir, &saved, plan, Arrival::Upgrade).await?;
    }
    app_metadata_service::upsert_value(&tx, AGENTS_DONE_KEY, &json!(done).to_string()).await?;
    tx.commit().await.map_err(DbError::from)?;
    if changes {
        tracing::info!(target: "codeg_lib::source_conversion", agent = %kind.as_wire(), "converted to sources");
    }
    moved
}

/// A provider's key that lies in Codex's `auth.json` beside a login goes to
/// `config.toml`. The provider is the one picked for Codex, or one in its list:
/// where this failed before, the pick is gone and its source is there.
async fn move_codex_key(
    conn: &DatabaseConnection,
    files: &codex::Files,
    saved: &Saved,
    backup: &mut Backup,
) -> Result<(), ConversionError> {
    let mut providers = listed_endpoints(conn, saved.kind).await?;
    providers.extend(saved.bound.as_ref().map(|bound| bound.endpoint.clone()));
    let Some(provider) = files.key_to_move(&providers) else {
        return Ok(());
    };
    for name in [CONFIG_REL, AUTH_REL] {
        backup.file(&files.home.join(name), &format!("codex-{name}"))?;
    }
    codex::move_key(&files.home, provider)
        .await
        .map_err(ConversionError::Codex)
}

/// Where `kind`'s sources on a model provider lead.
async fn listed_endpoints(
    conn: &DatabaseConnection,
    kind: AgentType,
) -> Result<Vec<Endpoint>, DbError> {
    let mut endpoints = Vec::new();
    for row in agent_instance_service::added_rows(conn, Some(kind), false).await? {
        let Some(id) = row.model_provider_id else {
            continue;
        };
        let provider = model_provider::Entity::find_by_id(id).one(conn).await?;
        endpoints.extend(provider.and_then(|provider| {
            let protocol = row.model_provider_protocol.as_deref();
            let binding = ResolvedBinding::of(kind, protocol, None, &provider)?;
            Some(endpoint_of(&binding, &provider))
        }));
    }
    Ok(endpoints)
}

/// Convert the agent settings of `kinds` a config-sync import wrote the way
/// v0.60.0 had them, in the import's transaction. They are another computer's,
/// so no file of this one is looked at. A source that is there already stays
/// as the user has it here.
pub async fn carry_imported<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    kinds: &[AgentType],
) -> Result<(), DbError> {
    for &kind in kinds {
        let quoted = serde_json::to_string(&kind)
            .map_err(|error| DbError::Validation(format!("agent type: {error}")))?;
        let row = agent_setting::Entity::find()
            .filter(agent_setting::Column::AgentType.eq(quoted))
            .one(conn)
            .await?;
        let Some(row) = row else {
            continue;
        };
        let saved = Saved::read(conn, kind, row).await?;
        let plan = plan(&saved, &Terminal::default());
        if plan.changes(&saved) {
            carry(conn, data_dir, &saved, plan, Arrival::Import).await?;
        }
    }
    Ok(())
}

// ── what was saved, and what becomes of it ──────────────────────────────────

/// What v0.60.0 saved for one agent.
struct Saved {
    kind: AgentType,
    row: agent_setting::Model,
    /// The agent's variables, as a launch read them: none at all when one
    /// isn't text.
    env: Env,
    /// They could be read, so they can be written.
    readable: bool,
    bound: Option<Bound>,
    /// The ids Codeg added to Claude Code's model menu without a provider.
    picked: Vec<String>,
}

/// The model provider picked for an agent.
struct Bound {
    name: String,
    /// With the format that was really spoken.
    columns: ProviderBindingColumns,
    endpoint: Endpoint,
}

impl Saved {
    async fn read<C: ConnectionTrait>(
        conn: &C,
        kind: AgentType,
        row: agent_setting::Model,
    ) -> Result<Self, DbError> {
        let env = match row.env_json.as_deref() {
            None => Some(Env::new()),
            Some(raw) => serde_json::from_str::<Env>(raw).ok(),
        };
        let provider = match row.model_provider_id {
            Some(id) if names(kind).is_some() => {
                model_provider::Entity::find_by_id(id).one(conn).await?
            }
            _ => None,
        };
        let bound = provider.and_then(|provider| {
            let binding = ResolvedBinding::of(
                kind,
                row.model_provider_protocol.as_deref(),
                row.model_provider_model.as_deref(),
                &provider,
            )?;
            Some(Bound {
                endpoint: endpoint_of(&binding, &provider),
                columns: ProviderBindingColumns {
                    provider_id: Some(provider.id),
                    protocol: Some(binding.protocol.as_str().to_owned()),
                    model: binding.model,
                },
                name: provider.name,
            })
        });
        let picked = match kind {
            AgentType::ClaudeCode => {
                app_metadata_service::get_value_conn(conn, picker::METADATA_KEY).await?
            }
            _ => None,
        };
        Ok(Self {
            kind,
            row,
            readable: env.is_some(),
            env: env.unwrap_or_default(),
            bound,
            picked: picked.map(|raw| picker::decode(&raw)).unwrap_or_default(),
        })
    }
}

fn endpoint_of(binding: &ResolvedBinding, provider: &model_provider::Model) -> Endpoint {
    Endpoint {
        protocol: binding.protocol,
        base_url: binding.base_url.clone(),
        key: key_of(provider).to_owned(),
        as_api_key: false,
    }
}

/// Empty for a provider without a key.
fn key_of(provider: &model_provider::Model) -> &str {
    model_provider_service::key_of(provider).unwrap_or_default()
}

/// What an agent runs on from now on.
enum GoesOn {
    /// Its CLI's own settings.
    Own {
        /// The provider that was picked for it and not used.
        behind: Option<ProviderBindingColumns>,
        /// The address or key it ran on, for the note.
        ran_on: Option<String>,
    },
    /// The provider picked for it.
    Provider {
        binding: ProviderBindingColumns,
        name: String,
        env: Env,
    },
    /// An address and a key only Codeg had.
    Address {
        endpoint: Endpoint,
        model: Option<String>,
        env: Env,
    },
    /// A key its vendor gave, with what goes with it.
    Key { key: String, env: Env },
}

struct Plan {
    goes_on: GoesOn,
    /// What stays of the agent's variables.
    env: Env,
}

impl Plan {
    fn own(env: Env, ran_on: Option<String>) -> Self {
        Self {
            goes_on: GoesOn::Own {
                behind: None,
                ran_on,
            },
            env,
        }
    }

    fn changes(&self, saved: &Saved) -> bool {
        let row = &saved.row;
        let was_bound = row.model_provider_id.is_some()
            || row.model_provider_protocol.is_some()
            || row.model_provider_model.is_some();
        was_bound
            || (saved.readable && self.env != saved.env)
            || !matches!(self.goes_on, GoesOn::Own { .. })
    }
}

fn plan(saved: &Saved, terminal: &Terminal) -> Plan {
    if saved.kind == AgentType::Codex {
        return plan_codex(saved, terminal);
    }
    if names(saved.kind).is_some() {
        return plan_routed(saved, terminal);
    }
    match catalog::own_key(saved.kind) {
        Some(form) => plan_vendors_key(saved, form, terminal),
        None => Plan::own(saved.env.clone(), None),
    }
}

/// An agent that takes an address and a key in its environment.
fn plan_routed(saved: &Saved, terminal: &Terminal) -> Plan {
    let kind = saved.kind;
    let bound = saved.bound.as_ref();
    let bound_endpoint = bound.map(|bound| &bound.endpoint);
    let before = Launch::before(kind, &saved.env, bound_endpoint, terminal);
    let ran_on = before.endpoint(kind, bound_endpoint);
    let mut left = saved.env.clone();
    left.retain(|name, _| !goes_along(kind, name));

    let on_bound = bound
        .zip(ran_on.as_ref())
        .filter(|(bound, ran_on)| ran_on.is(&bound.endpoint));
    if let Some((bound, endpoint)) = on_bound {
        return Plan {
            goes_on: GoesOn::Provider {
                binding: ProviderBindingColumns {
                    model: before.model(kind, bound.columns.model.as_deref(), &[]),
                    ..bound.columns.clone()
                },
                name: bound.name.clone(),
                env: before.extras(kind, endpoint),
            },
            env: left,
        };
    }

    let by_itself = by_itself(kind, left.clone(), terminal) == ran_on;
    // Such a key stays where it is, and what was saved goes on beside it.
    let inherited_key = ran_on
        .as_ref()
        .filter(|ran_on| !by_itself && before.inherited_key(kind, &ran_on.key));
    if let Some(endpoint) = &ran_on {
        if before.was_given_one(kind) && !by_itself && inherited_key.is_none() {
            let at_gateway = before.get("ANTHROPIC_BASE_URL").is_some();
            let picked: &[String] = if at_gateway { &saved.picked } else { &[] };
            return Plan {
                goes_on: GoesOn::Address {
                    endpoint: endpoint.clone(),
                    model: before.model(kind, None, picked),
                    env: before.extras(kind, endpoint),
                },
                env: left,
            };
        }
    }

    let mut env = saved.env.clone();
    // Copies: of what the CLI runs on by itself, and of its settings.
    env.retain(|name, value| {
        !(ran_on.is_some() && by_itself && is_route(kind, name))
            && (is_proxy(name) || !terminal.says(name, value))
    });
    if let (Some(bound), Some(names)) = (bound, names(kind)) {
        let endpoint = &bound.endpoint;
        env.retain(|name, value| {
            !(name == names.url && same_url(value, &endpoint.base_url))
                && !(name == names.key && value.trim() == endpoint.key)
        });
        // Its login or the inherited key went to the provider's address, and
        // goes on to.
        let went_there = before.sends_login_to(kind, &endpoint.base_url)
            || inherited_key.is_some_and(|ran_on| same_url(&ran_on.base_url, &endpoint.base_url));
        if went_there && !terminal.names(names.url) {
            env.insert(names.url.to_owned(), endpoint.base_url.clone());
        }
    }
    let label = ran_on
        .filter(|_| before.was_given_one(kind))
        .map(|endpoint| shown_host(&endpoint.base_url));
    Plan {
        goes_on: GoesOn::Own {
            behind: bound.map(|bound| bound.columns.clone()),
            ran_on: label,
        },
        env,
    }
}

/// Codex takes neither from its environment, but for a variable its
/// `config.toml` names for the key: what is saved there is only a copy.
fn plan_codex(saved: &Saved, terminal: &Terminal) -> Plan {
    let files = terminal.codex.as_ref();
    let var = |name: &str| terminal.variable(&saved.env, name);
    let key_variable = files.and_then(codex::Files::key_variable);
    let mut env = saved.env.clone();
    env.retain(|name, value| {
        !goes_along(saved.kind, name)
            || key_variable == Some(name.as_str())
            || (saved.bound.is_none() && !terminal.says(name, value))
    });
    let goes_on = match &saved.bound {
        // Without the files there is no telling, and the provider was picked.
        Some(bound) if files.is_none_or(|files| files.runs_on(&bound.endpoint, var)) => {
            GoesOn::Provider {
                binding: bound.columns.clone(),
                name: bound.name.clone(),
                env: Env::new(),
            }
        }
        Some(bound) => GoesOn::Own {
            behind: Some(bound.columns.clone()),
            ran_on: None,
        },
        None => GoesOn::Own {
            behind: None,
            ran_on: names(saved.kind)
                .and_then(|names| saved.env.get(names.url))
                .filter(|url| terminal.says("OPENAI_BASE_URL", url))
                .map(|url| shown_host(url)),
        },
    };
    Plan { goes_on, env }
}

/// An agent that takes nothing but its vendor's key.
fn plan_vendors_key(saved: &Saved, form: &KeyForm, terminal: &Terminal) -> Plan {
    let mut env = saved.env.clone();
    let key = env.get(&form.env).map(|key| key.trim().to_owned());
    let Some(key) = key.filter(|key| !key.is_empty()) else {
        return Plan::own(env, None);
    };
    // Its settings come before the variable; one Codeg started with is passed
    // on anyway.
    if terminal.names(&form.env) || terminal.inherits(&form.env, &key) {
        env.remove(&form.env);
        return Plan::own(env, Some(shown_key(&key)));
    }
    let (with_it, left): (Env, Env) = env.into_iter().partition(|(name, _)| {
        *name == form.env
            || form.extra.contains(name)
            // Not Codeg's own note of how the user signs in.
            || (is_credential_var(saved.kind, name, false) && !name.ends_with("_AUTH_MODE"))
    });
    Plan {
        goes_on: GoesOn::Key { key, env: with_it },
        env: left,
    }
}

fn is_proxy(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with("_proxy")
}

fn shown_host(url: &str) -> String {
    host_of(url).unwrap_or_else(|| url.trim().to_owned())
}

fn shown_key(key: &str) -> String {
    format!("••••{}", key_hint(key).unwrap_or_default())
}

// ── writing it ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrival {
    /// This computer's own database.
    Upgrade,
    /// Another's settings, laid over it.
    Import,
}

/// Write what `plan` says, in the caller's transaction.
async fn carry<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    saved: &Saved,
    plan: Plan,
    arrival: Arrival,
) -> Result<(), DbError> {
    let kind = saved.kind;
    let mut note = None;
    let source = match plan.goes_on {
        GoesOn::Own { behind, ran_on } => {
            match behind {
                Some(binding) => put_behind(conn, data_dir, kind, binding).await?,
                None => note = ran_on.map(|label| (label.clone(), label)),
            }
            None
        }
        GoesOn::Provider { binding, name, env } => {
            note = Some((name.clone(), name.clone()));
            Some(on_provider(conn, data_dir, kind, binding, &name, env).await?)
        }
        GoesOn::Address {
            endpoint,
            model,
            env,
        } => {
            let provider = provider_at(conn, &endpoint).await?;
            note = Some((shown_host(&endpoint.base_url), provider.name.clone()));
            let binding = ProviderBindingColumns {
                provider_id: Some(provider.id),
                protocol: Some(endpoint.protocol.as_str().to_owned()),
                model,
            };
            Some(on_provider(conn, data_dir, kind, binding, &provider.name, env).await?)
        }
        GoesOn::Key { key, env } => {
            let label = shown_key(&key);
            note = Some((label.clone(), label));
            Some(on_key(conn, data_dir, kind, &key, env).await?)
        }
    };
    if let Some((id, new)) = source {
        if new || arrival == Arrival::Upgrade {
            put_first(conn, kind, &id).await?;
        }
        if arrival == Arrival::Upgrade {
            point_at(conn, kind, &id).await?;
        }
    }
    clear_saved(conn, saved, &plan.env).await?;
    if let Some((from, to)) = note.filter(|_| arrival == Arrival::Upgrade) {
        let value = json!({ "from": from, "to": to }).to_string();
        let key = format!("{NOTE_PREFIX}{}", kind.as_wire());
        app_metadata_service::upsert_value(conn, &key, &value).await?;
    }
    Ok(())
}

/// The slug of a new source of `kind` ([`free_id`]).
async fn new_slug<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    kind: AgentType,
    wish: &str,
) -> Result<String, DbError> {
    let id = free_id(conn, data_dir, kind, wish).await?;
    Ok(id.slug().unwrap_or_default().to_owned())
}

/// `kind`'s source on a provider, and whether it is new. One that is there
/// keeps its own settings.
async fn on_provider<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    kind: AgentType,
    binding: ProviderBindingColumns,
    name: &str,
    env: Env,
) -> Result<(AgentInstanceId, bool), DbError> {
    if let Some(id) = binding.provider_id {
        if let Some(row) = agent_instance_service::of_provider(conn, kind, id).await? {
            return Ok((id_of(&row)?, false));
        }
    }
    let slug = new_slug(conn, data_dir, kind, name).await?;
    let new = NewInstance {
        env,
        ..NewInstance::provider(kind, slug, binding)
    };
    let row = agent_instance_service::create_in(conn, new).await?;
    Ok((id_of(&row)?, true))
}

/// The same for a key of `kind`'s vendor.
async fn on_key<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    kind: AgentType,
    key: &str,
    env: Env,
) -> Result<(AgentInstanceId, bool), DbError> {
    let var = catalog::own_key(kind).map(|form| form.env.as_str());
    for row in agent_instance_service::added_rows(conn, Some(kind), false).await? {
        let its_env = env_of(&row);
        let its_key = var.and_then(|var| its_env.get(var));
        if its_key.is_some_and(|its_key| its_key.trim() == key) {
            return Ok((id_of(&row)?, false));
        }
    }
    let slug = new_slug(conn, data_dir, kind, "api-key").await?;
    let row =
        agent_instance_service::create_in(conn, NewInstance::key(kind, slug, env)).await?;
    Ok((id_of(&row)?, true))
}

fn env_of(row: &agent_instance::Model) -> Env {
    row.env_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

/// A provider that was picked and not used: the agent's own settings go on
/// being what it runs on, and the provider waits for the user behind them.
async fn put_behind<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    kind: AgentType,
    binding: ProviderBindingColumns,
) -> Result<(), DbError> {
    let own = AgentInstanceId::default_for(kind);
    if agent_instance_service::get_row(conn, &own).await?.is_none() {
        agent_instance_service::insert_own(conn, kind, true).await?;
    }
    let Some(provider_id) = binding.provider_id else {
        return Ok(());
    };
    let there = agent_instance_service::of_provider(conn, kind, provider_id).await?;
    if there.is_some() {
        return Ok(());
    }
    let name = model_provider::Entity::find_by_id(provider_id)
        .one(conn)
        .await?
        .map(|provider| provider.name)
        .unwrap_or_default();
    let slug = new_slug(conn, data_dir, kind, &name).await?;
    let new = NewInstance {
        auto_use: false,
        ..NewInstance::provider(kind, slug, binding)
    };
    agent_instance_service::create_in(conn, new).await?;
    Ok(())
}

/// The model provider with this address and key, made when there is none.
async fn provider_at<C: ConnectionTrait>(
    conn: &C,
    endpoint: &Endpoint,
) -> Result<model_provider::Model, DbError> {
    let there = model_provider::Entity::find()
        .order_by_asc(model_provider::Column::Id)
        .all(conn)
        .await?
        .into_iter()
        .find(|provider| {
            key_of(provider) == endpoint.key
                && endpoint_url(provider, endpoint.protocol)
                    .is_some_and(|url| same_url(&url, &endpoint.base_url))
        });
    if let Some(provider) = there {
        return Ok(provider);
    }
    let preset = PRESETS
        .iter()
        .find(|(_, _, url)| same_url(url, &endpoint.base_url))
        .map(|(id, name, _)| (*id, *name));
    let fields = ProviderFields {
        name: match preset {
            Some((_, name)) => name.to_owned(),
            None => shown_host(&endpoint.base_url),
        },
        api_key: endpoint.key.clone(),
        endpoints: vec![ProviderEndpoint {
            protocol: endpoint.protocol,
            base_url: endpoint.base_url.trim().to_owned(),
        }],
        preset_id: preset.map(|(id, _)| id.to_owned()),
        no_key: endpoint.key.is_empty(),
        ..ProviderFields::default()
    };
    model_provider_service::create(conn, fields).await
}

/// Put `id` in the place of the kind's own settings, which go behind the
/// others, for the user to pick.
async fn put_first<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    id: &AgentInstanceId,
) -> Result<(), DbError> {
    let own = AgentInstanceId::default_for(kind);
    let rows = agent_instance_service::list_rows(conn, Some(kind), false).await?;
    let mut order = Vec::new();
    match rows.iter().find(|row| row.slug.is_none()) {
        Some(as_own) => {
            let flags = InstancePatch {
                enabled: Some(as_own.enabled),
                auto_use: Some(as_own.auto_use),
                ..InstancePatch::default()
            };
            agent_instance_service::update_in(conn, id, flags).await?;
            let by_hand = InstancePatch {
                auto_use: Some(false),
                ..InstancePatch::default()
            };
            agent_instance_service::update_in(conn, &own, by_hand).await?;
            for row in &rows {
                let other = id_of(row)?;
                if other == own {
                    order.push(id.clone());
                } else if other != *id {
                    order.push(other);
                }
            }
            order.push(own);
        }
        None => order.push(id.clone()),
    }
    agent_instance_service::reorder_in(conn, kind, &order).await
}

/// What ran on the agent as it was goes on with `id`: the conversations, a
/// personal agent's session among them, and everything fixed to the kind's own
/// settings.
async fn point_at<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    id: &AgentInstanceId,
) -> Result<(), DbError> {
    let own = AgentInstanceId::default_for(kind).to_string();
    let id = id.to_string();
    for (table, column) in FIXED {
        conn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(r#"UPDATE "{table}" SET "{column}" = ? WHERE "{column}" = ?"#),
            [id.clone().into(), own.clone().into()],
        ))
        .await?;
    }
    let limited = folder::Entity::find()
        .filter(folder::Column::SourceLimitsJson.is_not_null())
        .all(conn)
        .await?;
    for row in limited {
        let Some(limits) = row
            .source_limits_json
            .as_deref()
            .and_then(|raw| with_limit_on(raw, kind, &own, &id))
        else {
            continue;
        };
        folder::Entity::update_many()
            .col_expr(folder::Column::SourceLimitsJson, Expr::value(limits))
            .filter(folder::Column::Id.eq(row.id))
            .exec(conn)
            .await?;
    }
    // Codex ties a conversation to the provider it began with, and the one its
    // files name now needn't be that: see `attribute_codex_conversations`.
    if kind == AgentType::Codex {
        return Ok(());
    }
    // A session `id` has a conversation of already stays where it is: each
    // source has one of a session at most.
    let wire = kind.as_wire().into_owned();
    conn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"UPDATE OR IGNORE "conversation" SET "agent_instance" = ?
           WHERE "agent_type" = ? AND ("agent_instance" IS NULL OR "agent_instance" = ?)"#,
        [id.clone().into(), wire.clone().into(), own.into()],
    ))
    .await?;
    // A personal agent resumes its open session on the source noted here.
    conn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"UPDATE "personal_agent_segment" SET "agent_instance" = ?
           WHERE "agent_instance" IS NULL AND "ended_at" IS NULL AND "conversation_id" IN
             (SELECT "id" FROM "conversation" WHERE "agent_type" = ? AND "agent_instance" = ?)"#,
        [id.clone().into(), wire.into(), id.into()],
    ))
    .await?;
    Ok(())
}

/// A folder's limits with `id` for `own`; `None` when they don't name it.
fn with_limit_on(raw: &str, kind: AgentType, own: &str, id: &str) -> Option<String> {
    let mut limits: Map<String, Value> = serde_json::from_str(raw).ok()?;
    let ids = limits.get_mut(&*kind.as_wire())?.as_array_mut()?;
    let place = ids.iter().position(|there| there.as_str() == Some(own))?;
    ids[place] = Value::from(id);
    Some(Value::Object(limits).to_string())
}

/// The agent's row without the provider picked for it, and with what stays of
/// its variables.
async fn clear_saved<C: ConnectionTrait>(
    conn: &C,
    saved: &Saved,
    env: &Env,
) -> Result<(), DbError> {
    let mut update = agent_setting::Entity::update_many()
        .col_expr(
            agent_setting::Column::ModelProviderId,
            Expr::value(Option::<i32>::None),
        )
        .col_expr(
            agent_setting::Column::ModelProviderProtocol,
            Expr::value(Option::<String>::None),
        )
        .col_expr(
            agent_setting::Column::ModelProviderModel,
            Expr::value(Option::<String>::None),
        )
        .col_expr(agent_setting::Column::UpdatedAt, Expr::value(Utc::now()));
    if saved.readable && *env != saved.env {
        let kept = (!env.is_empty()).then(|| json!(env).to_string());
        update = update.col_expr(agent_setting::Column::EnvJson, Expr::value(kept));
    }
    update
        .filter(agent_setting::Column::Id.eq(saved.row.id))
        .exec(conn)
        .await?;
    Ok(())
}

// ── accounts, conversations ─────────────────────────────────────────────────

/// An account in the agent's own folder with an address and a key is a source
/// on a model provider. It keeps its id, so its conversations stay with it.
async fn convert_accounts(
    conn: &DatabaseConnection,
    backup: &mut Backup,
) -> Result<(), ConversionError> {
    let rows = agent_instance_service::added_rows(conn, None, false).await?;
    let here = |row: &&agent_instance::Model| {
        row.source_type == SourceType::Login.as_str()
            && row.account_mode.as_deref() == Some(account_mode_wire(AccountMode::SameFolder))
    };
    for row in rows.iter().filter(here) {
        let id = id_of(row)?;
        let kind = id.kind();
        let terminal = Terminal::default();
        let launch = Launch::own(env_of(row), &terminal);
        let endpoint = match kind {
            AgentType::Codex => launch.openai(),
            _ => launch.endpoint(kind, None),
        };
        let Some(endpoint) = endpoint.filter(|endpoint| !endpoint.key.is_empty()) else {
            continue;
        };
        let mut left = env_of(row);
        left.retain(|name, _| !goes_along(kind, name));
        left.extend(launch.extras(kind, &endpoint));

        let tx = begin_write(conn).await.map_err(DbError::from)?;
        let provider = provider_at(&tx, &endpoint).await?;
        let taken = agent_instance_service::of_provider(&tx, kind, provider.id).await?;
        if taken.is_some() {
            // Another one has that place. This one works as it is.
            continue;
        }
        backup.rows(&file_name_of(&id), None, std::slice::from_ref(row))?;
        let kept = (!left.is_empty()).then(|| json!(left).to_string());
        agent_instance::Entity::update_many()
            .col_expr(
                agent_instance::Column::SourceType,
                Expr::value(SourceType::Provider.as_str()),
            )
            .col_expr(
                agent_instance::Column::ModelProviderId,
                Expr::value(provider.id),
            )
            .col_expr(
                agent_instance::Column::ModelProviderProtocol,
                Expr::value(endpoint.protocol.as_str()),
            )
            .col_expr(
                agent_instance::Column::ModelProviderModel,
                Expr::value(launch.model(kind, None, &[])),
            )
            .col_expr(agent_instance::Column::EnvJson, Expr::value(kept))
            .col_expr(agent_instance::Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(agent_instance::Column::Id.eq(row.id.clone()))
            .exec(&tx)
            .await
            .map_err(DbError::from)?;
        tx.commit().await.map_err(DbError::from)?;
    }
    Ok(())
}

/// Codex notes in a session's file which provider it runs on. A conversation
/// on the one `config.toml` names now is the own settings'. The others keep no
/// source, and the user is asked when one goes on: `codeg` was every provider
/// ever picked, and the rest are gone from the settings.
async fn attribute_codex_conversations(
    conn: &DatabaseConnection,
    host: &Host,
) -> Result<(), ConversionError> {
    let kind = AgentType::Codex;
    let open = conversation::Entity::find()
        .filter(conversation::Column::AgentType.eq(kind.as_wire().into_owned()))
        .filter(conversation::Column::AgentInstance.is_null())
        .filter(conversation::Column::ExternalId.is_not_null())
        .all(conn)
        .await
        .map_err(DbError::from)?;
    let threads: HashSet<String> = open.into_iter().filter_map(|row| row.external_id).collect();
    if threads.is_empty() {
        return Ok(());
    }
    let env = agent_setting_service::get_by_agent_type(conn, kind)
        .await?
        .and_then(|row| serde_json::from_str::<Env>(&row.env_json?).ok())
        .unwrap_or_default();
    let home = host.dir(&env, "CODEX_HOME", ".codex");
    let own = tokio::task::spawn_blocking(move || own_threads(&home, threads))
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::source_conversion", %error, "reading Codex's sessions broke off");
            Vec::new()
        });
    for threads in own.chunks(AT_ONCE) {
        conversation::Entity::update_many()
            .col_expr(
                conversation::Column::AgentInstance,
                Expr::value(AgentInstanceId::default_for(kind).to_string()),
            )
            .filter(conversation::Column::AgentType.eq(kind.as_wire().into_owned()))
            .filter(conversation::Column::AgentInstance.is_null())
            .filter(conversation::Column::ExternalId.is_in(threads.to_vec()))
            .exec(conn)
            .await
            .map_err(DbError::from)?;
    }
    Ok(())
}

/// Those of `threads` that began on the provider `home`'s config names now.
fn own_threads(home: &Path, threads: HashSet<String>) -> Vec<String> {
    let parser = CodexParser::for_home(home);
    let Some(provider) = parser.configured_provider().filter(|id| id != CODEG_PROVIDER) else {
        return Vec::new();
    };
    let of_threads: HashMap<String, String> = parser.thread_providers(&threads);
    of_threads
        .into_iter()
        .filter(|(_, its)| *its == provider)
        .map(|(thread, _)| thread)
        .collect()
}

/// Where a conversation's source leads now is what it last ran on: v0.60.0
/// would have gone on there too, or on nothing where only the login shell has
/// a key. Kept, so that own settings set up with something else later are
/// noticed. Nothing is kept where it can't be told, nor for a Codex
/// conversation without a source.
async fn remember_routes(conn: &DatabaseConnection, data_dir: &Path) -> Result<(), DbError> {
    let db = AppDatabase { conn: conn.clone() };
    for (source, conversations) in without_route(conn).await? {
        if let Some(route) = route::route_of(&db, data_dir, &source).await {
            keep_route(conn, &conversations, &route).await?;
        }
    }
    Ok(())
}

/// The conversations that began and remember no route yet, by the source they
/// are on.
async fn without_route(
    conn: &DatabaseConnection,
) -> Result<BTreeMap<AgentInstanceId, Vec<i32>>, DbError> {
    let known: HashSet<i32> = conversation_source::Entity::find()
        .select_only()
        .column(conversation_source::Column::ConversationId)
        .filter(conversation_source::Column::LastRouteJson.is_not_null())
        .into_tuple::<i32>()
        .all(conn)
        .await?
        .into_iter()
        .collect();
    let begun: Vec<(i32, String, Option<String>)> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::Id)
        .column(conversation::Column::AgentType)
        .column(conversation::Column::AgentInstance)
        .filter(conversation::Column::ExternalId.is_not_null())
        .order_by_asc(conversation::Column::Id)
        .into_tuple()
        .all(conn)
        .await?;
    let mut out: BTreeMap<AgentInstanceId, Vec<i32>> = BTreeMap::new();
    for (id, kind, source) in begun {
        let source = match source {
            Some(source) => source.parse::<AgentInstanceId>().ok(),
            None => AgentType::from_wire(&kind)
                .filter(|kind| *kind != AgentType::Codex)
                .map(AgentInstanceId::default_for),
        };
        if let Some(source) = source.filter(|_| !known.contains(&id)) {
            out.entry(source).or_default().push(id);
        }
    }
    Ok(out)
}

async fn keep_route(
    conn: &DatabaseConnection,
    conversations: &[i32],
    route: &LastRoute,
) -> Result<(), DbError> {
    let tx = begin_write(conn).await?;
    for id in conversations {
        conversation_source_service::set_last_route(&tx, *id, Some(route)).await?;
    }
    tx.commit().await?;
    Ok(())
}

// ── the backup ──────────────────────────────────────────────────────────────

/// What was there before a run, for whoever has to look something up.
struct Backup {
    root: PathBuf,
    /// This run's folder, made with the first thing in it.
    dir: Option<PathBuf>,
}

impl Backup {
    fn in_dir(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join(BACKUPS_DIR),
            dir: None,
        }
    }

    /// The rows a change is about to touch.
    fn rows(
        &mut self,
        name: &str,
        setting: Option<&agent_setting::Model>,
        sources: &[agent_instance::Model],
    ) -> Result<(), ConversionError> {
        let setting = setting.map(|row| {
            json!({
                "agent_type": row.agent_type,
                "env_json": row.env_json,
                "model_provider_id": row.model_provider_id,
                "model_provider_protocol": row.model_provider_protocol,
                "model_provider_model": row.model_provider_model,
            })
        });
        let sources: Vec<Value> = sources
            .iter()
            .map(|row| {
                json!({
                    "id": row.id,
                    "source_type": row.source_type,
                    "sort_order": row.sort_order,
                    "auto_use": row.auto_use,
                    "env_json": row.env_json,
                    "model_provider_id": row.model_provider_id,
                    "model_provider_protocol": row.model_provider_protocol,
                    "model_provider_model": row.model_provider_model,
                })
            })
            .collect();
        let rows = json!({ "agent_setting": setting, "agent_instance": sources });
        self.write(&format!("{name}.json"), format!("{rows:#}").as_bytes())
    }

    /// A copy of `file`, where there is one.
    fn file(&mut self, file: &Path, name: &str) -> Result<(), ConversionError> {
        match std::fs::read(file) {
            Ok(bytes) => self.write(name, &bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(failed(file, error)),
        }
    }

    fn write(&mut self, name: &str, bytes: &[u8]) -> Result<(), ConversionError> {
        if self.has(name, bytes) {
            return Ok(());
        }
        let dir = match &self.dir {
            Some(dir) => dir.clone(),
            None => {
                let dir = self.unused_dir();
                codeg_extension::platform::create_private_dir_all(&dir)
                    .map_err(|error| failed(&dir, error))?;
                self.dir.insert(dir).clone()
            }
        };
        let path = dir.join(name);
        codeg_extension::atomic::write_private_file(&path, bytes)
            .map_err(|error| failed(&path, error))
    }

    /// Whether an earlier run has kept the same: one that fails at every start
    /// would leave a copy each time.
    fn has(&self, name: &str, bytes: &[u8]) -> bool {
        let Ok(runs) = std::fs::read_dir(&self.root) else {
            return false;
        };
        runs.flatten()
            .any(|run| std::fs::read(run.path().join(name)).is_ok_and(|there| there == bytes))
    }

    /// Named by the time; another run may have had the same second.
    fn unused_dir(&self) -> PathBuf {
        let time = Utc::now().format("%Y%m%d-%H%M%S").to_string();
        let mut dir = self.root.join(&time);
        let mut next = 2;
        while dir.exists() {
            dir = self.root.join(format!("{time}-{next}"));
            next += 1;
        }
        dir
    }
}

fn failed(path: &Path, error: impl std::fmt::Display) -> ConversionError {
    ConversionError::File {
        path: path.to_owned(),
        message: error.to_string(),
    }
}

/// `custom:<id>` has a colon, which Windows takes in no file name.
fn file_name(kind: AgentType) -> String {
    kind.as_wire().replace(':', "-")
}

fn file_name_of(id: &AgentInstanceId) -> String {
    id.to_string().replace(':', "-")
}

// ── the note ────────────────────────────────────────────────────────────────

/// What an agent ran on before sources, and what that is in the list now; its
/// page says it once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpgradeNote {
    pub kind: AgentType,
    pub from: String,
    pub to: String,
}

#[derive(Deserialize)]
struct NoteLabels {
    from: String,
    to: String,
}

/// The notes the user hasn't put away.
#[codeg_macros::boxed_async]
pub async fn source_upgrade_notes(db: &AppDatabase) -> Result<Vec<UpgradeNote>, AppCommandError> {
    let rows = app_metadata::Entity::find()
        .filter(app_metadata::Column::Key.starts_with(NOTE_PREFIX))
        .filter(app_metadata::Column::DeletedAt.is_null())
        .order_by_asc(app_metadata::Column::Key)
        .all(&db.conn)
        .await
        .map_err(DbError::from)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let kind = AgentType::from_wire(row.key.strip_prefix(NOTE_PREFIX)?)?;
            let NoteLabels { from, to } = serde_json::from_str(&row.value).ok()?;
            Some(UpgradeNote { kind, from, to })
        })
        .collect())
}

/// The user has read `kind`'s.
#[codeg_macros::boxed_async]
pub async fn source_upgrade_note_seen(
    db: &AppDatabase,
    kind: AgentType,
) -> Result<(), AppCommandError> {
    Ok(drop_note(&db.conn, kind).await?)
}

/// `kind`'s is read, or what it tells of is no more.
pub(crate) async fn drop_note<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
) -> Result<(), DbError> {
    app_metadata::Entity::delete_many()
        .filter(app_metadata::Column::Key.eq(format!("{NOTE_PREFIX}{}", kind.as_wire())))
        .exec(conn)
        .await?;
    Ok(())
}
