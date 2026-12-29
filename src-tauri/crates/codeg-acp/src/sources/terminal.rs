//! "Use in the terminal too": a kind's own settings, which its CLI goes by in a
//! terminal, are made one of its sources. It is done once, when the user asks
//! for it. Codeg writes them in one other case: they hold the address and key
//! of a model provider, and that provider gets another one
//! ([`provider_changed`]).
//!
//! What each CLI goes by, and what would go before it:
//! - Claude Code: `env` in `settings.json`, which goes before the shell's. A
//!   helper command and the switches for a cloud would win, or be used beside
//!   the key.
//! - Codex: `config.toml` alone ([`crate::acp::codex_catalog_commit`]).
//! - Gemini CLI: the way of signing in from `settings.json`, address and key
//!   from `.env`, which the shell's variables go before.
//! - OpenCode and Pi keep several providers: this one is added, and is the one
//!   a session starts on.
//!
//! A file is changed where it has to be and nowhere else, one its CLI couldn't
//! read either is left alone, and a copy of what was there is kept
//! ([`Copies`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use codeg_protocol::agent::{
    AgentInstanceId, FoundIn, LastRoute, OwnSettings, SourceSummary, SourceType,
};
use jsonc_parser::cst::CstObject;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::own::{self, filled, optional_text, text_of, OwnRead};
use super::{list, route};
use crate::acp::codex_catalog_commit::{
    self as codex_files, CatalogError, OwnProvider, AUTH_REL, CONFIG_REL,
};
use crate::acp::codex_source_catalog;
use crate::acp::file_system_runtime::agent_home_dir;
use crate::acp::opencode_config::{
    cst_value, edit_object, parse_object, remove_property, set_property, write_atomic,
};
use crate::acp::opencode_source::{self, package_and_url};
use crate::acp::provider_binding::{binding_protocols, models_of, provider_id, ResolvedBinding};
use crate::agents::resolver::{
    credential_removals, LaunchCommand, CLAUDE_KEY_VARS, CLAUDE_ROUTED_VARS,
    CLAUDE_TOKEN_HANDOFF_VARS, PROVIDER_SELECTOR_VARS,
};
use crate::app_error::AppCommandError;
use crate::commands::acp::{
    claude_key_vars, own_settings_changed, patch_env_text, resolve_launch_for_instance,
    resolve_opencode_config_path, toml_fault,
};
use crate::commands::mcp_engine::lock;
use crate::db::entities::{agent_instance, model_provider};
use crate::db::service::{agent_instance_service, agent_setting_service, model_provider_service};
use crate::db::AppDatabase;
use crate::drivers::pi::source::{api_and_url, Definition};
use crate::models::agent::AgentType;
use crate::models::model_provider::{endpoint_url, ProviderModelEntry, ProviderProtocol};
use crate::usage_limits::ownership::EffectiveEnv;
use crate::usage_limits::sources::{claude, gemini, opencode, pi};
use crate::web::event_bridge::EventEmitter;

/// Where the copies go, beside the database: a folder for each change.
const COPIES_DIR: &str = "before-terminal";

/// The kinds whose own settings a model provider can be written into.
const TAKES_A_PROVIDER: &[AgentType] = &[
    AgentType::ClaudeCode,
    AgentType::Codex,
    AgentType::Gemini,
    AgentType::OpenCode,
    AgentType::Pi,
];

/// What `source_use_in_terminal` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TerminalChange {
    /// What a terminal uses now; `None` when it can't be told, or is nothing.
    pub from: Option<UsedNow>,
    /// The name of the source it gets.
    pub to: String,
    /// The files this changes; none when they say it already.
    pub files: Vec<String>,
    /// Whether it was done, or only looked at.
    pub done: bool,
}

/// What an interface names a source by, as in [`SourceSummary`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UsedNow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
}

// ---------------------------------------------------------------------------
// The user's change
// ---------------------------------------------------------------------------

/// Make the own settings of `id`'s kind that source. Without `confirm` nothing
/// is written, and the answer says what would be.
#[codeg_macros::boxed_async]
pub async fn use_in_terminal(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    id: &AgentInstanceId,
    confirm: bool,
) -> Result<TerminalChange, AppCommandError> {
    let kind = id.kind();
    if id.is_default() {
        return Err(AppCommandError::invalid_input(format!(
            "these are the settings {kind} uses in the terminal"
        )));
    }
    let gone = || AppCommandError::not_found(format!("there is no connection {id}"));
    let listed = list::kind_sources(db, data_dir, Some(kind)).await?;
    let summary = listed
        .into_iter()
        .flat_map(|listed| listed.sources)
        .find(|summary| summary.id == *id)
        .ok_or_else(gone)?;
    let row = agent_instance_service::get_row(&db.conn, id)
        .await?
        .ok_or_else(gone)?;
    let (own, launched) = own::known_launched(db, data_dir, kind).await;
    let mut change = TerminalChange {
        from: used_now(&own),
        to: name_of(&summary),
        files: Vec::new(),
        done: confirm,
    };
    if summary.in_terminal {
        return Ok(change);
    }
    let route = route::route_of(db, data_dir, id).await;
    if let Some(refused) = refusal(&row, kind, route.as_ref(), &own) {
        return Err(refused);
    }
    let terminal = launched.map(|(_, env)| own::in_terminal(kind, &env));
    change.files = written(db, data_dir, id, &row, terminal.as_ref(), confirm).await?;
    if confirm && !change.files.is_empty() {
        own_settings_changed(kind, db, data_dir, emitter).await;
    }
    Ok(change)
}

/// Whether `source_use_in_terminal` has something to do for the source of
/// `row`, which leads to `route`; `own` is what a terminal uses now, `terminal`
/// the environment the CLI has there.
pub(super) async fn offered(
    db: &AppDatabase,
    data_dir: &Path,
    row: &agent_instance::Model,
    route: Option<&LastRoute>,
    own: &OwnRead,
    terminal: Option<&EffectiveEnv>,
) -> bool {
    let Ok(id) = agent_instance_service::id_of(row) else {
        return false;
    };
    let same = own
        .route
        .as_ref()
        .is_some_and(|own| route::is_own(own, row, route));
    if same || refusal(row, id.kind(), route, own).is_some() {
        return false;
    }
    match id.kind() {
        // Their own settings are several providers and never the same as one
        // source: whether it is there, only the files tell.
        AgentType::OpenCode | AgentType::Pi => {
            let changed = written(db, data_dir, &id, row, terminal, false).await;
            changed.map_or(true, |files| !files.is_empty())
        }
        _ => true,
    }
}

