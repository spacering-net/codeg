//! pi driver: `auth` (task D5). Whether a Pi instance is signed in, and
//! the sign-in helpers B8's service calls (DESIGN §8A, §16.4, §16.5).
//!
//! [`PiAuthProbe`] reads files and the environment only: the instance's
//! agent dir (`PI_CODING_AGENT_DIR`: `settings.json` for the selected
//! provider, `auth.json` for stored credentials, `models.json` for custom
//! providers), and the environment Pi runs with ([`effective_env`]: the
//! launch's `env_set` over what Codeg runs with, less `env_remove`). Which
//! variables carry a provider's key is Pi's own table, read from the
//! installed Pi ([`KeyVariables`], pi-ai's `getApiKeyEnvVars`). Nothing is
//! spawned and no token is refreshed.
//!
//! The selected provider (or, with none selected, any provider) with a
//! credential in the files or the environment is signed in; with none
//! anywhere, signed out. What Codeg can't judge is `unknown`, never signed
//! out: a file that doesn't parse, a key only a `!command` gives, a
//! provider on a cloud SDK's credential chain, or no credential in the
//! files when Pi's variable table can't be found (a standalone binary).
//! The account is an opaque id (OAuth `accountId`), hashed: never a name or
//! an email, and no file content or variable value is logged.
//!
//! Sign-in (B8): `pi auth login <provider>` in Codeg's PTY under the
//! launch ([`login_command`], `--no-browser` for a remote client), its exit
//! read by [`classify_login_exit`]; an API key goes straight into
//! `auth.json` in Pi's format ([`write_api_key`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AuthState, ResolvedLaunch};
use codeg_protocol::models::agent::AgentType;
use serde_json::{Map, Value};

use super::trust::{agent_dir, DirLock};
use crate::agents::catalog;
use crate::commands::mcp_engine::fsio;
use crate::driver::process::LaunchSpec;
use crate::driver::{AccountIdentity, AuthProbe, AuthReport};

/// Pi's credential store in the agent dir.
pub const AUTH_FILE: &str = "auth.json";
/// Custom providers.
pub const MODELS_FILE: &str = "models.json";
/// Global settings (`defaultProvider`).
pub const SETTINGS_FILE: &str = "settings.json";

/// Pi's table of the variables each provider's key is read from (pi-ai
/// `env-api-keys`, `getApiKeyEnvVars`), as the installed Pi has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyVariables(BTreeMap<String, Vec<String>>);

/// The function the table is in, in pi-ai's `dist` and Pi's bundle alike.
const KEY_TABLE_FN: &str = "function getApiKeyEnvVars(";
/// pi-ai's module with the table.
const KEY_TABLE_FILE: &str = "env-api-keys.js";
/// Pi's npm scope.
const SCOPE: &str = "@earendil-works";
/// A bundle chunk larger than this isn't the table's.
const MAX_CHUNK: u64 = 256 * 1024;
/// How far up from the program the packages are looked for.
const MAX_ANCESTORS: usize = 6;

