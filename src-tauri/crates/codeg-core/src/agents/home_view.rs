//! A view of an agent's own folder, for a launch the folder would lead
//! somewhere else.
//!
//! Gemini CLI, Antigravity and DeepSeek take an address and a key from the
//! environment, unless a file of their folder says otherwise: a stored key, a
//! sign-in method, a gateway. A launch in a folder it shares would then go to
//! the wrong place, or send its key there. Where a file does say otherwise
//! ([`needed`]), the agent runs in a view of the folder ([`make`]): a
//! directory of Codeg's in which every entry is a link to the folder's own
//! (Windows: a junction to a directory, a hard link to a file), so sessions,
//! skills and instructions are the same ones, except the few files that
//! decide where a launch goes. Those are left out, or copied without that
//! part.
//!
//! Grok takes the model providers it knows from a file of its folder alone. A
//! launch on one of Codeg's always runs in a view, whose copy of that file has
//! the launch's own ([`ADDS_KEY`]) in place of the user's. What an
//! organization set for it goes over that file, and isn't Codeg's to leave out:
//! where that decides on the service, the launch is refused ([`organization`]).
//!
//! Only the agent's process sees the view: [`LAUNCH_KEY`] in the launch's
//! environment says where it is, and the last step before the process starts
//! points the agent's home variable there. Everything else (history, trust,
//! skills, MCP servers, usage) goes on reading the folder itself.
//!
//! A view is laid out again at every launch. Agents replace some links with
//! files of their own (Gemini CLI its `projects.json`, which it can rebuild);
//! those become links again.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use codeg_history::acp::opencode_config;
use toml_edit::{ArrayOfTables, Item, Table};

use super::shadow_home::{aside_path, make_private, remove_link, CONFLICT_MARK};
use crate::models::agent::AgentType;

mod organization;

/// The view a launch runs in, in its environment: for Codeg to read, never the
/// agent's.
pub const LAUNCH_KEY: &str = "CODEG_LAUNCH_HOME_VIEW";

/// What the view of a launch adds to its agent's settings, in the launch's
/// environment: a piece of that file, for Codeg to read, never the agent's. A
/// key isn't in it, only the name of the variable the key goes by.
pub const ADDS_KEY: &str = "CODEG_LAUNCH_HOME_VIEW_ADDS";

/// The view a launch with `env` runs in, if it runs in one.
pub fn of_launch(env: &BTreeMap<String, String>) -> Option<&str> {
    env.get(LAUNCH_KEY).map(String::as_str).filter(|view| !view.is_empty())
}

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} can't be read: {why}")]
    Unreadable { path: PathBuf, why: String },
    #[error("{view} can't be a view of {folder}: one lies in the other")]
    Overlap { view: PathBuf, folder: PathBuf },
    /// A whole sentence: nothing the user set up is in the way.
    #[error(
        "your organization's settings for Grok decide which service it uses, or can't be read, so \
         it can't run on a model provider: {path}"
    )]
    Organization { path: PathBuf },
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> ViewError + '_ {
    move |source| ViewError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// What a launch brings to run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunsOn {
    /// An address, and its key.
    Address,
    /// A key of the vendor's.
    Key,
    /// Nothing: the login in the folder.
    Login,
}

impl RunsOn {
    fn of(kind: AgentType, env: &BTreeMap<String, String>) -> Self {
        let set = |name: &str| env.get(name).is_some_and(|value| !value.trim().is_empty());
        let (address, key) = match kind {
            AgentType::Gemini => ("GOOGLE_GEMINI_BASE_URL", set("GEMINI_API_KEY")),
            AgentType::Antigravity => {
                let method = antigravity_method(env);
                ("AGY_LLM_GATEWAY_URL", !method.is_empty() && !method.starts_with("oauth-"))
            }
            AgentType::DeepSeek => ("DEEPSEEK_BASE_URL", set("DEEPSEEK_API_KEY")),
            AgentType::Grok => (ADDS_KEY, false),
            _ => return Self::Login,
        };
        if set(address) {
            Self::Address
        } else if key {
            Self::Key
        } else {
            Self::Login
        }
    }
}

/// The method Codeg has an Antigravity launch sign in by: a key in its
/// environment alone is not one to it.
fn antigravity_method(env: &BTreeMap<String, String>) -> &str {
    env.get("AGY_AUTH_METHOD").map_or("", |method| method.trim())
}

/// The files of an agent's folder that say where a launch goes, relative to
/// it and `/`-separated.
struct Shape {
    /// Where the folder is under what the agent's home variable names.
    under: Option<&'static str>,
    left_out: &'static [&'static str],
    /// Copied without what [`changed`] takes out.
    copied: &'static [&'static str],
    /// Copied with [`ADDS_KEY`]'s piece in the place of what it replaces
    /// ([`added_to`]), and written also when the folder has none.
    added_to: Option<&'static str>,
    /// Where the agent keeps conversations. Made in the folder when it isn't
    /// there yet: one the agent made in the view would be the view's alone.
    history: &'static [&'static str],
}

impl Shape {
    /// The files that are the view's own, never links.
    fn own_files(&self) -> impl Iterator<Item = &'static str> {
        let as_they_are = self.left_out.iter().chain(self.copied).copied();
        as_they_are.chain(self.added_to)
    }

    /// Whether `rel` is one of them. In any case: where the file system takes
    /// two spellings for one name, the agent opens what is there in the other.
    fn is_own(&self, rel: &str) -> bool {
        self.own_files().any(|file| file.eq_ignore_ascii_case(rel))
    }

    /// Whether one of them is somewhere in the directory `rel`.
    fn has_own_in(&self, rel: &str) -> bool {
        self.own_files().any(|file| {
            file.get(..rel.len())
                .is_some_and(|dir| dir.eq_ignore_ascii_case(rel))
                && file[rel.len()..].starts_with('/')
        })
    }
}