/// Why the own settings of `kind` can't be made the source of `row`.
fn refusal(
    row: &agent_instance::Model,
    kind: AgentType,
    route: Option<&LastRoute>,
    own: &OwnRead,
) -> Option<AppCommandError> {
    let hidden_by_a_file = own.login_beside.is_some()
        && matches!(
            &own.settings,
            OwnSettings::Key {
                found_in: FoundIn::File { .. },
                ..
            }
        );
    match agent_instance_service::source_type_of(row) {
        SourceType::Provider if TAKES_A_PROVIDER.contains(&kind) => {
            if route.is_none_or(|route| route.base_url.is_none()) {
                return Some(AppCommandError::configuration_missing(format!(
                    "the model provider of this connection has no address {kind} can use"
                )));
            }
            route
                .is_none_or(|route| route.credential.is_none())
                .then(|| {
                    AppCommandError::configuration_missing(
                        "the model provider of this connection has no key",
                    )
                })
        }
        SourceType::Login if route::is_own_login(row) && takes_a_login(kind) => {
            (!hidden_by_a_file).then(|| {
                AppCommandError::invalid_input(format!(
                    "no address or key in the settings of {kind} goes before this sign-in"
                ))
            })
        }
        SourceType::Login if takes_a_login(kind) => Some(AppCommandError::invalid_input(format!(
            "only the sign-in in {kind}'s own folder can be used in the terminal"
        ))),
        _ => Some(AppCommandError::invalid_input(format!(
            "this connection can't be written into the settings of {kind}"
        ))),
    }
}

/// Whether an address or key in the files of `kind` can go before its login.
fn takes_a_login(kind: AgentType) -> bool {
    matches!(kind, AgentType::ClaudeCode | AgentType::Codex)
}

fn used_now(own: &OwnRead) -> Option<UsedNow> {
    // Several providers have no route.
    let route = own.route.as_ref()?;
    match &own.settings {
        OwnSettings::Login { account } => Some(UsedNow {
            account: account.clone(),
            ..UsedNow::default()
        }),
        OwnSettings::Key { host, key_hint, .. } => Some(UsedNow {
            account: route.account.clone(),
            host: host.clone(),
            key_hint: key_hint.clone(),
        }),
        _ => None,
    }
}

fn name_of(summary: &SourceSummary) -> String {
    let provider = summary.provider.as_ref().map(|provider| &provider.name);
    filled(&summary.name)
        .or_else(|| summary.account.clone())
        .or_else(|| provider.cloned())
        .or_else(|| summary.host.clone())
        .unwrap_or_else(|| summary.id.to_string())
}

/// Write the source `id` into its kind's own settings, or with no `write` only
/// look: the files that change. `terminal`: the environment the kind's CLI has
/// in one, `None` when that can't be told.
async fn written(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    row: &agent_instance::Model,
    terminal: Option<&EffectiveEnv>,
    write: bool,
) -> Result<Vec<String>, AppCommandError> {
    let kind = id.kind();
    let goal = match agent_instance_service::source_type_of(row) {
        SourceType::Login => Goal::Login,
        _ => Goal::Provider(Arc::new(Provider::of(db, data_dir, id, row).await?)),
    };
    let env = terminal.ok_or_else(|| {
        AppCommandError::configuration_invalid(format!("the settings of {kind} can't be found"))
    })?;
    apply(data_dir, kind, env.clone(), goal, write).await
}

/// The environment `kind`'s CLI has in a terminal: it says where its files
/// are, and what of the shell's goes before them.
async fn terminal_env(db: &AppDatabase, data_dir: &Path, kind: AgentType) -> Option<EffectiveEnv> {
    let (_, env) = own::own_launch(db, data_dir, kind).await?;
    Some(own::in_terminal(kind, &env))
}

// ---------------------------------------------------------------------------
// A provider's change
// ---------------------------------------------------------------------------

/// Give the own settings that hold exactly the address and key `old` had, and
/// no other credential, the ones of `new`, the same provider after an edit:
/// the kinds that were written, and a sentence for each that is on the
/// provider and stays as it was.
#[codeg_macros::boxed_async]
pub async fn provider_changed(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    old: &model_provider::Model,
    new: &model_provider::Model,
) -> (Vec<AgentType>, Vec<String>) {
    let (mut updated, mut warnings) = (Vec::new(), Vec::new());
    let moved = Moved {
        old: old.clone(),
        new: new.clone(),
    };
    let same = old.api_key == new.api_key && old.endpoints_json == new.endpoints_json;
    if same || moved.old_key().is_none() {
        return (updated, warnings);
    }
    let known = match agent_setting_service::list_map_by_agent_type(&db.conn).await {
        Ok(known) => known,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::sources::terminal", %error,
                "a provider's new address or key was not looked for in the terminal's settings");
            return (updated, warnings);
        }
    };
    let moved = Arc::new(moved);
    for kind in TAKES_A_PROVIDER.iter().filter(|kind| known.contains_key(*kind)) {
        match follow(db, data_dir, *kind, &moved).await {
            Ok(false) => {}
            Ok(true) => {
                own_settings_changed(*kind, db, data_dir, emitter).await;
                updated.push(*kind);
            }
            Err(error) => {
                tracing::warn!(target: "codeg_lib::sources::terminal", %kind, %error,
                    "a provider's new address or key didn't reach the terminal");
                warnings.push(error.message);
            }
        }
    }
    (updated, warnings)
}