impl KeyVariables {
    /// The table in `source` (a pi-ai `env-api-keys.js` or a bundle chunk
    /// with it): the providers it special-cases (`if (provider === "x")
    /// return [...]`) and its map (`{ x: "VAR", "y-z": ["A", "B"] }`).
    /// `None` when `source` has no table.
    pub fn parse(source: &str) -> Option<Self> {
        static CONSTANT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        static CASE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        static ENTRY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let constant = CONSTANT.get_or_init(|| {
            regex::Regex::new(r#"\b([A-Z][A-Z0-9_]*)\s*=\s*"([A-Za-z_][A-Za-z0-9_]*)""#)
                .expect("a valid pattern")
        });
        let case = CASE.get_or_init(|| {
            regex::Regex::new(
                r#"provider\s*===\s*"([^"]+)"\s*\)\s*\{?\s*return\s*\[([^\]]*)\]"#,
            )
            .expect("a valid pattern")
        });
        let entry = ENTRY.get_or_init(|| {
            regex::Regex::new(concat!(
                r#"(?:"([^"\s]+)"|\b([A-Za-z_][A-Za-z0-9_]*))\s*:\s*"#,
                r#"(?:"([A-Za-z_][A-Za-z0-9_]*)"|\[([^\]]*)\])"#,
            ))
            .expect("a valid pattern")
        });
        let start = source.find(KEY_TABLE_FN)?;
        let body = &source[start..];
        let end = body[KEY_TABLE_FN.len()..]
            .find("function ")
            .map_or(body.len(), |end| end + KEY_TABLE_FN.len());
        let body = &body[..end];
        let constants: BTreeMap<&str, &str> = constant
            .captures_iter(source)
            .filter_map(|found| Some((found.get(1)?.as_str(), found.get(2)?.as_str())))
            .collect();
        let names = |list: &str| -> Vec<String> {
            list.split(',')
                .map(str::trim)
                .filter_map(|item| match item.strip_prefix('"') {
                    Some(quoted) => quoted.strip_suffix('"'),
                    None => constants.get(item).copied(),
                })
                .filter(|name| is_variable_name(name))
                .map(str::to_owned)
                .collect()
        };
        let mut table = BTreeMap::new();
        for found in case.captures_iter(body) {
            let variables = names(&found[2]);
            if !variables.is_empty() {
                table.insert(found[1].to_owned(), variables);
            }
        }
        for found in entry.captures_iter(body) {
            let Some(provider) = found.get(1).or_else(|| found.get(2)) else {
                continue;
            };
            let variables = match (found.get(3), found.get(4)) {
                (Some(one), _) => vec![one.as_str().to_owned()],
                (None, Some(list)) => names(list.as_str()),
                (None, None) => Vec::new(),
            };
            if !variables.is_empty() {
                table
                    .entry(provider.as_str().to_owned())
                    .or_insert(variables);
            }
        }
        (!table.is_empty()).then_some(Self(table))
    }

    /// The table of the Pi `program` runs (a bare name looked up on the
    /// `PATH` of `env`): `None` when it can't be found.
    pub fn of_program(program: &Path, env: &BTreeMap<String, String>) -> Option<Self> {
        let program = find_program(program, env)?;
        let program = fs::canonicalize(&program).unwrap_or(program);
        for at in program.ancestors().skip(1).take(MAX_ANCESTORS) {
            let found = packages_at(at)
                .into_iter()
                .find_map(|package| Self::in_package(&package));
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// The table in an installed package: Pi's bundle (`dist/bundle/chunks`)
    /// or pi-ai (`dist/env-api-keys.js`).
    fn in_package(package: &Path) -> Option<Self> {
        let module = package.join("dist").join(KEY_TABLE_FILE);
        if let Some(table) = read_small(&module, u64::MAX).and_then(|text| Self::parse(&text)) {
            return Some(table);
        }
        let chunks = package.join("dist").join("bundle").join("chunks");
        let mut chunks: Vec<PathBuf> = fs::read_dir(chunks)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "js"))
            .collect();
        chunks.sort();
        chunks
            .iter()
            .filter_map(|chunk| read_small(chunk, MAX_CHUNK))
            .filter(|text| text.contains(KEY_TABLE_FN))
            .find_map(|text| Self::parse(&text))
    }

    /// The variables `provider`'s key is read from.
    fn of(&self, provider: &str) -> &[String] {
        self.0.get(provider).map_or(&[], Vec::as_slice)
    }

    /// Whether `env` sets one of `provider`'s variables.
    fn keyed(&self, provider: &str, env: &BTreeMap<String, String>) -> bool {
        self.of(provider).iter().any(|name| is_set(env, name))
    }

    /// The providers `env` sets a variable of.
    fn any_keyed(&self, env: &BTreeMap<String, String>) -> bool {
        self.0.keys().any(|provider| self.keyed(provider, env))
    }
}

/// The packages that may sit at `at`, a directory above the program: `at`
/// itself (Pi's package), Pi's and pi-ai's packages in a `node_modules`
/// at or under it (hoisted or nested in Pi's).
fn packages_at(at: &Path) -> Vec<PathBuf> {
    let mut packages = vec![at.to_path_buf()];
    let name = at.file_name().and_then(|name| name.to_str());
    let scopes = match name {
        Some(SCOPE) => vec![at.to_path_buf()],
        Some("node_modules") => vec![at.join(SCOPE)],
        _ => vec![at.join("node_modules").join(SCOPE)],
    };
    for scope in scopes {
        let pi = scope.join("pi-coding-agent");
        packages.push(pi.join("node_modules").join(SCOPE).join("pi-ai"));
        packages.push(pi);
        packages.push(scope.join("pi-ai"));
    }
    packages
}

/// `path`'s text when it is a file of at most `limit` bytes.
fn read_small(path: &Path, limit: u64) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// `program` as a path: as it is when it names a directory, else looked up
/// on `env`'s `PATH` (with `PATHEXT`'s extensions on Windows).
fn find_program(program: &Path, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    if program.components().count() > 1 || program.is_absolute() {
        return Some(program.to_path_buf());
    }
    let path = env.get("PATH").or_else(|| env.get("Path"))?;
    let extensions: Vec<String> = if cfg!(windows) {
        let pathext = env.get("PATHEXT").map_or(".COM;.EXE;.BAT;.CMD", String::as_str);
        std::iter::once(String::new())
            .chain(pathext.split(';').map(str::to_owned))
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(path).find_map(|dir| {
        extensions.iter().find_map(|ext| {
            let mut name = program.as_os_str().to_owned();
            name.push(ext);
            let candidate = dir.join(name);
            candidate.is_file().then_some(candidate)
        })
    })
}

fn is_set(env: &BTreeMap<String, String>, name: &str) -> bool {
    env.get(name).is_some_and(|value| !value.is_empty())
}

/// Where the probe reads the environment Codeg runs with, which a launch
/// inherits. Tests give their own.
pub trait EnvSource: Send + Sync {
    fn vars(&self) -> BTreeMap<String, String>;
}

/// This process's environment.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessEnv;

impl EnvSource for ProcessEnv {
    fn vars(&self) -> BTreeMap<String, String> {
        std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .collect()
    }
}

/// The environment `launch` runs Pi with: `inherited` less the launch's
/// `env_remove`, its `env_set` over that (an empty value unsets, as in
/// [`LaunchSpec::env`]).
pub fn effective_env(
    launch: &ResolvedLaunch,
    inherited: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = inherited;
    for name in &launch.env_remove {
        env.remove(name);
    }
    for (name, value) in &launch.env_set {
        if value.is_empty() {
            env.remove(name);
        } else {
            env.insert(name.clone(), value.clone());
        }
    }
    env
}

/// Providers whose credentials live outside Pi's files (cloud SDK chains):
/// without a stored one, Codeg can't tell.
const AMBIENT_PROVIDERS: [&str; 2] = ["amazon-bedrock", "google-vertex"];

/// What a provider's credential says.
#[derive(Debug, Clone, PartialEq)]
enum Found {
    /// None here.
    Missing,
    /// One Codeg can't resolve (a `!command`, an unset variable, a custom
    /// provider that may need none).
    Unresolved,
    /// A stored key or a configured variable.
    Key,
    /// An OAuth login.
    OAuth {
        account: Option<String>,
        expires: Option<i64>,
    },
}

/// The parsed files of an agent dir; `None` for a file that doesn't
/// parse.
struct Files {
    settings: Option<Value>,
    auth: Option<Map<String, Value>>,
    models: Option<Value>,
}

/// A JSON file's value: `Some(None)` when it is missing, `None` when it
/// doesn't parse.
fn read_json(path: &Path) -> Option<Option<Value>> {
    match fsio::read_bytes(path) {
        Ok(None) => Some(None),
        Ok(Some(bytes)) => {
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            serde_json::from_str(text).ok().map(Some)
        }
        Err(_) => None,
    }
}

/// An `auth.json` entry Pi takes (`ReadOnlyAuthStorage.load`): an
/// `api_key` whose `key` is a string and whose `env` holds strings (both
/// optional), or an `oauth` with string `access` and `refresh` and a finite
/// `expires`.
fn valid_credential(entry: &Value) -> bool {
    let Some(entry) = entry.as_object() else {
        return false;
    };
    match entry.get("type").and_then(Value::as_str) {
        Some("api_key") => {
            let key = entry.get("key").is_none_or(Value::is_string);
            let env = entry.get("env").is_none_or(|env| {
                env.as_object()
                    .is_some_and(|env| env.values().all(Value::is_string))
            });
            key && env
        }
        Some("oauth") => {
            let text = |name: &str| entry.get(name).is_some_and(Value::is_string);
            // serde_json has no NaN or infinity: any number is finite.
            text("access") && text("refresh") && entry.get("expires").is_some_and(Value::is_number)
        }
        _ => false,
    }
}

/// A `models.json` whose providers Codeg can read: an object, its
/// `providers` (if any) an object of objects, each `apiKey` a string.
fn judgeable_models(models: &Value) -> bool {
    let Some(models) = models.as_object() else {
        return false;
    };
    match models.get("providers") {
        None => true,
        Some(Value::Object(providers)) => providers.values().all(|provider| {
            provider.as_object().is_some_and(|provider| {
                provider.get("apiKey").is_none_or(Value::is_string)
            })
        }),
        Some(_) => false,
    }
}

impl Files {
    fn read(agent_dir: &Path) -> Option<Self> {
        let settings = read_json(&agent_dir.join(SETTINGS_FILE))?;
        // Pi rejects the whole store for one entry it doesn't take.
        let auth = match read_json(&agent_dir.join(AUTH_FILE))? {
            None => None,
            Some(Value::Object(auth)) if auth.values().all(valid_credential) => Some(auth),
            Some(_) => return None,
        };
        let models = read_json(&agent_dir.join(MODELS_FILE))?;
        if !models.as_ref().is_none_or(judgeable_models) {
            return None;
        }
        Some(Self {
            settings,
            auth,
            models,
        })
    }

    fn selected(&self) -> Option<&str> {
        self.settings
            .as_ref()?
            .get("defaultProvider")
            .and_then(Value::as_str)
            .filter(|provider| !provider.is_empty())
    }

    fn custom(&self, provider: &str) -> Option<&Value> {
        self.models.as_ref()?.get("providers")?.get(provider)
    }

    /// Every provider a credential may be stored for.
    fn providers(&self) -> Vec<String> {
        let mut providers: Vec<String> = self
            .auth
            .iter()
            .flat_map(|auth| auth.keys().cloned())
            .collect();
        let custom = self.models.as_ref().and_then(|models| models.get("providers"));
        if let Some(Value::Object(custom)) = custom {
            providers.extend(custom.keys().cloned());
        }
        providers.sort();
        providers.dedup();
        providers
    }
}

/// A configured value as Pi resolves it (`resolveConfigValue`): a literal,
/// `$VAR` / `${VAR}` references (resolved from `env`; one unset gives no
/// value, as in Pi), or `!command`.
fn config_value(value: &str, env: &BTreeMap<String, String>) -> Found {
    if value.is_empty() {
        return Found::Missing;
    }
    if value.starts_with('!') {
        return Found::Unresolved;
    }
    if referenced_variables(value)
        .iter()
        .all(|name| is_set(env, name))
    {
        Found::Key
    } else {
        Found::Missing
    }
}

/// The variables a template value names (`$$` and `$!` are escapes).
fn referenced_variables(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut names = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if chars[at] != '$' {
            at += 1;
            continue;
        }
        match chars.get(at + 1) {
            Some('$' | '!') => at += 2,
            Some('{') => {
                let end = chars[at + 2..].iter().position(|c| *c == '}');
                match end {
                    Some(end) => {
                        let name: String = chars[at + 2..at + 2 + end].iter().collect();
                        if is_variable_name(&name) {
                            names.push(name);
                        }
                        at += end + 3;
                    }
                    None => at += 1,
                }
            }
            _ => {
                let name: String = chars[at + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                    .collect();
                if is_variable_name(&name) {
                    at += name.chars().count() + 1;
                    names.push(name);
                } else {
                    at += 1;
                }
            }
        }
    }
    names
}

fn is_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `provider`'s credential: stored in `auth.json`, a custom provider's
/// key, or a variable of Pi's table set in `env` (`keys`: `None` when the
/// table wasn't found, so an unset one tells nothing).
fn credential(
    files: &Files,
    provider: &str,
    env: &BTreeMap<String, String>,
    keys: Option<&KeyVariables>,
) -> Found {
    let mut unresolved = false;
    let stored = files.auth.as_ref().and_then(|auth| auth.get(provider));
    if let Some(stored) = stored {
        let found = match stored.get("type").and_then(Value::as_str) {
            Some("oauth") => {
                let has = |key: &str| {
                    stored
                        .get(key)
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                };
                if has("access") || has("refresh") {
                    Found::OAuth {
                        account: stored
                            .get("accountId")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned),
                        expires: stored.get("expires").and_then(Value::as_i64),
                    }
                } else {
                    Found::Missing
                }
            }
            Some("api_key") => match stored.get("key").and_then(Value::as_str) {
                Some(key) => {
                    let mut env = env.clone();
                    if let Some(Value::Object(own)) = stored.get("env") {
                        for (name, value) in own {
                            if let Some(value) = value.as_str() {
                                env.insert(name.clone(), value.to_owned());
                            }
                        }
                    }
                    config_value(key, &env)
                }
                None => Found::Missing,
            },
            // A credential type this Codeg doesn't know: Pi's to judge.
            Some(_) => Found::Unresolved,
            None => Found::Missing,
        };
        match found {
            Found::Missing => {}
            Found::Unresolved => unresolved = true,
            found => return found,
        }
    }
    if let Some(custom) = files.custom(provider) {
        match custom.get("apiKey").and_then(Value::as_str) {
            Some(key) => match config_value(key, env) {
                Found::Missing => {}
                Found::Unresolved => unresolved = true,
                found => return found,
            },
            // A local provider may need no key.
            None => unresolved = true,
        }
    }
    match keys {
        Some(keys) if keys.keyed(provider, env) => return Found::Key,
        Some(_) => {}
        None => unresolved = true,
    }
    if unresolved || AMBIENT_PROVIDERS.contains(&provider) {
        Found::Unresolved
    } else {
        Found::Missing
    }
}

/// Whether the agent dir `agent_dir` keeps a login or a key of `provider`'s; with
/// none named, whether any provider is set up in it. One that can't be read
/// counts as if it did.
pub(crate) fn keeps(agent_dir: &Path, provider: Option<&str>) -> bool {
    let Some(files) = Files::read(agent_dir) else {
        return true;
    };
    match provider {
        Some(id) => files.auth.is_some_and(|auth| auth.contains_key(id)),
        None => !files.providers().is_empty(),
    }
}

/// The opaque identity of `account` at `provider`.
fn identity(provider: &str, account: &str) -> AccountIdentity {
    let seed = format!("pi-account\u{0}{provider}\u{0}{account}");
    AccountIdentity(fsio::sha256_hex(seed.as_bytes()))
}

fn report(provider: &str, found: Found) -> Option<AuthReport> {
    match found {
        Found::Missing => None,
        Found::Unresolved => Some(AuthReport::default()),
        Found::Key => Some(signed_in()),
        Found::OAuth { account, expires } => Some(AuthReport {
            state: AuthState::SignedIn,
            account: account.map(|account| identity(provider, &account)),
            expires_at: expires.and_then(DateTime::<Utc>::from_timestamp_millis),
        }),
    }
}

fn signed_in() -> AuthReport {
    AuthReport {
        state: AuthState::SignedIn,
        account: None,
        expires_at: None,
    }
}

fn signed_out() -> AuthReport {
    AuthReport {
        state: AuthState::SignedOut,
        account: None,
        expires_at: None,
    }
}

/// Whether the agent dir `agent_dir` is signed in, with Pi running in
/// `env` and reading keys from the variables `keys` names (`None`: Pi's
/// table wasn't found). Reads files only.
pub fn probe_dir(
    agent_dir: &Path,
    env: &BTreeMap<String, String>,
    keys: Option<&KeyVariables>,
) -> AuthReport {
    let Some(files) = Files::read(agent_dir) else {
        return AuthReport::default();
    };
    if let Some(provider) = files.selected() {
        let found = credential(&files, provider, env, keys);
        return report(provider, found).unwrap_or_else(signed_out);
    }
    // None selected: any provider will do; a signed-in one wins over one
    // Codeg can't judge.
    let mut unresolved = false;
    for provider in files.providers() {
        match report(&provider, credential(&files, &provider, env, keys)) {
            Some(found) if found.state == AuthState::SignedIn => return found,
            Some(_) => unresolved = true,
            None => {}
        }
    }
    // Or a variable of a provider in Pi's table.
    match keys {
        Some(keys) if keys.any_keyed(env) => return signed_in(),
        Some(_) => {}
        None => unresolved = true,
    }
    if unresolved {
        AuthReport::default()
    } else {
        signed_out()
    }
}

/// Pi's [`AuthProbe`], reading the environment Codeg runs with from its
/// [`EnvSource`].
pub struct PiAuthProbe {
    env: Arc<dyn EnvSource>,
}

impl PiAuthProbe {
    pub fn new(env: Arc<dyn EnvSource>) -> Self {
        Self { env }
    }
}

/// Pi's auth probe over this process's environment, for readiness
/// (B-side registration).
pub fn auth_probe() -> Arc<dyn AuthProbe> {
    Arc::new(PiAuthProbe::new(Arc::new(ProcessEnv)))
}

#[async_trait]
impl AuthProbe for PiAuthProbe {
    async fn probe(&self, launch: &ResolvedLaunch) -> AuthReport {
        let Some(dir) = agent_dir(launch) else {
            return AuthReport::default();
        };
        let env = effective_env(launch, self.env.vars());
        let program = launch.program.clone();
        tokio::task::spawn_blocking(move || {
            let keys = KeyVariables::of_program(&program, &env);
            probe_dir(&dir, &env, keys.as_ref())
        })
        .await
        .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Sign-in (B8).
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    #[error("`{0}` is not a Pi provider name")]
    BadProvider(String),
    #[error("the catalog has no sign-in command for Pi")]
    NoLoginCommand,
    #[error("the Pi launch names no agent directory")]
    NoAgentDir,
    #[error("an API key can't be empty")]
    EmptyKey,
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} can't be read as Pi's credential store; left as it is", .path.display())]
    Unreadable { path: PathBuf },
}

/// A provider name Pi takes as one: not empty, not a flag, no whitespace.
fn check_provider(provider: &str) -> Result<(), LoginError> {
    let bad = provider.is_empty()
        || provider.starts_with('-')
        || provider.chars().any(|c| c.is_whitespace() || c.is_control());
    if bad {
        Err(LoginError::BadProvider(provider.to_owned()))
    } else {
        Ok(())
    }
}

// B8: the terminal sign-in spawns this in Codeg's PTY (`TerminalManager`,
// program + args + env, no shell text), then calls `classify_login_exit`.
/// `pi auth login <provider>` under `launch` (its program and environment;
/// `--no-browser` when the asking client is `remote`).
pub fn login_command(
    launch: &ResolvedLaunch,
    provider: &str,
    remote: bool,
) -> Result<LaunchSpec, LoginError> {
    check_provider(provider)?;
    let args = catalog::record(AgentType::Pi)
        .and_then(|record| record.login_args(Some(provider), remote))
        .ok_or(LoginError::NoLoginCommand)?;
    let mut env: Vec<(String, String)> = launch
        .env_remove
        .iter()
        .map(|name| (name.clone(), String::new()))
        .collect();
    env.extend(
        launch
            .env_set
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    Ok(LaunchSpec {
        program: launch.program.clone(),
        args,
        env,
        current_dir: None,
    })
}

/// How a `pi auth login` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginExit {
    /// Exit 0: probe again.
    Redetect,
    /// The user cancelled (Ctrl-C, Esc): no error to show.
    Cancelled,
    /// It failed: the exit code and the output's tail, credentials
    /// redacted.
    Failed {
        code: Option<i32>,
        message: String,
    },
}

/// The last lines of output a failure shows.
const TAIL_LINES: usize = 12;
const TAIL_CHARS: usize = 2000;

// B8: called with the PTY's exit code and its output.
/// Read a `pi auth login` exit: 0 is done (re-detect), 1 with
/// `Login cancelled.` is the user's cancel, anything else a failure.
pub fn classify_login_exit(code: Option<i32>, output: &str) -> LoginExit {
    let text = strip_ansi(output);
    if code == Some(0) {
        return LoginExit::Redetect;
    }
    let cancelled = text.lines().any(|line| line.trim() == "Login cancelled.");
    if code == Some(1) && cancelled {
        return LoginExit::Cancelled;
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let mut message = redact(&tail);
    if message.chars().count() > TAIL_CHARS {
        let skip = message.chars().count() - TAIL_CHARS;
        message = message.chars().skip(skip).collect();
    }
    LoginExit::Failed { code, message }
}

/// Terminal output without its escape sequences (CSI, OSC) and carriage
/// returns.
fn strip_ansi(text: &str) -> String {
    static ANSI: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ansi = ANSI.get_or_init(|| {
        regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-_]")
            .expect("a valid pattern")
    });
    ansi.replace_all(text, "").replace('\r', "")
}

/// `text` with what may be a credential replaced: OAuth query values, bearer
/// tokens, key-shaped strings, long token-like runs.
pub fn redact(text: &str) -> String {
    static PATTERNS: std::sync::OnceLock<Vec<(regex::Regex, &'static str)>> =
        std::sync::OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            (
                concat!(
                    r"(?i)([?&#](?:code|state|code_challenge|code_verifier|token|access_token",
                    r"|refresh_token|id_token|key|api_key|client_secret)=)[^&\s]+",
                ),
                "${1}[redacted]",
            ),
            (r"(?i)(bearer\s+)\S+", "${1}[redacted]"),
            (r"\b(?:sk|pk|rk|ghp|gho|ghu|xai|hf)[-_][A-Za-z0-9_\-]{8,}", "[redacted]"),
            (r"[A-Za-z0-9_\-\.+/=#]{32,}", "[redacted]"),
        ]
        .into_iter()
        .map(|(pattern, with)| (regex::Regex::new(pattern).expect("a valid pattern"), with))
        .collect()
    });
    let mut text = text.to_owned();
    for (pattern, with) in patterns {
        text = pattern.replace_all(&text, *with).into_owned();
    }
    text
}