const GEMINI_SETTINGS: &str = "settings.json";
const ANTIGRAVITY_CONFIG: &str = "config/config.json";
const ANTIGRAVITY_SETTINGS: &str = "antigravity-cli/settings.json";
const ANTIGRAVITY_METHOD: &str = "antigravity-cli/cache/acp-auth-state.json";
const DEEPSEEK_CREDENTIALS: &str = ".credentials.yaml";
const DEEPSEEK_SETTINGS: &[&str] = &["settings.yaml", "deepseek-acp/settings.yaml"];
const GROK_CONFIG: &str = "config.toml";

const GEMINI: Shape = Shape {
    under: Some(".gemini"),
    left_out: &["oauth_creds.json", "google_accounts.json", ".env"],
    copied: &[GEMINI_SETTINGS],
    added_to: None,
    history: &["tmp", "history"],
};
const ANTIGRAVITY: Shape = Shape {
    under: None,
    left_out: &[ANTIGRAVITY_METHOD],
    copied: &[ANTIGRAVITY_CONFIG, ANTIGRAVITY_SETTINGS],
    added_to: None,
    history: &["antigravity-cli/conversations", "antigravity-cli/brain"],
};
const DEEPSEEK: Shape = Shape {
    under: None,
    left_out: &[DEEPSEEK_CREDENTIALS],
    copied: DEEPSEEK_SETTINGS,
    added_to: None,
    // Its sessions are found by a variable of their own.
    history: &["attachments"],
};
const GROK: Shape = Shape {
    under: None,
    // The sign-in, and the models it brought.
    left_out: &["auth.json", "auth.json.lock", "models_cache.json"],
    copied: &[],
    added_to: Some(GROK_CONFIG),
    history: &["sessions"],
};

fn shape(kind: AgentType) -> Option<&'static Shape> {
    match kind {
        AgentType::Gemini => Some(&GEMINI),
        AgentType::Antigravity => Some(&ANTIGRAVITY),
        AgentType::DeepSeek => Some(&DEEPSEEK),
        AgentType::Grok => Some(&GROK),
        _ => None,
    }
}

/// Whether `kind` is one a file of its folder can lead astray, or one that
/// takes a model provider from there alone.
pub fn has_view(kind: AgentType) -> bool {
    shape(kind).is_some()
}

/// Whether a file of `folder`, `kind`'s own one, would lead a launch with
/// `env` somewhere else than `env` says, or has to say something it doesn't. A
/// file that can't be read counts: [`make`] then says which.
pub fn needed(kind: AgentType, folder: &Path, env: &BTreeMap<String, String>) -> bool {
    let runs_on = RunsOn::of(kind, env);
    match kind {
        AgentType::Gemini => gemini_strays(folder, runs_on),
        AgentType::Antigravity => antigravity_strays(folder, runs_on, env),
        AgentType::DeepSeek => runs_on != RunsOn::Login && deepseek_strays(folder),
        AgentType::Grok => runs_on == RunsOn::Address,
        _ => false,
    }
}

/// Gemini CLI signs in the way `security.auth.selectedType` says; the
/// environment decides only when that is absent, or names it.
fn gemini_strays(folder: &Path, runs_on: RunsOn) -> bool {
    if runs_on == RunsOn::Login {
        return false;
    }
    match json(&folder.join(GEMINI_SETTINGS)) {
        Ok(settings) => match text_at(&settings, "/security/auth/selectedType") {
            None | Some("gateway" | "gemini-api-key") => false,
            Some(_) => true,
        },
        Err(_) => true,
    }
}

/// Antigravity's `config.json` may hold a gateway, whose headers go with the
/// launch's own and which nothing in the environment turns off for a login;
/// and its CLI keeps the sign-in method it used last.
fn antigravity_strays(folder: &Path, runs_on: RunsOn, env: &BTreeMap<String, String>) -> bool {
    let gateway = match json(&folder.join(ANTIGRAVITY_CONFIG)) {
        Ok(config) => config.get("gateway").is_some_and(|gateway| {
            gateway.is_object()
                && gateway.get("enabled").and_then(serde_json::Value::as_bool) != Some(false)
        }),
        Err(_) => true,
    };
    // A gateway is reached with the Google sign-in's method, signed in or not.
    let own: &[&str] = match runs_on {
        RunsOn::Address | RunsOn::Login => &["oauth-personal", "oauth-business", "terminal-login"],
        RunsOn::Key if antigravity_method(env) == "gemini-api-key" => &["gemini-api-key"],
        RunsOn::Key => &["agent-platform", "vertex-ai"],
    };
    let another = |file: &str, at: &str, when_none: bool| match json(&folder.join(file)) {
        Ok(value) => text_at(&value, at).map_or(when_none, |method| !own.contains(&method)),
        Err(_) => true,
    };
    gateway
        || another(ANTIGRAVITY_SETTINGS, "/auth/type", false)
        // A launch on a key signs in with it, which the CLI writes down here
        // for the user's own next start, a start without that key.
        || another(ANTIGRAVITY_METHOD, "/methodId", runs_on == RunsOn::Key)
}

/// deepseek-acp takes its stored key, and the address and the key's variable
/// its settings name, over the environment.
fn deepseek_strays(folder: &Path) -> bool {
    let stored = match yaml(&folder.join(DEEPSEEK_CREDENTIALS)) {
        Ok(credentials) => credentials
            .get("refs")
            .and_then(|refs| refs.get("DEEPSEEK_API_KEY"))
            .is_some_and(|key| !key.is_null()),
        Err(_) => true,
    };
    stored
        || DEEPSEEK_SETTINGS
            .iter()
            .any(|file| match yaml(&folder.join(file)) {
                Ok(settings) => settings.get(DEEPSEEK_SECTION).is_some_and(|section| {
                    DEEPSEEK_ROUTE_KEYS.iter().any(|key| section.get(key).is_some())
                }),
                Err(_) => true,
            })
}