/// Whether `kind`'s own settings held what `moved` had, and were written.
async fn follow(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    moved: &Arc<Moved>,
) -> Result<bool, AppCommandError> {
    let Some(env) = terminal_env(db, data_dir, kind).await else {
        return Ok(false);
    };
    let goal = || Goal::Moved(Arc::clone(moved));
    // Mostly nothing holds it, and then no lock is taken either.
    if apply(data_dir, kind, env.clone(), goal(), false).await?.is_empty() {
        return Ok(false);
    }
    let files = apply(data_dir, kind, env, goal(), true).await?;
    Ok(!files.is_empty())
}

// ---------------------------------------------------------------------------
// What is to be there
// ---------------------------------------------------------------------------

/// What a CLI's own settings are to say.
enum Goal {
    /// Its login, with nothing before it.
    Login,
    Provider(Arc<Provider>),
    /// The new address and key, where the old ones are.
    Moved(Arc<Moved>),
}

/// A source's model provider, as its CLI gets it.
struct Provider {
    binding: ResolvedBinding,
    /// The model a session starts on.
    model: Option<String>,
    /// The ones a CLI is told of that keeps several providers.
    models: Vec<ProviderModelEntry>,
    /// What the source's launch sets.
    env: BTreeMap<String, String>,
}

impl Provider {
    async fn of(
        db: &AppDatabase,
        data_dir: &Path,
        id: &AgentInstanceId,
        row: &agent_instance::Model,
    ) -> Result<Self, AppCommandError> {
        let kind = id.kind();
        let missing = || {
            AppCommandError::configuration_missing(format!(
                "the model provider of this connection has no address {kind} can use"
            ))
        };
        let provider_id = row.model_provider_id.ok_or_else(missing)?;
        let provider = model_provider_service::get_by_id(&db.conn, provider_id)
            .await?
            .ok_or_else(missing)?;
        let protocol = row.model_provider_protocol.as_deref();
        let binding =
            ResolvedBinding::of(kind, protocol, row.model_provider_model.as_deref(), &provider)
                .ok_or_else(missing)?;
        let mut model = row.default_model.as_deref().and_then(filled);
        let (mut models, mut env) = (Vec::new(), BTreeMap::new());
        match kind {
            AgentType::Codex => {
                if model.is_none() {
                    if let Some(home) = codex_home(db, data_dir).await {
                        let known = codex_source_catalog::for_launch(db, data_dir, id, &home);
                        model = known.await.default_model;
                    }
                }
            }
            AgentType::OpenCode | AgentType::Pi => {
                let (listed, wanted) = models_of(&binding, model.as_deref());
                model = wanted.or_else(|| listed.first().map(|model| model.id.clone()));
                models = listed;
                if model.is_none() {
                    return Err(AppCommandError::configuration_missing(format!(
                        "{kind} needs a model, and the model provider of this connection has none"
                    )));
                }
            }
            _ => {
                let command = LaunchCommand::default();
                env = resolve_launch_for_instance(db, id, command, None, data_dir, true)
                    .await
                    .map_err(|error| AppCommandError::configuration_invalid(error.to_string()))?
                    .env_set;
            }
        }
        Ok(Self {
            binding,
            model,
            models,
            env,
        })
    }

    fn set(&self, name: &str) -> Option<String> {
        self.env.get(name).and_then(|value| filled(value))
    }
}

async fn codex_home(db: &AppDatabase, data_dir: &Path) -> Option<PathBuf> {
    let env = terminal_env(db, data_dir, AgentType::Codex).await?;
    agent_home_dir(AgentType::Codex, env.overrides())
}

/// A model provider before and after an edit.
struct Moved {
    old: model_provider::Model,
    new: model_provider::Model,
}

impl Moved {
    fn old_key(&self) -> Option<&str> {
        model_provider_service::key_of(&self.old)
    }

    fn was_key(&self, key: Option<&str>) -> bool {
        key.is_some() && key == self.old_key()
    }

    /// Whether `text` may hold the old key: nothing else is read, so a file
    /// that has nothing to do with the provider is nobody's trouble.
    fn may_be_in(&self, text: &str) -> bool {
        self.old_key().is_some_and(|key| text.contains(key))
    }

    /// The new address and key in `protocol`, for settings that hold the old
    /// key and an address `is_old` knows the old one by.
    fn next(
        &self,
        protocol: ProviderProtocol,
        is_old: impl Fn(&str) -> bool,
    ) -> Option<Result<(String, String), String>> {
        endpoint_url(&self.old, protocol).filter(|old| is_old(old))?;
        let key = model_provider_service::key_of(&self.new).map(str::to_owned);
        let next = endpoint_url(&self.new, protocol).zip(key);
        Some(next.ok_or_else(|| {
            format!(
                "the model provider {} has no address or no key for it any more",
                self.new.name
            )
        }))
    }
}

fn same_url(one: &str, other: &str) -> bool {
    one.trim().trim_end_matches('/') == other.trim().trim_end_matches('/')
}

/// Why settings on a provider don't follow it: `what` would go to the new
/// address too, or goes before the new key.
fn not_alone(what: &str) -> String {
    format!("something else goes with the key of the model provider ({what})")
}

/// Why a file with the key alone doesn't follow a provider: a CLI started
/// without the variable `name` would send the new key to another service.
fn not_named(name: &str) -> String {
    format!("the address of the model provider is set in the environment ({name}), not in it")
}

// ---------------------------------------------------------------------------
// Changing files
// ---------------------------------------------------------------------------

type Edit = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// A file of a CLI's, and what becomes of its text (empty for a file that
/// isn't there). An error says why the file stays as it is, never what is in
/// it.
struct Change {
    path: PathBuf,
    edit: Edit,
}

impl Change {
    fn new(
        path: PathBuf,
        edit: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            path,
            edit: Box::new(edit),
        }
    }
}

fn left_alone(path: &Path, why: &str) -> AppCommandError {
    AppCommandError::configuration_invalid(format!("{} was left as it is: {why}", path.display()))
}