/// A literal key as Pi reads it back: `$` and a leading `!` escaped
/// (`resolveConfigValue`), so it is never taken for a variable or a
/// command.
fn escape_key(key: &str) -> String {
    let escaped = key.replace('$', "$$");
    match escaped.strip_prefix('!') {
        Some(rest) => format!("$!{rest}"),
        None => escaped,
    }
}

// B8 (or the readiness page's key entry): Pi API-key sign-in.
/// Store `key` as `provider`'s API key in `agent_dir/auth.json` the way
/// `pi auth login --api-key` does: `{"type": "api_key", "key": …}` merged
/// over the file, every other provider kept, `JSON.stringify(…, null, 2)`,
/// Pi's lock taken, the file private when Codeg creates it. A file Pi
/// couldn't read either is never written over.
pub fn write_api_key(agent_dir: &Path, provider: &str, key: &str) -> Result<(), LoginError> {
    check_provider(provider)?;
    let key = key.trim();
    if key.is_empty() {
        return Err(LoginError::EmptyKey);
    }
    let path = agent_dir.join(AUTH_FILE);
    let io_error = |source| LoginError::Io {
        path: path.clone(),
        source,
    };
    fs::create_dir_all(agent_dir).map_err(io_error)?;
    // Pi locks the resolved file (`lockfile.lockSync(authPath)`).
    let lock = PathBuf::from(format!("{}.lock", fsio::resolve_symlinks(&path).display()));
    let _lock = DirLock::acquire(lock).map_err(io_error)?;
    let mut stored = match read_json(&path) {
        Some(None) => Map::new(),
        Some(Some(Value::Object(stored))) => stored,
        _ => return Err(LoginError::Unreadable { path: path.clone() }),
    };
    let mut entry = Map::new();
    entry.insert("type".to_owned(), Value::String("api_key".to_owned()));
    entry.insert("key".to_owned(), Value::String(escape_key(key)));
    stored.insert(provider.to_owned(), Value::Object(entry));
    let text = serde_json::to_string_pretty(&Value::Object(stored))
        .map_err(|error| io_error(io::Error::other(error.to_string())))?;
    fsio::write_atomic(&path, text.as_bytes()).map_err(io_error)
}