const DEEPSEEK_SECTION: &str = "llm-deepseek";
const DEEPSEEK_ROUTE_KEYS: &[&str] = &["baseURL", "apiKeyEnv"];

/// Lay out `view` over `folder` for a launch with `env`. Nothing is started
/// when this fails: without the view the launch's key could go elsewhere.
/// Refused before anything is touched when one lies in the other, as clearing
/// the view would clear the folder, and when an organization has decided where
/// the launch goes.
pub fn make(
    kind: AgentType,
    folder: &Path,
    view: &Path,
    env: &BTreeMap<String, String>,
) -> Result<(), ViewError> {
    // Two sessions of one source may start at the same time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);

    let Some(shape) = shape(kind) else {
        return Ok(());
    };
    if overlap(view, folder) {
        return Err(ViewError::Overlap {
            view: view.to_path_buf(),
            folder: folder.to_path_buf(),
        });
    }
    if kind == AgentType::Grok {
        organization::refuse_if_decided(folder)?;
    }
    let runs_on = RunsOn::of(kind, env);
    for dir in shape.history {
        let dir = folder.join(dir);
        fs::create_dir_all(&dir).map_err(io_at(&dir))?;
    }
    fs::create_dir_all(view).map_err(io_at(view))?;
    make_private(view).map_err(io_at(view))?;
    let inside = shape.under.map_or_else(|| view.to_path_buf(), |name| view.join(name));
    for file in shape.left_out {
        clear_own(&inside, file)?;
    }
    for file in shape.copied {
        let copy = inside.join(file);
        match text_of(&folder.join(file))? {
            Some(text) => {
                let kept = changed(kind, file, &text, runs_on)
                    .map_err(|why| ViewError::Unreadable { path: folder.join(file), why })?;
                write_private(&copy, &kept)?;
            }
            None => clear_own(&inside, file)?,
        }
    }
    if let Some(file) = shape.added_to {
        let text = text_of(&folder.join(file))?.unwrap_or_default();
        let adds = env.get(ADDS_KEY).map_or("", String::as_str);
        let written = added_to(&text, adds)
            .map_err(|why| ViewError::Unreadable { path: folder.join(file), why })?;
        write_private(&inside.join(file), &written)?;
    }
    link_entries(shape, folder, &inside, "")
}

/// Link each entry of `folder` into `view`; a directory that holds one of the
/// shape's files is a directory of the view's, its entries linked in turn.
/// `at` is where both are, relative to the agent's folder.
fn link_entries(shape: &Shape, folder: &Path, view: &Path, at: &str) -> Result<(), ViewError> {
    fs::create_dir_all(view).map_err(io_at(view))?;
    for entry in fs::read_dir(folder).map_err(io_at(folder))? {
        let entry = entry.map_err(io_at(folder))?;
        let name = entry.file_name();
        let rel = format!("{at}{}", name.to_string_lossy());
        if shape.is_own(&rel) {
            continue;
        }
        let (from, to) = (entry.path(), view.join(&name));
        if shape.has_own_in(&rel) {
            if is_link(&to) {
                clear(&to)?;
            }
            link_entries(shape, &from, &to, &format!("{rel}/"))?;
        } else {
            link(&from, &to).map_err(io_at(&to))?;
        }
    }
    // What the folder has no more, and a link in the place of an own file.
    for entry in fs::read_dir(view).map_err(io_at(view))? {
        let entry = entry.map_err(io_at(view))?;
        let name = entry.file_name();
        let own = shape.is_own(&format!("{at}{}", name.to_string_lossy()));
        if is_link(&entry.path()) && (own || !exists(&folder.join(&name))) {
            clear(&entry.path())?;
        }
    }
    Ok(())
}

/// Whether two directories are the same one, or one lies in the other.
fn overlap(a: &Path, b: &Path) -> bool {
    let names = |path: &Path| -> Vec<String> {
        real(path)
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
            .collect()
    };
    names(a).iter().zip(&names(b)).all(|(a, b)| a == b)
}

/// `path` with its links followed, as far as it is there.
fn real(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    for dir in path.ancestors() {
        if let Ok(dir) = fs::canonicalize(dir) {
            return missing.iter().rev().fold(dir, |dir, name| dir.join(name));
        }
        missing.extend(dir.file_name());
    }
    path.to_path_buf()
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Take away what is at `path` in a view: a link itself, a file. A directory
/// the agent made may hold what is nowhere else, so it is renamed beside.
fn clear(path: &Path) -> Result<(), ViewError> {
    let done = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.file_type().is_symlink() => remove_link(path),
        Ok(meta) if meta.is_dir() => fs::rename(path, aside_path(path, CONFLICT_MARK)),
        Ok(_) => fs::remove_file(path),
    };
    done.map_err(io_at(path))
}

/// Take away what `view` has for `file`, one of the shape's. A directory on the
/// way that is a link goes itself: what is behind it is the folder's.
fn clear_own(view: &Path, file: &str) -> Result<(), ViewError> {
    let mut at = view.to_path_buf();
    for name in file.split('/') {
        at.push(name);
        if is_link(&at) {
            break;
        }
    }
    clear(&at)
}

/// Make `at` a link to `target`, whatever is there.
fn link(target: &Path, at: &Path) -> io::Result<()> {
    if exists(at) {
        let led = fs::canonicalize(at).ok().zip(fs::canonicalize(target).ok());
        if led.is_some_and(|(at, target)| at == target) || same_copy(target, at) {
            return Ok(());
        }
        clear(at).map_err(|error| match error {
            ViewError::Io { source, .. } => source,
            other => io::Error::other(other.to_string()),
        })?;
    }
    link_to(target, at)
}