/// The files `goal` changes for the CLI `env` starts; they are written only
/// with `write`.
async fn apply(
    data_dir: &Path,
    kind: AgentType,
    env: EffectiveEnv,
    goal: Goal,
    write: bool,
) -> Result<Vec<String>, AppCommandError> {
    let copies = write.then(|| Copies::new(data_dir, kind));
    if kind == AgentType::Codex {
        if let Some(copies) = copies {
            return write_codex(codex(&env, goal)?, copies).await;
        }
    }
    tokio::task::spawn_blocking(move || {
        // The MCP page writes some of these files too.
        let _lock = match &copies {
            Some(_) => Some(lock::acquire_blocking()?),
            None => None,
        };
        run(&changes(kind, &env, goal)?, copies.as_ref())
    })
    .await
    .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
}

/// The files `changes` change, written when there are `copies` to be made. Each
/// change is made to what the file holds now, so one can be there twice: first
/// without something, then with what takes its place.
fn run(changes: &[Change], copies: Option<&Copies>) -> Result<Vec<String>, AppCommandError> {
    let mut texts = Vec::new();
    for change in changes {
        let path = change.path.as_path();
        let was = optional_text(path)
            .map_err(|error| left_alone(path, &format!("it can't be read ({error})")))?;
        let before = was.as_deref().unwrap_or_default();
        let text = (change.edit)(before).map_err(|why| left_alone(path, &why))?;
        if text.trim_end() != before.trim_end() {
            texts.push((path, was, text));
        }
    }
    if let Some(copies) = copies {
        for (path, was, _) in &texts {
            if let Some(was) = was {
                copies.keep(path, was).map_err(|why| left_alone(path, &why))?;
            }
        }
        for (at, (path, _, text)) in texts.iter().enumerate() {
            if let Err(error) = write_atomic(path, text) {
                // Half of it would send the key of one to the other's address,
                // and so would the way back in another order.
                for (path, was, _) in texts[..at].iter().rev() {
                    put_back(path, was.as_deref());
                }
                return Err(AppCommandError::io_error(error));
            }
        }
    }
    let mut files: Vec<String> = Vec::new();
    for (path, ..) in &texts {
        let path = path.display().to_string();
        if !files.contains(&path) {
            files.push(path);
        }
    }
    Ok(files)
}

fn put_back(path: &Path, was: Option<&str>) {
    let done = match was {
        Some(was) => write_atomic(path, was),
        None => std::fs::remove_file(path).map_err(|error| error.to_string()),
    };
    if let Err(error) = done {
        tracing::warn!(target: "codeg_lib::sources::terminal", path = %path.display(), %error,
            "a file that was changed for the terminal could not be put back");
    }
}

/// `config.toml` has a lock and a journal of its own.
async fn write_codex(change: Change, copies: Copies) -> Result<Vec<String>, AppCommandError> {
    let Change { path, edit } = change;
    let home = path.parent().unwrap_or(&path).to_path_buf();
    let file = path.clone();
    let edit = move |config: &str| {
        let text = edit(config).map_err(|why| CatalogError::new("invalid_config", why))?;
        if text != config && !config.is_empty() {
            copies
                .keep(&file, config)
                .map_err(|why| CatalogError::new("io", why))?;
        }
        Ok::<_, CatalogError>(text)
    };
    let outcome = codex_files::write_own_config(&home, edit)
        .await
        .map_err(|error| left_alone(&path, &error.message))?;
    let changed = !outcome.changed.is_empty();
    Ok(changed.then(|| path.display().to_string()).into_iter().collect())
}

/// Where what was in the files goes before they are changed: whoever wants it
/// back finds it there.
struct Copies {
    /// Made with the first one.
    dir: PathBuf,
}

impl Copies {
    fn new(data_dir: &Path, kind: AgentType) -> Self {
        let time = Utc::now().format("%Y%m%d-%H%M%S");
        // Two changes of one second must not write over each other's.
        let id = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("{time}-{}-{}", kind.as_wire(), &id[..8]);
        Self {
            dir: data_dir.join(COPIES_DIR).join(name),
        }
    }