/// [`write_api_key`] into `launch`'s agent dir.
pub fn write_api_key_for(
    launch: &ResolvedLaunch,
    provider: &str,
    key: &str,
) -> Result<(), LoginError> {
    let dir = agent_dir(launch).ok_or(LoginError::NoAgentDir)?;
    write_api_key(&dir, provider, key)
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use serde_json::json;

    use super::*;
    use crate::drivers::pi::session::AGENT_DIR_VAR;

    fn agent_with(files: &[(&str, Value)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, value) in files {
            fs::write(dir.path().join(name), value.to_string()).unwrap();
        }
        dir
    }

    /// As the resolver makes one for a signed-in account: a variable set, an
    /// inherited key removed.
    fn launch(agent_dir: &Path) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Pi),
            program: PathBuf::from("pi"),
            args: Vec::new(),
            env_set: vars(&[("PI_SKIP_VERSION_CHECK", "1")]),
            env_remove: vec!["ANTHROPIC_API_KEY".to_owned()],
            home: BTreeMap::from([(AGENT_DIR_VAR.to_owned(), agent_dir.to_path_buf())]),
            credential_binding: CredentialBinding::new("pi:fixture"),
            provider_binding: None,
        }
    }

    fn no_env() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// Pi's table as pi-ai's `dist/env-api-keys.js` has it, cut down.
    const DIST_TABLE: &str = r#"