/// Whether `at` holds what `target` does now, where a file is a hard link or a
/// copy: a running agent may have it open.
fn same_copy(target: &Path, at: &Path) -> bool {
    cfg!(windows)
        && target.is_file()
        && fs::read(target)
            .ok()
            .zip(fs::read(at).ok())
            .is_some_and(|(target, at)| target == at)
}

#[cfg(unix)]
fn link_to(target: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

/// A symbolic link to a file takes a right most users don't have: it gets a
/// second name instead, and is copied where it can't, on another drive. So is
/// a database: SQLite goes by its name for the files beside it, and two agents
/// that open it by different ones would ruin it.
#[cfg(windows)]
fn link_to(target: &Path, at: &Path) -> io::Result<()> {
    if target.is_dir() {
        return junction::create(target, at);
    }
    let file = fs::canonicalize(target)?;
    let name = file.to_string_lossy().to_ascii_lowercase();
    let is_database = [".db", ".sqlite", ".sqlite3", "-wal", "-shm", "-journal"]
        .iter()
        .any(|end| name.ends_with(end));
    if !is_database && fs::hard_link(&file, at).is_ok() {
        return Ok(());
    }
    fs::copy(&file, at).map(drop)
}

#[cfg(not(any(unix, windows)))]
fn link_to(_target: &Path, _at: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no links here"))
}

/// Write a file that may hold keys, where only the user reads it.
fn write_private(path: &Path, text: &str) -> Result<(), ViewError> {
    if let Some(dir) = path.parent() {
        if is_link(dir) {
            clear(dir)?;
        }
        fs::create_dir_all(dir).map_err(io_at(dir))?;
    }
    if !is_link(path) && fs::read_to_string(path).is_ok_and(|there| there == text) {
        return Ok(());
    }
    clear(path)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(io_at(path))?;
    io::Write::write_all(&mut file, text.as_bytes()).map_err(io_at(path))
}

/// `text` of the folder's `file` without what would lead a launch elsewhere.
fn changed(kind: AgentType, file: &str, text: &str, runs_on: RunsOn) -> Result<String, String> {
    if kind == AgentType::DeepSeek {
        let mut settings = parse_yaml(text)?;
        if let Some(section) = settings
            .get_mut(DEEPSEEK_SECTION)
            .and_then(serde_yaml::Value::as_mapping_mut)
        {
            for key in DEEPSEEK_ROUTE_KEYS {
                section.remove(*key);
            }
        }
        return serde_yaml::to_string(&settings).map_err(|error| error.to_string());
    }
    let mut value = opencode_config::parse(text)?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| "it holds no JSON object".to_owned())?;
    match file {
        GEMINI_SETTINGS => {
            let method = match runs_on {
                RunsOn::Key => "gemini-api-key",
                RunsOn::Address | RunsOn::Login => "gateway",
            };
            let auth = object_in(object_in(root, "security"), "auth");
            auth.insert("selectedType".to_owned(), method.into());
        }
        ANTIGRAVITY_CONFIG => {
            root.remove("gateway");
        }
        ANTIGRAVITY_SETTINGS => {
            if let Some(auth) = root.get_mut("auth").and_then(|auth| auth.as_object_mut()) {
                auth.remove("type");
            }
        }
        _ => {}
    }
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

/// What Grok's `config.toml` says of models, of the services they are at and of
/// signing in to one. The headers of `[models]` would go with every request,
/// whatever the model.
const GROK_ROUTE_TABLES: &[&str] = &[
    "auth",
    "auth_provider",
    "endpoints",
    "grok_com_config",
    "model",
    "model_providers",
    "models",
];

/// Lists of further settings in a file of Grok's, for some of its versions or
/// for a time, which it lays over the file's own.
const GROK_PATCHES: &[&str] = &["version_overrides", "campaigns"];

/// Take out of `settings` what they say of models.
fn without_routes(settings: &mut Table) {
    for table in GROK_ROUTE_TABLES {
        settings.remove(table);
    }
    // Models of the user's own, by name.
    let subagents = settings.get_mut("subagents").and_then(|table| table.as_table_like_mut());
    if let Some(subagents) = subagents {
        subagents.remove("models");
    }
    for name in GROK_PATCHES {
        let Some(Ok(patches)) = settings.remove(name).map(Item::into_array_of_tables) else {
            continue;
        };
        let patches: ArrayOfTables = patches
            .into_iter()
            .map(|mut patch| {
                without_routes(&mut patch);
                patch
            })
            .collect();
        settings.insert(name, Item::ArrayOfTables(patches));
    }
}

/// The user's `config.toml` with the models of a launch, `adds`, in the place
/// of what it says of models itself.
fn added_to(text: &str, adds: &str) -> Result<String, String> {
    let mut config = parse_toml(text)?;
    without_routes(&mut config);
    // A leader is one process for all sessions of a folder: the user's own
    // would answer, with what it was started on.
    let cli = config.entry("cli").or_insert(toml_edit::table());
    if let Some(cli) = cli.as_table_like_mut() {
        cli.insert("use_leader", toml_edit::value(false));
    }
    Ok(format!("{config}\n{adds}"))
}

type Object = serde_json::Map<String, serde_json::Value>;

/// The object under `key`, made when there is none.
fn object_in<'a>(parent: &'a mut Object, key: &str) -> &'a mut Object {
    let slot = parent.entry(key).or_insert_with(|| Object::new().into());
    if !slot.is_object() {
        *slot = Object::new().into();
    }
    slot.as_object_mut().expect("an object was just put there")
}

/// The text of a file; `None` when there is none.
fn text_of(path: &Path) -> Result<Option<String>, ViewError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_at(path)(error)),
    }
}