    /// Keep `text` of `file`, for the owner's eyes only: there may be a key in
    /// it.
    fn keep(&self, file: &Path, text: &str) -> Result<(), String> {
        let name = file.file_name().unwrap_or(file.as_os_str());
        let failed = |error: String| format!("no copy of it could be kept ({error})");
        codeg_extension::platform::create_private_dir_all(&self.dir)
            .map_err(|error| failed(error.to_string()))?;
        codeg_extension::atomic::write_private_file(&self.dir.join(name), text.as_bytes())
            .map_err(|error| failed(error.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Each CLI's files
// ---------------------------------------------------------------------------

/// What `goal` makes of the files of the CLI `env` starts, in the order they
/// are written: what chooses a key goes last.
fn changes(
    kind: AgentType,
    env: &EffectiveEnv,
    goal: Goal,
) -> Result<Vec<Change>, AppCommandError> {
    let no_folder = || {
        AppCommandError::configuration_invalid(format!("the settings of {kind} can't be found"))
    };
    match (kind, goal) {
        (AgentType::ClaudeCode, goal) => {
            let place = claude::ClaudeLocation::from_env(env).ok_or_else(no_folder)?;
            let env = env.clone();
            let file = place.config_dir.join("settings.json");
            Ok(vec![Change::new(file, move |text| match &goal {
                Goal::Login => claude_text(text, &BTreeMap::new(), &env),
                Goal::Provider(provider) => claude_text(text, &provider.env, &env),
                Goal::Moved(moved) => claude_moved(text, &env, moved),
            })])
        }
        (AgentType::Codex, goal) => Ok(vec![codex(env, goal)?]),
        (AgentType::Gemini, Goal::Provider(provider)) => {
            let place = gemini::GeminiLocation::from_env(env).ok_or_else(no_folder)?;
            gemini_provider(&place, env, &provider)
        }
        (AgentType::Gemini, Goal::Moved(moved)) => {
            let place = gemini::GeminiLocation::from_env(env).ok_or_else(no_folder)?;
            let (file, env) = (place.gemini_dir.join(".env"), env.clone());
            Ok(vec![Change::new(file, move |text| gemini_moved(text, &env, &moved))])
        }
        (AgentType::OpenCode, Goal::Provider(provider)) => {
            let file = resolve_opencode_config_path(env.overrides()).ok_or_else(no_folder)?;
            Ok(vec![Change::new(file, move |text| open_code_text(text, &provider))])
        }
        (AgentType::OpenCode, Goal::Moved(moved)) => {
            let file = resolve_opencode_config_path(env.overrides()).ok_or_else(no_folder)?;
            let place = opencode::OpenCodeLocation::from_env(env);
            Ok(vec![Change::new(file, move |text| {
                open_code_moved(text, place.as_ref(), &moved)
            })])
        }
        (AgentType::Pi, Goal::Provider(provider)) => {
            let place = pi::PiLocation::from_env(env).map_err(|_| no_folder())?;
            Ok(pi_provider(&place, provider))
        }
        (AgentType::Pi, Goal::Moved(moved)) => {
            let place = pi::PiLocation::from_env(env).map_err(|_| no_folder())?;
            pi_moved(&place, &moved)
        }
        _ => Err(AppCommandError::invalid_input(format!(
            "this connection can't be written into the settings of {kind}"
        ))),
    }
}

/// `text` as the plain JSON object its CLI wants: no comments.
fn strict(text: &str) -> Result<Map<String, Value>, String> {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("it is not a JSON object".to_owned()),
        Err(error) => Err(format!(
            "it is not valid JSON (line {}, column {})",
            error.line(),
            error.column()
        )),
    }
}

/// `text` with `edit` made in place: comments, order and spacing stay.
fn edited(text: &str, edit: impl FnOnce(&CstObject)) -> Result<String, String> {
    edit_object(text, edit).map_err(|error| format!("it is not valid JSON ({error})"))
}

fn put(object: &CstObject, name: &str, value: impl Into<Value>) {
    set_property(object, name, &value.into());
}

fn text_at<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer)?.as_str()
}

/// Whether a provider's entry, or a model in it, has headers of its own: a key
/// may be in one.
fn has_headers(entry: &Value) -> bool {
    match entry {
        Value::Object(map) => map.iter().any(|(name, value)| {
            let headers = value.as_object().filter(|_| name == "headers");
            headers.is_some_and(|headers| !headers.is_empty()) || has_headers(value)
        }),
        Value::Array(list) => list.iter().any(has_headers),
        _ => false,
    }
}

// Claude Code

const CLAUDE_ADDRESS: &str = "ANTHROPIC_BASE_URL";
const CLAUDE_KEYS: [&str; 2] = ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"];
/// What sends headers along, which are no trouble where they went before.
const CLAUDE_HEADERS: &[&str] = &["ANTHROPIC_CUSTOM_HEADERS", "customHeadersHelper"];

fn claude_read(text: &str) -> Result<own::ClaudeSettings, String> {
    if text.trim().is_empty() {
        return Ok(own::ClaudeSettings::default());
    }
    strict(text)?;
    own::claude_settings(text).ok_or_else(|| {
        "Claude Code skips it, because one of its values is of the wrong type".to_owned()
    })
}

/// Where the settings with `env` send Claude Code.
fn claude_address(env: &BTreeMap<String, String>) -> String {
    env.get(CLAUDE_ADDRESS)
        .and_then(|url| filled(url))
        .unwrap_or_else(|| own::CLAUDE_URL.to_owned())
}

/// `settings.json` with what `set` has of address, key and models, and without
/// any other: a second key is sent along with the first, and a model name of
/// another service is asked for here. What the shell has and `set` doesn't is
/// hidden by an empty value.
fn claude_text(
    text: &str,
    set: &BTreeMap<String, String>,
    shell: &EffectiveEnv,
) -> Result<String, String> {
    let now = claude_read(text)?;
    let there: Vec<String> = now.env.keys().cloned().collect();
    let others: BTreeSet<String> = credential_removals(AgentType::ClaudeCode, &there, false)
        .into_iter()
        .filter(|name| {
            !CLAUDE_ROUTED_VARS.contains(&name.as_str())
                && !PROVIDER_SELECTOR_VARS.contains(&name.as_str())
        })
        .collect();
    let elsewhere = !same_url(&claude_address(&now.env), &claude_address(set));
    let foreign_model = elsewhere
        && strict(text)?
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| !is_claudes(model));
    let text = edited(text, |root| {
        let env = root.object_value_or_set("env");
        for name in CLAUDE_ROUTED_VARS {
            match set.get(*name).and_then(|value| filled(value)) {
                Some(value) => put(&env, name, value),
                None if shell.non_blank(name) => put(&env, name, ""),
                None => {
                    remove_property(&env, name);
                }
            }
        }
        for name in &others {
            remove_property(&env, name);
        }
        if env.properties().is_empty() {
            remove_property(root, "env");
        }
        for helper in ["apiKeyHelper", "customHeadersHelper"] {
            remove_property(root, helper);
        }
        if foreign_model {
            remove_property(root, "model");
        }
    })?;
    // Claude Code drops the whole file over one mistake.
    claude_read(&text).map(|_| text)
}

/// Whether `model` is one of Claude Code's own names for a model.
fn is_claudes(model: &str) -> bool {
    let model = model.trim();
    let model = model.split('[').next().unwrap_or(model);
    model.starts_with("claude-")
        || [
            "default", "best", "opus", "sonnet", "haiku", "fable", "opusplan",
        ]
        .contains(&model)
}