export const ANTHROPIC_AUTH_TOKEN_ENV = "ANTHROPIC_AUTH_TOKEN";
export const ANTHROPIC_OAUTH_TOKEN_ENV = "ANTHROPIC_OAUTH_TOKEN";
export const ANTHROPIC_API_KEY_ENV = "ANTHROPIC_API_KEY";
function hasVertexAdcCredentials(env) {
    const explicitCredentialsPath = env?.GOOGLE_APPLICATION_CREDENTIALS;
    return false;
}
function getApiKeyEnvVars(provider) {
    if (provider === "github-copilot") {
        return ["COPILOT_GITHUB_TOKEN"];
    }
    // ANTHROPIC_AUTH_TOKEN participates in env discovery/status, but
    // getEnvApiKey() skips it: it goes as Authorization: Bearer.
    if (provider === "anthropic") {
        return [ANTHROPIC_AUTH_TOKEN_ENV, ANTHROPIC_OAUTH_TOKEN_ENV, ANTHROPIC_API_KEY_ENV];
    }
    // Qwen Token Plan: the per-plan variable first, then the shared one.
    const envMap = {
        "qwen-token-plan": ["QWEN_TOKEN_PLAN_TEAM_API_KEY", "QWEN_TOKEN_PLAN_API_KEY"],
        openai: "OPENAI_API_KEY",
        "google-vertex": "GOOGLE_CLOUD_API_KEY",
        "vercel-ai-gateway": "AI_GATEWAY_API_KEY",
        "moonshotai-cn": "MOONSHOT_API_KEY",
    };
    const envVars = envMap[provider];
    return typeof envVars === "string" ? [envVars] : envVars;
}
export function findEnvKeys(provider, env) {
    const fixture = { notInTheTable: "NOPE_API_KEY" };
}
"#;

    /// The same table as Pi's bundle has it (a minified chunk).
    const BUNDLE_CHUNK: &str = concat!(
        r#"import{getProviderEnvValue}from"./chunk-7DDKXS2Q.js";"#,
        r#"var ANTHROPIC_AUTH_TOKEN_ENV="ANTHROPIC_AUTH_TOKEN","#,
        r#"ANTHROPIC_API_KEY_ENV="ANTHROPIC_API_KEY";"#,
        r#"function getApiKeyEnvVars(provider){"#,
        r#"if(provider==="github-copilot")return["COPILOT_GITHUB_TOKEN"];"#,
        r#"if(provider==="anthropic")return[ANTHROPIC_AUTH_TOKEN_ENV,ANTHROPIC_API_KEY_ENV];"#,
        r#"let envVars={"qwen-token-plan":["QWEN_TOKEN_PLAN_TEAM_API_KEY","#,
        r#""QWEN_TOKEN_PLAN_API_KEY"],openai:"OPENAI_API_KEY","#,
        r#""vercel-ai-gateway":"AI_GATEWAY_API_KEY"}[provider];"#,
        r#"return typeof envVars=="string"?[envVars]:envVars}"#,
        r#"function findEnvKeys(provider,env){let other={x:"NOPE_API_KEY"}}"#,
    );

    fn table() -> KeyVariables {
        KeyVariables::parse(DIST_TABLE).expect("the fixture's table")
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// An npm install under `root` with pi-ai hoisted: its `.bin` shim.
    fn npm_install(root: &Path) -> PathBuf {
        let modules = root.join("node_modules");
        write(
            &modules.join("@earendil-works/pi-ai/dist/env-api-keys.js"),
            DIST_TABLE,
        );
        let shim = modules.join(".bin").join("pi");
        write(&shim, "#!/bin/sh\n");
        shim
    }

    struct FakeEnv(BTreeMap<String, String>);

    impl EnvSource for FakeEnv {
        fn vars(&self) -> BTreeMap<String, String> {
            self.0.clone()
        }
    }

    fn probe_with(inherited: &[(&str, &str)]) -> PiAuthProbe {
        PiAuthProbe::new(Arc::new(FakeEnv(vars(inherited))))
    }

    #[test]
    fn pi_s_key_table_is_read_from_its_dist_and_its_bundle() {
        let dist = table();
        let expected = |provider: &str, names: &[&str]| {
            assert_eq!(dist.of(provider), names, "{provider}");
        };
        expected("github-copilot", &["COPILOT_GITHUB_TOKEN"]);
        expected(
            "anthropic",
            &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
        );
        expected(
            "qwen-token-plan",
            &["QWEN_TOKEN_PLAN_TEAM_API_KEY", "QWEN_TOKEN_PLAN_API_KEY"],
        );
        expected("openai", &["OPENAI_API_KEY"]);
        expected("google-vertex", &["GOOGLE_CLOUD_API_KEY"]);
        expected("vercel-ai-gateway", &["AI_GATEWAY_API_KEY"]);
        expected("moonshotai-cn", &["MOONSHOT_API_KEY"]);
        // Nothing past the function, nothing it doesn't name.
        assert_eq!(dist.0.len(), 7, "{dist:?}");
        assert!(dist.of("notInTheTable").is_empty());

        let bundle = KeyVariables::parse(BUNDLE_CHUNK).expect("the chunk's table");
        assert_eq!(
            bundle.of("anthropic"),
            ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
        );
        assert_eq!(bundle.of("openai"), ["OPENAI_API_KEY"]);
        assert_eq!(bundle.of("vercel-ai-gateway"), ["AI_GATEWAY_API_KEY"]);
        assert_eq!(bundle.0.len(), 5, "{bundle:?}");
        assert!(bundle.of("x").is_empty());

        assert_eq!(KeyVariables::parse("export const OTHER = 1;"), None);
    }

    #[test]
    fn the_key_table_is_found_with_the_pi_the_launch_runs() {
        // Pi's bundle, the program its `cli.js`.
        let bundled = tempfile::tempdir().unwrap();
        let package = bundled
            .path()
            .join("node_modules/@earendil-works/pi-coding-agent");
        let cli = package.join("dist/bundle/cli.js");
        write(&cli, "#!/usr/bin/env node\n");
        write(&package.join("dist/bundle/chunks/chunk-AAAA.js"), "export{};");
        write(&package.join("dist/bundle/chunks/chunk-BBBB.js"), BUNDLE_CHUNK);
        let found = KeyVariables::of_program(&cli, &no_env());
        assert_eq!(found, KeyVariables::parse(BUNDLE_CHUNK));

        // pi-ai hoisted next to Pi, the program the `.bin` shim.
        let hoisted = tempfile::tempdir().unwrap();
        let shim = npm_install(hoisted.path());
        assert_eq!(KeyVariables::of_program(&shim, &no_env()), Some(table()));
        // A bare name, looked up on the launch's PATH.
        let path = shim.parent().unwrap().to_string_lossy().into_owned();
        let env = vars(&[("PATH", path.as_str())]);
        assert_eq!(KeyVariables::of_program(Path::new("pi"), &env), Some(table()));
        assert_eq!(KeyVariables::of_program(Path::new("pi"), &no_env()), None);

        // A standalone binary has no table to read.
        let standalone = tempfile::tempdir().unwrap();
        let binary = standalone.path().join("pi").join("pi");
        write(&binary, "binary");
        write(&standalone.path().join("pi/docs/providers.md"), "# Providers\n");
        assert_eq!(KeyVariables::of_program(&binary, &no_env()), None);
    }

    #[test]
    fn pi_s_environment_is_the_launch_s_over_codeg_s() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = launch(dir.path());
        launch.env_set.insert("CLEARED".to_owned(), String::new());
        launch.env_set.insert("READDED".to_owned(), "launch".to_owned());
        launch.env_remove.push("READDED".to_owned());
        let inherited = vars(&[
            ("ANTHROPIC_API_KEY", "inherited"),
            ("CLEARED", "inherited"),
            ("PATH", "/fixture/bin"),
            ("READDED", "inherited"),
        ]);
        assert_eq!(
            effective_env(&launch, inherited),
            vars(&[
                ("PATH", "/fixture/bin"),
                ("PI_SKIP_VERSION_CHECK", "1"),
                ("READDED", "launch"),
            ])
        );
    }

    #[test]
    fn the_selected_provider_s_stored_key_is_signed_in() {
        let dir = agent_with(&[
            ("settings.json", json!({"defaultProvider": "gs", "defaultModel": "m"})),
            ("auth.json", json!({"gs": {"type": "api_key", "key": "fixture-key"}})),
        ]);
        // Without Pi's table too: the files say it.
        for keys in [None, Some(&table())] {
            let report = probe_dir(dir.path(), &no_env(), keys);
            assert_eq!(report.state, AuthState::SignedIn);
            assert_eq!(report.account, None);
        }
    }

    #[test]
    fn a_selected_provider_without_a_credential_is_signed_out() {
        let dir = agent_with(&[
            ("settings.json", json!({"defaultProvider": "anthropic"})),
            ("auth.json", json!({"gs": {"type": "api_key", "key": "fixture-key"}})),
        ]);
        let keys = table();
        assert_eq!(
            probe_dir(dir.path(), &no_env(), Some(&keys)).state,
            AuthState::SignedOut
        );
        // A variable of Pi's table is a credential.
        let env = vars(&[("ANTHROPIC_OAUTH_TOKEN", "fixture")]);
        assert_eq!(probe_dir(dir.path(), &env, Some(&keys)).state, AuthState::SignedIn);
        // An empty one isn't.
        let empty = vars(&[("ANTHROPIC_API_KEY", "")]);
        assert_eq!(
            probe_dir(dir.path(), &empty, Some(&keys)).state,
            AuthState::SignedOut
        );
        // Without Pi's table, no variable can be ruled out.
        assert_eq!(probe_dir(dir.path(), &no_env(), None).state, AuthState::Unknown);
    }

    #[test]
    fn with_no_provider_selected_any_credential_will_do() {
        let keys = table();
        let empty = agent_with(&[("auth.json", json!({}))]);
        assert_eq!(
            probe_dir(empty.path(), &no_env(), Some(&keys)).state,
            AuthState::SignedOut
        );
        let nothing = tempfile::tempdir().unwrap();
        assert_eq!(
            probe_dir(nothing.path(), &no_env(), Some(&keys)).state,
            AuthState::SignedOut
        );
        assert_eq!(probe_dir(nothing.path(), &no_env(), None).state, AuthState::Unknown);
        // Any provider's variable.
        let env = vars(&[("AI_GATEWAY_API_KEY", "fixture")]);
        assert_eq!(
            probe_dir(nothing.path(), &env, Some(&keys)).state,
            AuthState::SignedIn
        );
        // Or a stored key.
        let one = agent_with(&[(
            "auth.json",
            json!({"openai": {"type": "api_key", "key": "fixture-key"}}),
        )]);
        assert_eq!(probe_dir(one.path(), &no_env(), None).state, AuthState::SignedIn);
    }

    #[test]
    fn an_oauth_login_names_its_account_hashed_and_its_expiry() {
        let dir = agent_with(&[
            ("settings.json", json!({"defaultProvider": "openai-codex"})),
            (
                "auth.json",
                json!({"openai-codex": {
                    "type": "oauth",
                    "access": "fixture-access",
                    "refresh": "fixture-refresh",
                    "expires": 1_800_000_000_000_i64,
                    "accountId": "acct-fixture",
                }}),
            ),
        ]);
        let report = probe_dir(dir.path(), &no_env(), None);
        assert_eq!(report.state, AuthState::SignedIn);
        let account = report.account.expect("an account").0;
        assert_eq!(account.len(), 64);
        assert!(!account.contains("acct-fixture"));
        assert_eq!(account, identity("openai-codex", "acct-fixture").0);
        assert_eq!(
            report.expires_at,
            DateTime::<Utc>::from_timestamp_millis(1_800_000_000_000)
        );
    }

    #[test]
    fn a_stored_key_resolves_from_pi_s_environment() {
        let keys = table();
        let selected = |key: &str| {
            agent_with(&[
                ("settings.json", json!({"defaultProvider": "gs"})),
                ("auth.json", json!({"gs": {"type": "api_key", "key": key}})),
            ])
        };
        // A variable Pi's environment sets.
        let dir = selected("${GS_KEY}");
        let env = vars(&[("GS_KEY", "fixture")]);
        assert_eq!(probe_dir(dir.path(), &env, Some(&keys)).state, AuthState::SignedIn);
        // One it doesn't: Pi gets no key either.
        let dir = selected("$FIXTURE_UNSET_KEY");
        assert_eq!(
            probe_dir(dir.path(), &no_env(), Some(&keys)).state,
            AuthState::SignedOut
        );
        // A custom provider's key from models.json.
        let custom = agent_with(&[
            ("settings.json", json!({"defaultProvider": "gs"})),
            (
                "models.json",
                json!({"providers": {"gs": {"baseUrl": "https://gateway.invalid", "apiKey": "k"}}}),
            ),
        ]);
        assert_eq!(
            probe_dir(custom.path(), &no_env(), Some(&keys)).state,
            AuthState::SignedIn
        );
    }

    #[test]
    fn an_entry_pi_would_reject_makes_the_store_unknown() {
        let keys = table();
        let selected = json!({"type": "api_key", "key": "fixture-key"});
        for bad in [
            json!({"type": "oauth", "access": "a"}),
            json!({"type": "oauth", "access": "a", "refresh": "r"}),
            json!({"type": "oauth", "access": "a", "refresh": "r", "expires": "soon"}),
            json!({"type": "oauth", "access": 1, "refresh": "r", "expires": 1}),
            json!({"type": "api_key", "key": "k", "env": {"A": 1}}),
            json!({"type": "api_key", "key": "k", "env": ["A"]}),
            json!({"type": "api_key", "key": 7}),
            json!({"type": "token", "value": "t"}),
            json!("a string"),
        ] {
            let dir = agent_with(&[
                ("settings.json", json!({"defaultProvider": "gs"})),
                ("auth.json", json!({"gs": selected.clone(), "other": bad.clone()})),
            ]);
            let state = probe_dir(dir.path(), &no_env(), Some(&keys)).state;
            assert_eq!(state, AuthState::Unknown, "{bad}");
        }
        // Entries Pi takes, the optional fields left out, read as before.
        let valid = agent_with(&[
            ("settings.json", json!({"defaultProvider": "gs"})),
            (
                "auth.json",
                json!({
                    "gs": {"type": "api_key", "key": "$GS_KEY", "env": {"GS_KEY": "fixture"}},
                    "codex": {"type": "oauth", "access": "a", "refresh": "r", "expires": 1},
                    "keyless": {"type": "api_key"},
                }),
            ),
        ]);
        let state = probe_dir(valid.path(), &no_env(), Some(&keys)).state;
        assert_eq!(state, AuthState::SignedIn);
        // A models.json whose shape Codeg can't read.
        for models in [
            json!([]),
            json!({"providers": []}),
            json!({"providers": {"gs": "x"}}),
            json!({"providers": {"gs": {"apiKey": 1}}}),
        ] {
            let dir = agent_with(&[
                ("settings.json", json!({"defaultProvider": "gs"})),
                ("auth.json", json!({"gs": selected.clone()})),
                ("models.json", models.clone()),
            ]);
            let state = probe_dir(dir.path(), &no_env(), Some(&keys)).state;
            assert_eq!(state, AuthState::Unknown, "{models}");
        }
    }

    #[test]
    fn what_codeg_can_t_judge_is_unknown_never_signed_out() {
        let keys = table();
        // A file that doesn't parse.
        let broken = tempfile::tempdir().unwrap();
        fs::write(broken.path().join("auth.json"), "{not json").unwrap();
        assert_eq!(
            probe_dir(broken.path(), &no_env(), Some(&keys)).state,
            AuthState::Unknown
        );
        let models = tempfile::tempdir().unwrap();
        fs::write(models.path().join("models.json"), "[oops").unwrap();
        assert_eq!(
            probe_dir(models.path(), &no_env(), Some(&keys)).state,
            AuthState::Unknown
        );
        // A key only a command gives.
        let command = agent_with(&[
            ("settings.json", json!({"defaultProvider": "gs"})),
            ("auth.json", json!({"gs": {"type": "api_key", "key": "!op read secret"}})),
        ]);
        assert_eq!(
            probe_dir(command.path(), &no_env(), Some(&keys)).state,
            AuthState::Unknown
        );
        // A local custom provider, which may need no key.
        let local = agent_with(&[
            ("settings.json", json!({"defaultProvider": "local"})),
            (
                "models.json",
                json!({"providers": {"local": {"baseUrl": "http://127.0.0.1:1"}}}),
            ),
        ]);
        assert_eq!(
            probe_dir(local.path(), &no_env(), Some(&keys)).state,
            AuthState::Unknown
        );
        // A cloud SDK's credential chain.
        for provider in AMBIENT_PROVIDERS {
            let dir = agent_with(&[("settings.json", json!({"defaultProvider": provider}))]);
            assert_eq!(
                probe_dir(dir.path(), &no_env(), Some(&keys)).state,
                AuthState::Unknown,
                "{provider}"
            );
        }
    }

    #[tokio::test]
    async fn the_probe_reads_the_launch_s_files_and_environment_and_spawns_nothing() {
        let root = tempfile::tempdir().unwrap();
        let shim = npm_install(root.path());
        let agent = agent_with(&[("settings.json", json!({"defaultProvider": "openai"}))]);
        let mut with_table = launch(agent.path());
        with_table.program = shim;
        // The variable inherited.
        let report = probe_with(&[("OPENAI_API_KEY", "fixture")])
            .probe(&with_table)
            .await;
        assert_eq!(report.state, AuthState::SignedIn);
        // None anywhere.
        let report = probe_with(&[("PATH", "/fixture/bin")]).probe(&with_table).await;
        assert_eq!(report.state, AuthState::SignedOut);
        // Inherited, but the launch removes it.
        let mut removed = with_table.clone();
        removed.env_remove.push("OPENAI_API_KEY".to_owned());
        let report = probe_with(&[("OPENAI_API_KEY", "fixture")])
            .probe(&removed)
            .await;
        assert_eq!(report.state, AuthState::SignedOut);
        // Set by the launch.
        let mut set = with_table.clone();
        set.env_set
            .insert("OPENAI_API_KEY".to_owned(), "fixture".to_owned());
        assert_eq!(probe_with(&[]).probe(&set).await.state, AuthState::SignedIn);

        // A Pi whose table can't be found (the program doesn't exist: a
        // probe that ran it would fail): unknown, unless the files say.
        let without = launch(agent.path());
        let report = probe_with(&[("OPENAI_API_KEY", "fixture")])
            .probe(&without)
            .await;
        assert_eq!(report.state, AuthState::Unknown);
        let stored = agent_with(&[(
            "auth.json",
            json!({"gs": {"type": "api_key", "key": "fixture-key"}}),
        )]);
        let report = probe_with(&[]).probe(&launch(stored.path())).await;
        assert_eq!(report.state, AuthState::SignedIn);
        // No agent dir.
        let mut unset = launch(stored.path());
        unset.home.clear();
        assert_eq!(probe_with(&[]).probe(&unset).await.state, AuthState::Unknown);
    }

    #[test]
    fn the_login_command_runs_under_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let launch = launch(dir.path());
        let local = login_command(&launch, "anthropic", false).unwrap();
        assert_eq!(local.program, launch.program);
        assert_eq!(local.args, ["auth", "login", "anthropic"]);
        assert_eq!(
            local.env,
            [
                ("ANTHROPIC_API_KEY".to_owned(), String::new()),
                ("PI_SKIP_VERSION_CHECK".to_owned(), "1".to_owned()),
            ]
        );
        let remote = login_command(&launch, "anthropic", true).unwrap();
        assert_eq!(remote.args, ["auth", "login", "anthropic", "--no-browser"]);
        for bad in ["", "--api-key", "two words"] {
            assert!(login_command(&launch, bad, false).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_login_exit_is_classified() {
        assert_eq!(classify_login_exit(Some(0), "Logged in."), LoginExit::Redetect);
        let cancelled = "\u{1b}[1G\u{1b}[0JPaste the code: \u{1b}[65G\r\n\r\nLogin cancelled.\r\n";
        assert_eq!(classify_login_exit(Some(1), cancelled), LoginExit::Cancelled);
        let failed = concat!(
            "Open this URL to sign in:\n",
            "  https://claude.ai/oauth/authorize?code=true&state=s3cr3tstate",
            "&code_challenge=abc123\n",
            "Failed to log in to Anthropic: invalid code sk-ant-0123456789abcdef",
        );
        match classify_login_exit(Some(1), failed) {
            LoginExit::Failed { code, message } => {
                assert_eq!(code, Some(1));
                assert!(message.contains("Failed to log in to Anthropic"), "{message}");
                assert!(!message.contains("s3cr3tstate"), "{message}");
                assert!(!message.contains("abc123"), "{message}");
                assert!(!message.contains("0123456789abcdef"), "{message}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        // Killed (no code), or cancelled with another code: a failure.
        assert!(matches!(
            classify_login_exit(None, "Login cancelled."),
            LoginExit::Failed { code: None, .. }
        ));
        assert!(matches!(
            classify_login_exit(Some(2), "Usage: pi auth login <provider>"),
            LoginExit::Failed { .. }
        ));
    }

    #[test]
    fn an_api_key_is_written_in_pi_s_format_and_keeps_other_providers() {
        let dir = agent_with(&[(
            "auth.json",
            json!({"openai-codex": {"type": "oauth", "access": "a", "refresh": "r", "expires": 1}}),
        )]);
        write_api_key(dir.path(), "anthropic", "  sk-fixture  ").unwrap();
        let text = fs::read_to_string(dir.path().join(AUTH_FILE)).unwrap();
        let stored: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(stored["anthropic"], json!({"type": "api_key", "key": "sk-fixture"}));
        assert_eq!(stored["openai-codex"]["type"], "oauth");
        assert!(text.starts_with("{\n  \""), "two-space JSON: {text}");
        assert!(!text.ends_with('\n'), "Pi writes no trailing newline");
        assert!(!dir.path().join("auth.json.lock").exists());
        // Read back by Pi as the literal key it is.
        write_api_key(dir.path(), "gs", "!$weird").unwrap();
        let stored: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join(AUTH_FILE)).unwrap()).unwrap();
        assert_eq!(stored["gs"]["key"], "$!$$weird");
        assert_eq!(referenced_variables("$!$$weird"), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_auth_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        write_api_key(dir.path(), "anthropic", "sk-fixture").unwrap();
        let mode = fs::metadata(dir.path().join(AUTH_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }

    #[test]
    fn an_unreadable_auth_file_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(AUTH_FILE), "{broken").unwrap();
        let error = write_api_key(dir.path(), "anthropic", "sk-fixture").unwrap_err();
        assert!(matches!(error, LoginError::Unreadable { .. }), "{error}");
        assert_eq!(fs::read_to_string(dir.path().join(AUTH_FILE)).unwrap(), "{broken");
        assert!(matches!(
            write_api_key(dir.path(), "anthropic", "   "),
            Err(LoginError::EmptyKey)
        ));
    }
}