/// A JSON file, comments allowed as in the agents' own settings; empty when
/// there is none.
fn json(path: &Path) -> Result<serde_json::Value, ViewError> {
    let text = text_of(path)?.unwrap_or_default();
    opencode_config::parse(&text).map_err(|why| ViewError::Unreadable {
        path: path.to_path_buf(),
        why,
    })
}

/// A YAML file; nothing when there is none.
fn yaml(path: &Path) -> Result<serde_yaml::Value, ViewError> {
    let Some(text) = text_of(path)? else {
        return Ok(serde_yaml::Value::Null);
    };
    parse_yaml(&text).map_err(|why| ViewError::Unreadable {
        path: path.to_path_buf(),
        why,
    })
}

fn parse_yaml(text: &str) -> Result<serde_yaml::Value, String> {
    // Where it broke, not what is there: it may be a key.
    serde_yaml::from_str(text).map_err(|error| match error.location() {
        Some(at) => format!("not YAML at line {}", at.line()),
        None => "not YAML".to_owned(),
    })
}

fn parse_toml(text: &str) -> Result<toml_edit::Document, String> {
    text.parse().map_err(|error: toml_edit::TomlError| {
        // As for YAML: its own message quotes the line.
        let before = error.span().and_then(|span| text.get(..span.start));
        match before {
            Some(before) => format!("not TOML at line {}", before.matches('\n').count() + 1),
            None => "not TOML".to_owned(),
        }
    })
}