fn claude_moved(text: &str, shell: &EffectiveEnv, moved: &Moved) -> Result<String, String> {
    if !moved.may_be_in(text) {
        return Ok(text.to_owned());
    }
    let now = claude_read(text)?;
    // The file's variables go before the shell's, empty ones too.
    let used = |name: &str| match now.env.get(name) {
        Some(value) => filled(value),
        None => shell.get(name).and_then(filled),
    };
    let keys: Vec<&str> = CLAUDE_KEYS
        .into_iter()
        .filter(|name| moved.was_key(now.env.get(*name).map(String::as_str)))
        .collect();
    let there = used(CLAUDE_ADDRESS).unwrap_or_else(|| own::CLAUDE_URL.to_owned());
    let next = moved.next(ProviderProtocol::AnthropicMessages, |old| same_url(old, &there));
    let Some(next) = next.filter(|_| !keys.is_empty()) else {
        return Ok(text.to_owned());
    };
    let (address, key) = next?;
    if !same_url(&claude_address(&now.env), &there) {
        return Err(not_named(CLAUDE_ADDRESS));
    }
    let elsewhere = !same_url(&address, &there);
    let settings = strict(text)?;
    let has = |name: &str| {
        let helper = settings.get(name).and_then(Value::as_str).and_then(filled);
        helper.or_else(|| used(name)).is_some()
    };
    let headers: &[&str] = if elsewhere { CLAUDE_HEADERS } else { &[] };
    let beside = CLAUDE_KEY_VARS
        .iter()
        .chain(CLAUDE_TOKEN_HANDOFF_VARS)
        .chain(&["apiKeyHelper"])
        .chain(headers)
        .find(|name| !keys.contains(*name) && has(name));
    if let Some(name) = beside {
        return Err(not_alone(name));
    }
    // Another service may take the key in the other variable.
    let names = if elsewhere {
        vec![claude_key_vars(&address, &now.env).0]
    } else {
        keys.clone()
    };
    edited(text, |root| {
        let env = root.object_value_or_set("env");
        if elsewhere {
            put(&env, CLAUDE_ADDRESS, address);
        }
        for name in keys.iter().filter(|name| !names.contains(*name)) {
            if shell.non_blank(name) {
                put(&env, name, "");
            } else {
                remove_property(&env, name);
            }
        }
        for name in &names {
            put(&env, name, key.as_str());
        }
    })
}

// Codex

fn codex(env: &EffectiveEnv, goal: Goal) -> Result<Change, AppCommandError> {
    let home = agent_home_dir(AgentType::Codex, env.overrides()).ok_or_else(|| {
        AppCommandError::configuration_invalid("the settings of Codex can't be found")
    })?;
    // A token in the environment goes before the file.
    let stored = text_of(&home.join(AUTH_REL))
        .filter(|_| !env.non_blank("CODEX_ACCESS_TOKEN"))
        .and_then(|raw| match own::codex_login(&raw) {
            own::CodexLogin::Key(key) => Some(key),
            _ => None,
        });
    let said = |error: CatalogError| error.message;
    Ok(Change::new(home.join(CONFIG_REL), move |text| match &goal {
        Goal::Login => codex_files::without_list(text, &home)
            .and_then(|text| codex_files::with_login(&text))
            .map_err(said),
        Goal::Provider(provider) => {
            let binding = &provider.binding;
            let text = codex_files::without_list(text, &home).map_err(said)?;
            let text = codex_files::with_provider(
                &text,
                &OwnProvider {
                    id: binding.id.clone(),
                    name: binding.name.clone(),
                    base_url: binding.base_url.clone(),
                    key: binding.api_key.clone(),
                },
            )
            .map_err(said)?;
            match &provider.model {
                Some(model) => codex_files::with_model(&text, model).map_err(said),
                None => Ok(text),
            }
        }
        Goal::Moved(moved) => codex_moved(text, stored.as_deref(), moved),
    }))
}

/// `stored`: the key of `auth.json`, which the vendor and an entry that asks
/// for a sign-in use. The new one goes into `config.toml` all the same.
///
/// Codex keeps the provider's id with each conversation, and one that began at
/// the old address must not go on at another service: a new address is an entry
/// of its own, and the one that was there stays as it is. So does the vendor's
/// id, which takes no key.
fn codex_moved(text: &str, stored: Option<&str>, moved: &Moved) -> Result<String, String> {
    if !moved.may_be_in(text) && !moved.was_key(stored) {
        return Ok(text.to_owned());
    }
    let config: toml::Table = text.parse().map_err(|error: toml::de::Error| {
        let fault = toml_fault(text, error.span(), error.message());
        format!("it is not valid TOML ({fault})")
    })?;
    let id = toml_text(&config, "model_provider").unwrap_or_else(|| own::CODEX_VENDOR.to_owned());
    let entry = config
        .get("model_providers")
        .and_then(|providers| providers.get(&id)?.as_table())
        .filter(|_| id != own::CODEX_VENDOR);
    let (address, key) = match entry {
        Some(entry) => {
            let signs_in = entry.get("requires_openai_auth").and_then(toml::Value::as_bool);
            let key = toml_text(entry, "experimental_bearer_token")
                .or_else(|| stored.filter(|_| signs_in == Some(true)).map(str::to_owned));
            (toml_text(entry, "base_url"), key)
        }
        None if id == own::CODEX_VENDOR => {
            let address = toml_text(&config, "openai_base_url");
            let address = address.unwrap_or_else(|| own::CODEX_URL.to_owned());
            (Some(address), stored.map(str::to_owned))
        }
        None => return Ok(text.to_owned()),
    };
    let address = address.filter(|_| moved.was_key(key.as_deref()));
    let next = address.as_deref().and_then(|there| {
        moved.next(ProviderProtocol::OpenaiResponses, |old| same_url(old, there))
    });
    let Some(next) = next else {
        return Ok(text.to_owned());
    };
    let (base_url, key) = next?;
    // Codex reads it before the key in the entry.
    if let Some(name) = entry.and_then(|entry| toml_text(entry, "env_key")) {
        return Err(not_alone(&name));
    }
    let same_address = address.is_some_and(|there| same_url(&there, &base_url));
    let provider = match entry.filter(|_| same_address) {
        Some(entry) => OwnProvider {
            id,
            name: toml_text(entry, "name").unwrap_or_default(),
            base_url,
            key,
        },
        None => OwnProvider {
            id: provider_id(&moved.new.uid, &base_url),
            name: moved.new.name.clone(),
            base_url,
            key,
        },
    };
    codex_files::with_provider(text, &provider).map_err(|error| error.message)
}

fn toml_text(table: &toml::Table, name: &str) -> Option<String> {
    table.get(name).and_then(toml::Value::as_str).and_then(filled)
}

// Gemini CLI

const GEMINI_ADDRESS: &str = "GOOGLE_GEMINI_BASE_URL";
const GEMINI_KEY: &str = "GEMINI_API_KEY";
const GEMINI_MODEL: &str = "GEMINI_MODEL";
const GEMINI_HEADERS: &str = "GEMINI_CLI_CUSTOM_HEADERS";

/// Whether `wanted` can go into Gemini CLI's files: it takes a variable of the
/// environment before them, so one there with another value would go with the
/// rest of `wanted`.
fn gemini_listens(env: &EffectiveEnv, wanted: &[(&str, String)]) -> Result<(), String> {
    let other = wanted
        .iter()
        .find(|(name, value)| env.raw(name).is_some_and(|there| there.trim() != value));
    match other {
        Some((name, _)) => Err(format!(
            "{name} is set in the environment, and Gemini CLI takes it before its own files. \
             Take it out there first."
        )),
        None => Ok(()),
    }
}

fn gemini_provider(
    place: &gemini::GeminiLocation,
    env: &EffectiveEnv,
    provider: &Provider,
) -> Result<Vec<Change>, AppCommandError> {
    let wanted = [GEMINI_ADDRESS, GEMINI_KEY, GEMINI_MODEL]
        .map(|name| (name, provider.set(name).unwrap_or_default()));
    gemini_listens(env, &wanted[..2]).map_err(AppCommandError::configuration_invalid)?;
    let settings = |text: &str| {
        edited(text, |root| {
            let auth = root
                .object_value_or_set("security")
                .object_value_or_set("auth");
            put(&auth, "selectedType", "gemini-api-key");
        })
    };
    Ok(vec![
        Change::new(place.gemini_dir.join(".env"), move |text| {
            Ok(gemini_env(text, &wanted))
        }),
        Change::new(place.settings_path(), settings),
    ])
}

/// `.env` with `wanted`. An empty one is written only over what is there.
fn gemini_env(text: &str, wanted: &[(&str, String)]) -> String {
    let there = own::dotenv(text);
    let updates: Vec<(&str, &str)> = wanted
        .iter()
        .filter(|(name, value)| !value.is_empty() || there.contains_key(*name))
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    patch_env_text(text, &updates)
}

fn gemini_moved(text: &str, env: &EffectiveEnv, moved: &Moved) -> Result<String, String> {
    let there = own::dotenv(text);
    let held = |name: &str| there.get(name).and_then(|value| filled(value));
    let used = |name: &str| match env.raw(name) {
        Some(value) => filled(value),
        None => held(name),
    };
    let address = used(GEMINI_ADDRESS).unwrap_or_else(|| own::GEMINI_URL.to_owned());
    let next = moved
        .next(ProviderProtocol::Gemini, |old| same_url(old, &address))
        .filter(|_| moved.was_key(held(GEMINI_KEY).as_deref()));
    let Some(next) = next else {
        return Ok(text.to_owned());
    };
    let (new_address, key) = next?;
    let named = held(GEMINI_ADDRESS).unwrap_or_else(|| own::GEMINI_URL.to_owned());
    if !same_url(&named, &address) {
        return Err(not_named(GEMINI_ADDRESS));
    }
    let elsewhere = !same_url(&new_address, &address);
    // An address that stays is the one in use, wherever that is set.
    let new_address = if elsewhere { new_address } else { address };
    let wanted = [(GEMINI_KEY, key), (GEMINI_ADDRESS, new_address)];
    gemini_listens(env, &wanted)?;
    if elsewhere && used(GEMINI_HEADERS).is_some() {
        return Err(not_alone(GEMINI_HEADERS));
    }
    let updates: Vec<(&str, &str)> = wanted
        .iter()
        .filter(|(name, _)| elsewhere || *name == GEMINI_KEY)
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    Ok(patch_env_text(text, &updates))
}

// OpenCode

fn open_code_text(text: &str, provider: &Provider) -> Result<String, String> {
    let id = provider.binding.id.as_str();
    let definition = opencode_source::definition(&provider.binding, &provider.models);
    edited(text, |root| {
        let entry = root
            .object_value_or_set("providers")
            .object_value_or_set(id);
        for name in ["name", "package"] {
            put(&entry, name, definition[name].clone());
        }
        let settings = entry.object_value_or_set("settings");
        put(&settings, "baseURL", definition["settings"]["baseURL"].clone());
        put(&settings, "apiKey", provider.binding.api_key.as_str());
        // What the user said about a model stays.
        let listed = entry.object_value_or_set("models");
        for (model, about) in definition["models"].as_object().into_iter().flatten() {
            if listed.get(model).is_none() {
                listed.append(model, cst_value(about));
            }
        }
        // With this list OpenCode offers no other provider.
        if let Some(enabled) = root.array_value("enabled_providers") {
            if !enabled
                .elements()
                .iter()
                .any(|one| node_value(one) == Some(id.into()))
            {
                enabled.append(cst_value(&id.into()));
            }
        }
        if let Some(model) = &provider.model {
            put(root, "model", format!("{id}/{model}"));
        }
    })
}

fn node_value(node: &jsonc_parser::cst::CstNode) -> Option<Value> {
    jsonc_parser::parse_to_serde_value(&node.to_string(), &Default::default()).ok()
}

fn open_code_moved(
    text: &str,
    place: Option<&opencode::OpenCodeLocation>,
    moved: &Moved,
) -> Result<String, String> {
    if !moved.may_be_in(text) {
        return Ok(text.to_owned());
    }
    let config = parse_object(text).map_err(|error| format!("it is not valid JSON ({error})"))?;
    let mut next = Vec::new();
    for (id, entry) in config.get("providers").and_then(Value::as_object).into_iter().flatten() {
        if !moved.was_key(text_at(entry, "/settings/apiKey")) {
            continue;
        }
        let there = (text_at(entry, "/package"), text_at(entry, "/settings/baseURL"));
        let address = moved_at(AgentType::OpenCode, moved, |protocol, base| {
            let (package, url) = package_and_url(protocol, base);
            let same = there.1.is_some_and(|there| same_url(there, &url));
            (url, same && there.0 == Some(package))
        });
        if let Some(address) = address {
            let (address, key) = address?;
            let elsewhere = there.1.is_none_or(|there| !same_url(there, &address));
            if elsewhere && has_headers(entry) {
                return Err(not_alone(&format!("the headers of {id}")));
            }
            if place.is_some_and(|place| opencode::has_credential(place, id)) {
                return Err(not_alone(&format!("the stored credential of {id}")));
            }
            next.push((id.clone(), (address, key)));
        }
    }
    if next.is_empty() {
        return Ok(text.to_owned());
    }
    edited(text, |root| {
        let providers = root.object_value_or_set("providers");
        for (id, (address, key)) in next {
            let settings = providers
                .object_value_or_set(&id)
                .object_value_or_set("settings");
            put(&settings, "baseURL", address);
            put(&settings, "apiKey", key);
        }
    })
}