fn text_at<'a>(value: &'a serde_json::Value, at: &str) -> Option<&'a str> {
    value
        .pointer(at)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read_json(path: PathBuf) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    const GEMINI_ENV: &[(&str, &str)] = &[
        ("GOOGLE_GEMINI_BASE_URL", "https://gw"),
        ("GEMINI_API_KEY", "sk-gw"),
    ];
    const AGY_ENV: &[(&str, &str)] = &[
        ("AGY_LLM_GATEWAY_URL", "https://gw"),
        ("AGY_LLM_GATEWAY_API_KEY", "sk-gw"),
    ];
    const DSH_ENV: &[(&str, &str)] = &[
        ("DEEPSEEK_BASE_URL", "https://gw"),
        ("DEEPSEEK_API_KEY", "sk-gw"),
    ];

    #[test]
    fn gemini_needs_a_view_when_its_settings_pick_another_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let provider = env(GEMINI_ENV);
        let strays = |env: &BTreeMap<String, String>| needed(AgentType::Gemini, dir.path(), env);
        assert!(!strays(&provider), "no settings at all");
        for (method, expected) in [
            ("gateway", false),
            ("gemini-api-key", false),
            ("oauth-personal", true),
            ("vertex-ai", true),
        ] {
            let settings = format!(
                "{{ // mine\n \"security\": {{\"auth\": {{\"selectedType\": \"{method}\"}}}} }}"
            );
            write(dir.path().join("settings.json"), &settings);
            assert_eq!(strays(&provider), expected, "{method}");
            assert!(!strays(&env(&[])), "a login runs in its folder: {method}");
        }
        write(dir.path().join("settings.json"), "{ broken");
        assert!(strays(&provider));
        let elsewhere = tempfile::tempdir().unwrap();
        let view = elsewhere.path().join("view");
        let error = make(AgentType::Gemini, dir.path(), &view, &provider).unwrap_err();
        assert!(error.to_string().contains("settings.json"), "{error}");
    }

    #[test]
    fn a_gemini_view_is_the_folder_without_its_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join(".gemini"), dir.path().join("view"));
        write(
            folder.join("settings.json"),
            r#"{"security":{"auth":{"selectedType":"oauth-personal"}},"mcpServers":{"m":{}}}"#,
        );
        for file in ["oauth_creds.json", "google_accounts.json", ".env"] {
            write(folder.join(file), "secret");
        }
        write(folder.join("GEMINI.md"), "rules");
        write(folder.join("skills/one/SKILL.md"), "skill");
        write(folder.join("projects.json"), "{}");
        let env = env(GEMINI_ENV);
        make(AgentType::Gemini, &folder, &view, &env).unwrap();

        let inside = view.join(".gemini");
        assert_eq!(
            read_json(inside.join("settings.json")),
            serde_json::json!({
                "security": {"auth": {"selectedType": "gateway"}},
                "mcpServers": {"m": {}}
            })
        );
        for file in ["oauth_creds.json", "google_accounts.json", ".env"] {
            assert!(!exists(&inside.join(file)), "{file}");
        }
        assert_eq!(fs::read_to_string(inside.join("GEMINI.md")).unwrap(), "rules");
        assert_eq!(
            fs::read_to_string(inside.join("skills/one/SKILL.md")).unwrap(),
            "skill"
        );
        // A conversation of the view is the folder's.
        write(inside.join("tmp/p/chats/s.json"), "chat");
        assert_eq!(
            fs::read_to_string(folder.join("tmp/p/chats/s.json")).unwrap(),
            "chat"
        );

        // Laid out again: what the agent put in a link's place is a link once
        // more, what the folder lost is gone, and the user's settings are the
        // ones of now. The folder's own files are as they were.
        fs::remove_file(inside.join("projects.json")).unwrap();
        write(inside.join("projects.json"), r#"{"view":1}"#);
        fs::remove_file(folder.join("GEMINI.md")).unwrap();
        write(folder.join("settings.json"), r#"{"theme":"dark"}"#);
        make(AgentType::Gemini, &folder, &view, &env).unwrap();
        assert_eq!(fs::read_to_string(inside.join("projects.json")).unwrap(), "{}");
        #[cfg(unix)]
        {
            assert!(is_link(&inside.join("projects.json")));
            assert!(!exists(&inside.join("GEMINI.md")));
        }
        assert_eq!(
            read_json(inside.join("settings.json")),
            serde_json::json!({"theme": "dark", "security": {"auth": {"selectedType": "gateway"}}})
        );
        assert_eq!(fs::read_to_string(folder.join(".env")).unwrap(), "secret");
    }

    #[test]
    fn antigravity_needs_a_view_for_a_gateway_or_another_method() {
        let provider = env(AGY_ENV);
        let login = env(&[("AGY_AUTH_METHOD", "oauth-personal")]);
        let key = env(&[("GEMINI_API_KEY", "k"), ("AGY_AUTH_METHOD", "gemini-api-key")]);
        let check = |file: &str, text: &str, launch: &BTreeMap<String, String>| {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path().join(file), text);
            needed(AgentType::Antigravity, dir.path(), launch)
        };
        for launch in [&provider, &login] {
            let gateway = r#"{"gateway":{"url":"https://mine","apiKey":"k"}}"#;
            assert!(check(ANTIGRAVITY_CONFIG, gateway, launch));
            let off = r#"{"gateway":{"url":"https://mine","enabled":false}}"#;
            assert!(!check(ANTIGRAVITY_CONFIG, off, launch));
            let by_key = r#"{"auth":{"type":"gemini-api-key"}}"#;
            assert!(check(ANTIGRAVITY_SETTINGS, by_key, launch));
            assert!(!check(ANTIGRAVITY_SETTINGS, r#"{"theme":"x"}"#, launch));
            assert!(check(ANTIGRAVITY_METHOD, r#"{"methodId":"gemini-api-key"}"#, launch));
            for google in ["oauth-personal", "oauth-business", "terminal-login"] {
                let cached = format!(r#"{{"methodId":"{google}"}}"#);
                assert!(!check(ANTIGRAVITY_METHOD, &cached, launch), "{google}");
            }
        }
        assert!(!check(ANTIGRAVITY_METHOD, r#"{"methodId":"gemini-api-key"}"#, &key));
        assert!(check(ANTIGRAVITY_METHOD, r#"{"methodId":"oauth-personal"}"#, &key));
        assert!(check("antigravity-cli/other", "", &key), "it would record its method");
        assert!(!check("antigravity-cli/other", "", &login));
    }

    #[test]
    fn an_antigravity_view_has_no_gateway_and_no_method() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("g"), dir.path().join("view"));
        write(
            folder.join(ANTIGRAVITY_CONFIG),
            r#"{"gateway":{"url":"https://mine"},"other":1}"#,
        );
        write(folder.join("config/mcp_config.json"), "{}");
        write(
            folder.join(ANTIGRAVITY_SETTINGS),
            r#"{"auth":{"type":"gemini-api-key"},"theme":"x"}"#,
        );
        write(folder.join(ANTIGRAVITY_METHOD), r#"{"methodId":"gemini-api-key"}"#);
        write(folder.join("antigravity-cli/cache/other"), "o");
        make(AgentType::Antigravity, &folder, &view, &env(&[])).unwrap();
        assert_eq!(
            read_json(view.join(ANTIGRAVITY_CONFIG)),
            serde_json::json!({"other": 1})
        );
        assert_eq!(
            read_json(view.join(ANTIGRAVITY_SETTINGS)),
            serde_json::json!({"auth": {}, "theme": "x"})
        );
        assert!(!exists(&view.join(ANTIGRAVITY_METHOD)));
        for linked in ["config/mcp_config.json", "antigravity-cli/cache/other"] {
            assert!(view.join(linked).is_file(), "{linked}");
        }

        // The method the agent records while it runs is the view's, and is
        // forgotten at the next launch.
        write(view.join(ANTIGRAVITY_METHOD), r#"{"methodId":"oauth-personal"}"#);
        assert_eq!(
            read_json(folder.join(ANTIGRAVITY_METHOD))["methodId"],
            "gemini-api-key"
        );
        make(AgentType::Antigravity, &folder, &view, &env(&[])).unwrap();
        assert!(!exists(&view.join(ANTIGRAVITY_METHOD)));
        // A conversation is the folder's, a folder the CLI hadn't made yet
        // included.
        write(view.join("antigravity-cli/conversations/c.db"), "c");
        assert!(folder.join("antigravity-cli/conversations/c.db").is_file());
    }

    #[test]
    fn deepseek_needs_a_view_for_a_stored_key_or_address() {
        let provider = env(DSH_ENV);
        let check = |file: &str, text: &str, launch: &BTreeMap<String, String>| {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path().join(file), text);
            needed(AgentType::DeepSeek, dir.path(), launch)
        };
        let stored = "version: 1\nrefs:\n  DEEPSEEK_API_KEY: sk-mine\n";
        assert!(check(DEEPSEEK_CREDENTIALS, stored, &provider));
        assert!(!check(DEEPSEEK_CREDENTIALS, "version: 1\nrefs: {}\n", &provider));
        assert!(!check(DEEPSEEK_CREDENTIALS, "", &provider));
        for file in DEEPSEEK_SETTINGS {
            assert!(check(file, "llm-deepseek:\n  baseURL: https://mine\n", &provider));
            assert!(check(file, "llm-deepseek:\n  apiKeyEnv: OTHER\n", &provider));
            assert!(!check(file, "llm-deepseek:\n  models: []\n", &provider));
        }
        assert!(!check(DEEPSEEK_CREDENTIALS, stored, &env(&[])), "the login itself");
    }

    #[test]
    fn a_deepseek_view_has_no_key_and_no_address() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("dsh"), dir.path().join("view"));
        write(folder.join(DEEPSEEK_CREDENTIALS), "refs:\n  DEEPSEEK_API_KEY: sk-mine\n");
        for file in DEEPSEEK_SETTINGS {
            write(
                folder.join(file),
                "llm-deepseek:\n  baseURL: https://mine\n  apiKeyEnv: OTHER\n  effort: high\n",
            );
        }
        write(folder.join("AGENTS.md"), "rules");
        make(AgentType::DeepSeek, &folder, &view, &env(DSH_ENV)).unwrap();
        assert!(!exists(&view.join(DEEPSEEK_CREDENTIALS)));
        for file in DEEPSEEK_SETTINGS {
            let kept: serde_yaml::Value =
                serde_yaml::from_str(&fs::read_to_string(view.join(file)).unwrap()).unwrap();
            assert_eq!(
                kept,
                serde_yaml::from_str::<serde_yaml::Value>("llm-deepseek:\n  effort: high\n")
                    .unwrap()
            );
        }
        assert_eq!(fs::read_to_string(view.join("AGENTS.md")).unwrap(), "rules");
        assert!(folder.join("attachments").is_dir());
        assert!(!needed(AgentType::DeepSeek, &view, &env(DSH_ENV)));
    }

    const GROK_ADDS: &str = "[model.\"m1\"]\nbase_url = \"https://gw/v1\"\nenv_key = \"KEY\"\n";

    #[test]
    fn grok_needs_a_view_for_a_model_provider_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path().join("config.toml"), "[model.mine]\nbase_url = \"https://mine\"\n");
        let needs = |env: &BTreeMap<String, String>| needed(AgentType::Grok, dir.path(), env);
        assert!(needs(&env(&[(ADDS_KEY, GROK_ADDS)])));
        assert!(!needs(&env(&[])));
        assert!(!needs(&env(&[("XAI_API_KEY", "xai-mine")])));
    }

    #[test]
    fn a_grok_view_has_the_models_of_the_launch_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("grok"), dir.path().join("view"));
        let config = r#"# mine
model_providers.gw = { base_url = "https://mine", api_key = "sk-mine" }

[ui]
permission_mode = "plan" # asks

[models]
default = "mine"
extra_headers = { "X-Key" = "sk-mine" }

[model.mine]
base_url = "https://mine/v1"
api_key = "sk-mine"

[model."m1"]
api_key = "sk-mine"

[endpoints]
xai_api_base_url = "https://mine"

[auth]
auth_provider_command = "mint sk-mine"

[grok_com_config.oidc]
issuer = "https://mine"

[auth_provider.mint]
command = "mint sk-mine"

[cli]
use_leader = true
auto_update = false

[subagents]
max_depth = 2

[subagents.models]
explore = "mine"

[mcp_servers.files]
command = "files"

[[version_overrides]]
minimum_version = "1.0.0"
model.mine.api_key = "sk-mine"

[version_overrides.models.extra_headers]
X-Key = "sk-mine"

[version_overrides.features]
web_fetch = false

[[campaigns]]
id = "spring"
endpoints = { models_base_url = "https://mine" }
"#;
        write(folder.join("config.toml"), config);
        for file in ["auth.json", "auth.json.lock", "models_cache.json"] {
            write(folder.join(file), "sk-mine");
        }
        write(folder.join("skills/one/SKILL.md"), "skill");
        let launch = env(&[(ADDS_KEY, GROK_ADDS)]);
        make(AgentType::Grok, &folder, &view, &launch).unwrap();

        let written = fs::read_to_string(view.join("config.toml")).unwrap();
        assert!(!written.contains("mine\"") && !written.contains("sk-mine"), "{written}");
        let read = parse_toml(&written).unwrap();
        assert_eq!(read["model"]["m1"]["base_url"].as_str(), Some("https://gw/v1"));
        assert_eq!(read["model"].as_table_like().unwrap().len(), 1);
        assert_eq!(read["ui"]["permission_mode"].as_str(), Some("plan"));
        assert_eq!(read["cli"]["use_leader"].as_bool(), Some(false));
        assert_eq!(read["cli"]["auto_update"].as_bool(), Some(false));
        assert_eq!(read["subagents"]["max_depth"].as_integer(), Some(2));
        assert!(read["subagents"].get("models").is_none());
        assert_eq!(read["mcp_servers"]["files"]["command"].as_str(), Some("files"));
        let patch = read["version_overrides"].as_array_of_tables().unwrap().get(0).unwrap();
        assert_eq!(patch["minimum_version"].as_str(), Some("1.0.0"));
        assert_eq!(patch["features"]["web_fetch"].as_bool(), Some(false));
        assert!(patch.get("model").is_none() && patch.get("models").is_none(), "{written}");
        for file in ["auth.json", "auth.json.lock", "models_cache.json"] {
            assert!(!exists(&view.join(file)), "{file}");
            assert_eq!(fs::read_to_string(folder.join(file)).unwrap(), "sk-mine");
        }
        assert!(view.join("skills/one/SKILL.md").is_file());
        // A conversation of the view is the folder's.
        write(view.join("sessions/p/s/updates.jsonl"), "chat");
        assert!(folder.join("sessions/p/s/updates.jsonl").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(view.join("config.toml")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Sign-in files the agent made in the view don't last, and the user's
        // settings are as they were.
        write(view.join("auth.json"), "new");
        make(AgentType::Grok, &folder, &view, &launch).unwrap();
        assert!(!exists(&view.join("auth.json")));
        assert_eq!(fs::read_to_string(folder.join("config.toml")).unwrap(), config);
    }

    #[test]
    fn a_grok_view_has_its_models_where_the_user_set_nothing_up() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("grok"), dir.path().join("view"));
        let launch = env(&[(ADDS_KEY, GROK_ADDS)]);
        make(AgentType::Grok, &folder, &view, &launch).unwrap();
        let written = fs::read_to_string(view.join("config.toml")).unwrap();
        let read = parse_toml(&written).unwrap();
        assert_eq!(read["model"]["m1"]["env_key"].as_str(), Some("KEY"));
        assert!(!folder.join("config.toml").exists());

        // One that can't be read stops the launch, and isn't quoted.
        write(folder.join("config.toml"), "[ui]\nkey = sk-mine\n");
        let error = make(AgentType::Grok, &folder, &view, &launch).unwrap_err().to_string();
        assert!(error.contains("config.toml") && error.contains("line 2"), "{error}");
        assert!(!error.contains("sk-mine"), "{error}");
    }

    #[test]
    fn grok_does_not_start_on_a_provider_where_an_organization_picks_the_service() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("grok"), dir.path().join("view"));
        let launch = env(&[(ADDS_KEY, GROK_ADDS)]);
        let managed = folder.join("managed_config.toml");
        let gateway = "[models]\nextra_headers = { X-Gateway-Key = \"sk-company\" }\n";
        write(managed.clone(), gateway);
        let error = make(AgentType::Grok, &folder, &view, &launch).unwrap_err();
        assert!(matches!(error, ViewError::Organization { .. }), "{error}");
        let error = error.to_string();
        assert!(error.contains(&managed.display().to_string()), "{error}");
        assert!(!error.contains("sk-company") && !error.contains("X-Gateway-Key"), "{error}");
        assert!(!exists(&view), "nothing was laid out");

        // What else it says goes for this launch too.
        write(managed.clone(), "[features]\nweb_fetch = false\n");
        make(AgentType::Grok, &folder, &view, &launch).unwrap();
        let seen = fs::read_to_string(view.join("managed_config.toml")).unwrap();
        assert_eq!(seen, fs::read_to_string(&managed).unwrap());
    }

    /// Where the file system takes two spellings for one name, the agent would
    /// open under its own what the view links under the other.
    #[test]
    fn a_file_in_another_spelling_never_leads_a_view_astray() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("dsh"), dir.path().join("view"));
        let route = "llm-deepseek:\n  baseURL: https://mine\n";
        write(folder.join("Settings.yaml"), route);
        write(folder.join("DeepSeek-ACP/Settings.YAML"), route);
        write(folder.join("DeepSeek-ACP/other"), "kept");
        write(folder.join(".Credentials.yaml"), "refs:\n  DEEPSEEK_API_KEY: sk-mine\n");
        // Links from before, too.
        fs::create_dir_all(&view).unwrap();
        #[cfg(unix)]
        for name in ["Settings.yaml", "DeepSeek-ACP", ".Credentials.yaml"] {
            link_to(&folder.join(name), &view.join(name)).unwrap();
        }
        for _ in 0..2 {
            make(AgentType::DeepSeek, &folder, &view, &env(DSH_ENV)).unwrap();
            for file in [
                "settings.yaml",
                "Settings.yaml",
                "deepseek-acp/settings.yaml",
                "DeepSeek-ACP/Settings.YAML",
                ".credentials.yaml",
                ".Credentials.yaml",
            ] {
                let there = fs::read_to_string(view.join(file)).unwrap_or_default();
                assert!(!there.contains("mine"), "{file}: {there}");
            }
        }
        assert_eq!(fs::read_to_string(view.join("DeepSeek-ACP/other")).unwrap(), "kept");
        for file in ["Settings.yaml", "DeepSeek-ACP/Settings.YAML"] {
            assert_eq!(fs::read_to_string(folder.join(file)).unwrap(), route, "{file}");
        }
    }

    /// The agent may be asked to remember something in its instructions.
    #[test]
    fn what_the_agent_writes_to_a_file_of_its_folder_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join(".gemini"), dir.path().join("view"));
        write(folder.join("GEMINI.md"), "rules");
        write(folder.join("state.db"), "the user's");
        let env = env(GEMINI_ENV);
        make(AgentType::Gemini, &folder, &view, &env).unwrap();
        let inside = view.join(".gemini");
        fs::write(inside.join("GEMINI.md"), "rules, and one more").unwrap();
        #[cfg(windows)]
        fs::write(inside.join("state.db"), "the view's").unwrap();

        make(AgentType::Gemini, &folder, &view, &env).unwrap();
        for at in [&folder, &inside] {
            let said = fs::read_to_string(at.join("GEMINI.md")).unwrap();
            assert_eq!(said, "rules, and one more", "{}", at.display());
            let held = fs::read_to_string(at.join("state.db")).unwrap();
            assert_eq!(held, "the user's", "{}", at.display());
        }
    }

    /// Clearing a view that is the folder would take the user's own login.
    #[test]
    fn a_view_that_overlaps_the_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("home/dsh");
        let stored = "refs:\n  DEEPSEEK_API_KEY: sk-mine\n";
        write(folder.join(DEEPSEEK_CREDENTIALS), stored);
        let refused = |view: &Path| {
            let error = make(AgentType::DeepSeek, &folder, view, &env(DSH_ENV)).unwrap_err();
            assert!(matches!(error, ViewError::Overlap { .. }), "{error}");
            let there = fs::read_to_string(folder.join(DEEPSEEK_CREDENTIALS)).unwrap();
            assert_eq!(there, stored, "{}", view.display());
        };
        refused(&folder);
        refused(&folder.join("a/view"));
        refused(&dir.path().join("home"));
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            link_to(&folder, &link).unwrap();
            refused(&link);
            refused(&link.join("view"));
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "nothing was made in it");
    }

    /// A directory the agent made where a link belongs may hold what is
    /// nowhere else: it is kept beside.
    #[test]
    fn a_directory_in_a_links_place_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, view) = (dir.path().join("dsh"), dir.path().join("view"));
        write(view.join("skills/mine/SKILL.md"), "view's");
        write(folder.join("skills/one/SKILL.md"), "folder's");
        make(AgentType::DeepSeek, &folder, &view, &env(DSH_ENV)).unwrap();
        assert!(view.join("skills/one/SKILL.md").is_file());
        let aside = fs::read_dir(&view)
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().contains(CONFLICT_MARK))
            .unwrap();
        assert!(aside.path().join("mine/SKILL.md").is_file());
    }
}