/// The new address and key for an entry `kind` has under the old ones. `form`
/// says how `kind` writes an address in a format, and whether the entry has
/// that one.
fn moved_at(
    kind: AgentType,
    moved: &Moved,
    form: impl Fn(ProviderProtocol, &str) -> (String, bool),
) -> Option<Result<(String, String), String>> {
    binding_protocols(kind).iter().find_map(|protocol| {
        let next = moved.next(*protocol, |old| form(*protocol, old).1)?;
        Some(next.map(|(address, key)| (form(*protocol, &address).0, key)))
    })
}

// Pi

fn pi_provider(place: &pi::PiLocation, provider: Arc<Provider>) -> Vec<Change> {
    let file = |name: &str| place.agent_dir.join(name);
    let (models, key, chosen) = (Arc::clone(&provider), Arc::clone(&provider), provider);
    vec![
        Change::new(file("models.json"), move |text| pi_models(text, &models)),
        Change::new(place.auth_file(), move |text| {
            strict(text)?;
            edited(text, |root| {
                let entry = root.object_value_or_set(&key.binding.id);
                put(&entry, "type", "api_key");
                put(&entry, "key", key.binding.api_key.as_str());
            })
        }),
        Change::new(file("settings.json"), move |text| {
            strict(text)?;
            edited(text, |root| {
                put(root, "defaultProvider", chosen.binding.id.as_str());
                if let Some(model) = &chosen.model {
                    put(root, "defaultModel", model.as_str());
                }
            })
        }),
    ]
}

/// `models.json` with the provider; what the user said about it and its models
/// stays.
fn pi_models(text: &str, provider: &Provider) -> Result<String, String> {
    strict(text)?;
    let about = Definition::of(&provider.binding, provider.models.clone());
    edited(text, |root| {
        let entry = root
            .object_value_or_set("providers")
            .object_value_or_set(&provider.binding.id);
        put(&entry, "baseUrl", about.base_url);
        put(&entry, "api", about.api);
        let listed = entry.array_value_or_set("models");
        let there: Vec<Value> = listed
            .elements()
            .iter()
            .filter_map(|model| node_value(model)?.get("id").cloned())
            .collect();
        for model in about.models {
            if there.contains(&model.id.as_str().into()) {
                continue;
            }
            let name = model.name.as_deref().unwrap_or(&model.id);
            let mut entry = json!({ "id": model.id, "name": name });
            if let Some(window) = model.context_window {
                entry["contextWindow"] = window.into();
            }
            listed.append(cst_value(&entry));
        }
    })
}

/// The key is in `auth.json`, its address in `models.json`.
fn pi_moved(place: &pi::PiLocation, moved: &Moved) -> Result<Vec<Change>, AppCommandError> {
    let (auth_file, models_file) = (place.auth_file(), place.agent_dir.join("models.json"));
    let raw = text_of(&auth_file).unwrap_or_default();
    if !moved.may_be_in(&raw) {
        return Ok(Vec::new());
    }
    let read = |path: &Path, raw: &str| strict(raw).map_err(|why| left_alone(path, &why));
    let keys = read(&auth_file, &raw)?;
    let models = read(&models_file, &text_of(&models_file).unwrap_or_default())?;
    let mut next = Vec::new();
    let mut apart = false;
    for (id, _) in keys
        .iter()
        .filter(|(_, entry)| moved.was_key(text_at(entry, "/key")))
    {
        let entry = models.get("providers").and_then(|providers| providers.get(id));
        let there = entry.map(|entry| (text_at(entry, "/api"), text_at(entry, "/baseUrl")));
        let address = moved_at(AgentType::Pi, moved, |protocol, base| {
            let (api, url) = api_and_url(protocol, base);
            let same = there.is_some_and(|(there_api, there_url)| {
                there_api == Some(api) && there_url.is_some_and(|there| same_url(there, &url))
            });
            (url, same)
        });
        if let Some(address) = address {
            let (address, key) = address.map_err(|why| left_alone(&auth_file, &why))?;
            let there = there.and_then(|(_, url)| url);
            let elsewhere = there.is_none_or(|there| !same_url(there, &address));
            let more = |entry: &Value| has_headers(entry) || text_at(entry, "/apiKey").is_some();
            if elsewhere && entry.is_some_and(more) {
                let why = not_alone(&format!("the headers or apiKey of {id}"));
                return Err(left_alone(&models_file, &why));
            }
            apart |= elsewhere && !moved.was_key(Some(&key));
            next.push((id.clone(), address, key));
        }
    }
    if next.is_empty() {
        return Ok(Vec::new());
    }
    let next = Arc::new(next);
    let mut changes = Vec::new();
    if apart {
        // The new address never stands beside the old key, wherever this is cut
        // off: without a key Pi doesn't ask it.
        let old = Arc::clone(&next);
        changes.push(Change::new(auth_file.clone(), move |text| {
            strict(text)?;
            edited(text, |root| {
                for (id, ..) in old.iter() {
                    remove_property(root, id);
                }
            })
        }));
    }
    let addresses = Arc::clone(&next);
    changes.push(Change::new(models_file, move |text| {
        strict(text)?;
        edited(text, |root| {
            let providers = root.object_value_or_set("providers");
            for (id, address, _) in addresses.iter() {
                put(&providers.object_value_or_set(id), "baseUrl", address.as_str());
            }
        })
    }));
    changes.push(Change::new(auth_file, move |text| {
        strict(text)?;
        edited(text, |root| {
            for (id, _, key) in next.iter() {
                put(&root.object_value_or_set(id), "key", key.as_str());
            }
        })
    }));
    Ok(changes)
}

#[cfg(test)]
mod tests;
