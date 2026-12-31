//! What the CLIs that keep their login in a place of their own say, by that
//! place. Only what is certain counts: a login or a key that is there, or
//! nothing where the CLI itself goes by that place alone. All else is left open
//! and stops nobody: [`Uses::Unknown`], and [`Uses::Elsewhere`] where a key of
//! the vendor's in the login shell is what it would run on.
//!
//! Nothing is decrypted, refreshed or written, and no keyring is asked.
//!
//! | | version | the login | a key |
//! |---|---|---|---|
//! | Cline | 3.0.77 | `providers.json`, of the provider used last | there, too |
//! | Command Code | 1.100.3 | `~/.commandcode/auth.json` | the environment |
//! | Hermes | 1.1.2 | `auth.json` | there, `config.yaml`, `.env` |
//! | Kiro | 3.14.0 | `auth_kv` of its database | the environment |
//! | MiniMax Code | 0.9.4 | two files for each region | `config.yaml` |
//! | OpenClaw | 2026.9.8 | the profiles in its databases | the same |
//! | OpenCode | 2.7.0 | `auth.json`, its database | the same |
//! | Trae | 0.209.1 | `cli/auth.json` | the environment |
//! | ZCode | 0.18.4 | `v2/credentials.json` | the files beside it |

use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::*;

/// How long a database that is being written to is waited for.
const BUSY: Duration = Duration::from_millis(100);

/// Where `kind` keeps its login when its record's files don't tell.
#[derive(Default)]
pub(super) struct Place {
    /// Files that hold little else: another text is another login.
    pub files: Vec<PathBuf>,
    /// Databases with everything the CLI keeps: of these only [`rows`] count.
    pub databases: Vec<PathBuf>,
}

impl Place {
    pub(super) fn is_known(&self) -> bool {
        !self.files.is_empty() || !self.databases.is_empty()
    }

    /// What changes when a login is written. A database is written to beside
    /// itself first.
    pub(super) fn watched(self) -> Vec<PathBuf> {
        let mut watched = self.files;
        for database in self.databases {
            watched.push(beside(&database, "-wal"));
            watched.push(database);
        }
        watched
    }
}

fn beside(file: &Path, end: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(end);
    name.into()
}

pub(super) fn place(kind: AgentType, env: &EffectiveEnv) -> Place {
    let files = |files: Vec<PathBuf>| Place {
        files,
        ..Place::default()
    };
    let databases = |databases: Vec<PathBuf>| Place {
        databases,
        ..Place::default()
    };
    match kind {
        AgentType::CodeBuddy => files(code_buddy_file(env.overrides()).into_iter().collect()),
        AgentType::CommandCode => files(command_code_file(env).into_iter().collect()),
        AgentType::Kiro => databases(kiro_database(env).into_iter().collect()),
        AgentType::MiniMaxCode => files(
            minimax_files(env)
                .into_iter()
                .flat_map(|file| [file.with_file_name("auth-state.json"), file])
                .collect(),
        ),
        AgentType::OpenClaw => databases(open_claw_databases(env)),
        AgentType::OpenCode => match opencode::OpenCodeLocation::from_env(env) {
            Some(place) => Place {
                files: vec![place.auth_file()],
                databases: place.database.into_iter().collect(),
            },
            None => Place::default(),
        },
        AgentType::Trae => files(
            trae_folder(env)
                .map(|dir| dir.join("auth.json"))
                .into_iter()
                .collect(),
        ),
        AgentType::ZCode => files(zcode_files(env)),
        _ => Place::default(),
    }
}

/// The logins and keys in the databases of [`place`], as they are stored.
pub(super) fn rows(kind: AgentType, env: &EffectiveEnv) -> Vec<String> {
    match kind {
        AgentType::Kiro => kiro_database(env)
            .and_then(|database| kiro_tokens(&database))
            .unwrap_or_default(),
        AgentType::OpenClaw => open_claw_databases(env)
            .iter()
            .flat_map(|database| open_claw_stores(database))
            .collect(),
        AgentType::OpenCode => opencode::OpenCodeLocation::from_env(env)
            .map(|place| opencode::credential_rows(&place))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Whether nothing of a login is where `kind` keeps it, though its CLI may go by
/// something else as well: there is room for one. The files its record lists
/// have been looked at by then.
pub(super) fn has_room(kind: AgentType, env: &EffectiveEnv) -> bool {
    match kind {
        AgentType::Cline | AgentType::Hermes => !sign_in_files(kind, env.overrides()).is_empty(),
        AgentType::Kiro => {
            kiro_database(env).is_some_and(|database| matches!(database.try_exists(), Ok(false)))
        }
        _ => false,
    }
}

fn users_home(env: &EffectiveEnv) -> Option<PathBuf> {
    child_home_dir(env.overrides())
}

/// `None` when it can't be opened, or isn't there.
fn open(database: &Path) -> Option<Connection> {
    if !database.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(database, flags).ok()?;
    conn.busy_timeout(BUSY).ok()?;
    Some(conn)
}

fn json_in(file: &Path) -> std::io::Result<Option<Value>> {
    Ok(optional_text(file)?.map(|raw| serde_json::from_str(&raw).unwrap_or(Value::Null)))
}

fn login(provider: Option<String>, account: Option<String>) -> Look {
    Uses::Login { provider, account }.into()
}

// ---------------------------------------------------------------------------
// Cline
// ---------------------------------------------------------------------------

/// The provider that was used last, which the next session begins with.
pub(super) fn cline(env: &EffectiveEnv) -> Look {
    let file = var(env, "CLINE_PROVIDER_SETTINGS_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            let home = agent_home_dir(AgentType::Cline, env.overrides())?;
            Some(home.join("settings").join("providers.json"))
        });
    let Some(file) = file else {
        return Look::unknown();
    };
    let stored = match json_in(&file) {
        Ok(Some(stored)) => stored,
        Ok(None) => return Look::unknown(),
        Err(_) => return Look::unknown(),
    };
    let Some(provider) = json_text(&stored, "/lastUsedProvider") else {
        return Look::unknown();
    };
    let settings = &stored["providers"][provider.as_str()]["settings"];
    if json_text(settings, "/auth/accessToken").is_some() {
        return login(Some(provider), None);
    }
    let Some(key) = json_text(settings, "/apiKey") else {
        return Look::unknown();
    };
    let base_url = json_text(settings, "/baseUrl");
    Uses::Endpoint(Endpoint {
        provider: Some(provider),
        protocol: None,
        host: base_url.as_deref().and_then(host_of),
        base_url,
        key: Some(key),
        login: None,
        found_in: in_file(&file),
    })
    .into()
}

// ---------------------------------------------------------------------------
// Command Code
// ---------------------------------------------------------------------------

fn command_code_file(env: &EffectiveEnv) -> Option<PathBuf> {
    Some(users_home(env)?.join(".commandcode").join("auth.json"))
}

/// It opens no session without one of the two, whatever its model is.
pub(super) fn command_code(env: &EffectiveEnv) -> Look {
    let mut look = vendors_key(AgentType::CommandCode, env);
    let Some(file) = command_code_file(env) else {
        return look;
    };
    let kept = LoginFile::read(&file, |raw| {
        let stored: Value = serde_json::from_str(raw).ok()?;
        if !stored.is_object() {
            return None;
        }
        // Keys of other providers may be there alone.
        json_text(&stored, "/apiKey").map(|_| json_text(&stored, "/userName"))
    });
    if matches!(look.uses, Uses::Endpoint(_)) {
        look.login_beside = kept.beside();
        return look;
    }
    match kept {
        LoginFile::Login(account) => login(None, account),
        LoginFile::Nothing => Look::nothing(),
        LoginFile::Unreadable => match json_in(&file) {
            Ok(Some(Value::Object(_))) => Look::nothing(),
            _ => Look::unknown(),
        },
    }
}

// ---------------------------------------------------------------------------
// Hermes
// ---------------------------------------------------------------------------

/// The provider its config names, or else the one it is signed in to: it runs
/// when there is something to pay that one with.
pub(super) fn hermes(env: &EffectiveEnv) -> Look {
    let Some(home) = agent_home_dir(AgentType::Hermes, env.overrides()) else {
        return Look::unknown();
    };
    // Another profile's files are in a folder of their own.
    let profile = text_of(&home.join("active_profile")).and_then(|name| filled(&name));
    if profile.is_some_and(|name| name != "default") {
        return Look::unknown();
    }
    let config = match optional_text(&home.join("config.yaml")) {
        Ok(raw) => raw.unwrap_or_default(),
        Err(_) => return Look::unknown(),
    };
    let Ok(config) = serde_yaml::from_str::<serde_yaml::Value>(&config) else {
        return Look::unknown();
    };
    let Ok(stored) = json_in(&home.join("auth.json")) else {
        return Look::unknown();
    };
    let stored = stored.unwrap_or_default();
    let holds = |provider: &str| {
        let pool = stored["credential_pool"][provider].as_array();
        let state = stored["providers"][provider].as_object();
        pool.is_some_and(|pool| !pool.is_empty()) || state.is_some_and(|state| !state.is_empty())
    };

    let model = config.get("model");
    let named = yaml_text(model.and_then(|model| model.get("provider")))
        .map(|provider| provider.to_lowercase())
        .filter(|provider| provider != "auto");
    let is_paid = match &named {
        Some(provider) => {
            let own = provider
                .strip_prefix("custom:")
                .and_then(|name| yaml_text(config.get("providers")?.get(name)?.get("api_key")));
            let inline = yaml_text(model.and_then(|model| model.get("api_key")));
            holds(provider)
                || own.or(inline).is_some()
                || has_key_line(&home.join(".env"), provider)
        }
        None => {
            holds("openrouter")
                || json_text(&stored, "/active_provider").is_some_and(|provider| holds(&provider))
        }
    };
    match (is_paid, named) {
        (true, _) => Uses::Several.into(),
        // A cloud's own sign-in, a server that takes none.
        (false, Some(_)) => Look::unknown(),
        (false, None) => Look::unknown(),
    }
}

/// Whether `file` sets a key of `provider`'s: its variables begin with its name.
fn has_key_line(file: &Path, provider: &str) -> bool {
    let name = provider.split(['-', ':', '_']).next().unwrap_or_default();
    let start = format!("{}_", name.to_uppercase());
    let lines = text_of(file).unwrap_or_default();
    name != "custom"
        && lines.lines().any(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            line.split_once('=').is_some_and(|(name, value)| {
                let (name, value) = (name.trim(), value.trim().trim_matches(['"', '\'']));
                let is_key = name.ends_with("_API_KEY") || name.ends_with("_TOKEN");
                name.starts_with(&start) && is_key && !value.trim().is_empty()
            })
        })
}

// ---------------------------------------------------------------------------
// Kiro
// ---------------------------------------------------------------------------

/// A personal account's token and a company's.
const KIRO_TOKENS: [&str; 3] = [
    "kirocli:social:token",
    "kirocli:odic:token",
    "kirocli:external-idp:token",
];

/// One for the computer, whatever `KIRO_HOME` says, unless it is given another.
fn kiro_database(env: &EffectiveEnv) -> Option<PathBuf> {
    if let Some(moved) = var(env, "KIRO_TEST_DB_PATH") {
        return Some(moved.into());
    }
    let home = users_home(env)?;
    let folder = if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("kiro-cli")
    } else if cfg!(windows) {
        let local = var(env, "LOCALAPPDATA").map(PathBuf::from);
        local
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join("Kiro-Cli")
    } else {
        let data = var(env, "XDG_DATA_HOME").map(PathBuf::from);
        data.unwrap_or_else(|| home.join(".local").join("share"))
            .join("kiro-cli")
    };
    Some(folder.join("data.sqlite3"))
}

/// `None` when the database doesn't say.
fn kiro_tokens(database: &Path) -> Option<Vec<String>> {
    let conn = open(database)?;
    let mut stored = conn
        .prepare("SELECT value FROM auth_kv WHERE key = ?1")
        .ok()?;
    let mut tokens = Vec::new();
    for key in KIRO_TOKENS {
        let value: Option<Option<String>> =
            stored.query_row([key], |row| row.get(0)).optional().ok()?;
        tokens.extend(value.flatten().and_then(|value| filled(&value)));
    }
    Some(tokens)
}

pub(super) fn kiro(env: &EffectiveEnv) -> Look {
    let mut look = vendors_key(AgentType::Kiro, env);
    let database = kiro_database(env);
    let tokens = database.as_deref().and_then(kiro_tokens);
    let is_signed_in = tokens.as_ref().map(|tokens| !tokens.is_empty());
    if matches!(look.uses, Uses::Endpoint(_)) {
        look.login_beside = (is_signed_in == Some(true)).then_some(None);
        return look;
    }
    match is_signed_in {
        Some(true) => login(None, None),
        Some(false) => Look::nothing(),
        None if has_room(AgentType::Kiro, env) => Uses::Elsewhere.into(),
        None => Look::unknown(),
    }
}

// ---------------------------------------------------------------------------
// MiniMax Code
// ---------------------------------------------------------------------------

fn minimax_folder(env: &EffectiveEnv) -> Option<PathBuf> {
    let given = var(env, "MINIMAX_DATA_DIR").or_else(|| var(env, "MAVIS_DATA_DIR"));
    if let Some(given) = given {
        return Some(given.into());
    }
    let home = users_home(env)?;
    // The name it had before.
    let (folder, before) = (home.join(".minimax"), home.join(".mavis"));
    Some(if !folder.exists() && before.exists() {
        before
    } else {
        folder
    })
}

/// What an older version kept its login in, and this one, for each region.
fn minimax_files(env: &EffectiveEnv) -> Vec<PathBuf> {
    let Some(folder) = minimax_folder(env) else {
        return Vec::new();
    };
    let of = |region: &str| {
        let older = folder.join("cli-auth").join("prod").join(region);
        let kept = folder
            .join("auth")
            .join("prod")
            .join(region)
            .join("mcode-public");
        [
            older.join("local-runtime.auth.json"),
            kept.join("auth.json"),
        ]
    };
    ["cn", "en"].into_iter().flat_map(of).collect()
}

fn is_minimax_login(file: &Path) -> bool {
    let read = |file: &Path| json_in(file).ok().flatten().unwrap_or_default();
    let stored = read(file);
    if json_text(&stored, "/auth/accessToken").is_some() {
        return true;
    }
    let Some(records) = stored["records"].as_object() else {
        return false;
    };
    let is_there = records
        .values()
        .any(|record| json_text(record, "/accessToken").is_some());
    let state = json_text(&read(&file.with_file_name("auth-state.json")), "/status");
    let is_over = ["anonymous", "expired", "logging_out", "logout_pending"];
    is_there && !state.is_some_and(|state| is_over.contains(&state.as_str()))
}

pub(super) fn minimax_code(env: &EffectiveEnv) -> Look {
    let Some(folder) = minimax_folder(env) else {
        return Look::unknown();
    };
    let is_signed_in = minimax_files(env).iter().any(|file| is_minimax_login(file));
    let config_file = folder.join("config.yaml");
    let config = text_of(&config_file)
        .and_then(|raw| serde_yaml::from_str::<serde_yaml::Value>(&raw).ok())
        .unwrap_or_default();
    let given = |name: &str| yaml_text(config.get("minimax_api")?.get(name));
    if let Some(key) = given("apiKey") {
        let base_url = given("baseURL");
        // A login beside it couldn't be used: whichever source is picked, this
        // comes first.
        return Uses::Endpoint(Endpoint {
            provider: None,
            protocol: None,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            key: Some(key),
            login: None,
            found_in: in_file(&config_file),
        })
        .into();
    }
    let model = yaml_text(config.get("defaultModel")).unwrap_or_default();
    match is_signed_in {
        _ if model.starts_with("custom_provider:") => Uses::Several.into(),
        true => login(None, None),
        false => Look::unknown(),
    }
}

// ---------------------------------------------------------------------------
// OpenClaw
// ---------------------------------------------------------------------------

fn open_claw_folder(env: &EffectiveEnv) -> Option<PathBuf> {
    let given = var(env, "OPENCLAW_STATE_DIR").map(PathBuf::from);
    given.or_else(|| Some(users_home(env)?.join(".openclaw")))
}

/// What all of its agents share, and the first agent's own.
fn open_claw_databases(env: &EffectiveEnv) -> Vec<PathBuf> {
    let Some(folder) = open_claw_folder(env) else {
        return Vec::new();
    };
    let own = folder.join("agents").join("main").join("agent");
    vec![
        folder.join("state").join("openclaw.sqlite"),
        own.join("openclaw-agent.sqlite"),
    ]
}

/// Its credential stores in `database`, as JSON. Each version has them in one of
/// two tables.
fn open_claw_stores(database: &Path) -> Vec<String> {
    let Some(conn) = open(database) else {
        return Vec::new();
    };
    let stored = [
        "SELECT store_json FROM auth_profile_store WHERE store_key = 'primary'",
        "SELECT value_json FROM config_machine_state WHERE state_key = 'authProfiles.store'",
    ];
    let read = |query: &str| {
        conn.query_row(query, [], |row| row.get::<_, String>(0))
            .ok()
    };
    stored.into_iter().filter_map(read).collect()
}

/// Its gateway pays, which may be on another computer and may have keys from
/// anywhere: only a profile that is here is certain.
pub(super) fn open_claw(env: &EffectiveEnv) -> Look {
    let has_profiles = |raw: &str| {
        let stored: Value = serde_json::from_str(raw).unwrap_or_default();
        stored["profiles"]
            .as_object()
            .is_some_and(|profiles| !profiles.is_empty())
    };
    match rows(AgentType::OpenClaw, env)
        .iter()
        .any(|raw| has_profiles(raw))
    {
        true => Uses::Several.into(),
        false => Look::unknown(),
    }
}

// ---------------------------------------------------------------------------
// OpenCode
// ---------------------------------------------------------------------------

/// It runs without a login too, on its free models.
pub(super) fn open_code(env: &EffectiveEnv) -> Look {
    let Some(place) = opencode::OpenCodeLocation::from_env(env) else {
        return Look::unknown();
    };
    let has_entry = |stored: Value| stored.as_object().is_some_and(|stored| !stored.is_empty());
    let in_file = json_in(&place.auth_file())
        .ok()
        .flatten()
        .is_some_and(has_entry);
    match in_file || !opencode::credential_rows(&place).is_empty() {
        true => Uses::Several.into(),
        false => Look::unknown(),
    }
}

// ---------------------------------------------------------------------------
// Trae
// ---------------------------------------------------------------------------

fn trae_folder(env: &EffectiveEnv) -> Option<PathBuf> {
    if let Some(given) = var(env, "TRAECLI_HOME") {
        return Some(given.into());
    }
    let home = var(env, "TRAE_HOME").map(PathBuf::from);
    Some(
        home.or_else(|| Some(users_home(env)?.join(".trae")))?
            .join("cli"),
    )
}

/// Its token in the environment comes first. It may keep the login in the
/// system's keyring, or run on a provider of its config.
pub(super) fn trae(env: &EffectiveEnv) -> Look {
    let mut look = vendors_key(AgentType::Trae, env);
    let Some(folder) = trae_folder(env) else {
        return look;
    };
    let kept = LoginFile::read(&folder.join("auth.json"), |raw| {
        let stored: Value = serde_json::from_str(raw).ok()?;
        json_text(&stored, "/trae/access_token").map(|_| None)
    });
    if matches!(look.uses, Uses::Endpoint(_)) {
        look.login_beside = kept.beside();
        return look;
    }
    let config = folder.parent().map(|home| home.join("traecli.toml"));
    let provider = config
        .as_deref()
        .and_then(text_of)
        .and_then(|raw| toml_text(raw.parse::<toml::Table>().ok()?.get("model_provider")));
    match kept {
        _ if provider.is_some() => Look::unknown(),
        LoginFile::Login(account) => login(None, account),
        LoginFile::Nothing => Uses::Elsewhere.into(),
        LoginFile::Unreadable => Look::unknown(),
    }
}

// ---------------------------------------------------------------------------
// ZCode
// ---------------------------------------------------------------------------

fn zcode_files(env: &EffectiveEnv) -> Vec<PathBuf> {
    let Some(home) = users_home(env) else {
        return Vec::new();
    };
    let folder = crate::parsers::zcode::recorded::app_home(&home, |name| var(env, name)).join("v2");
    [
        "credentials.json",
        "acp-accounts.json",
        "provider_config.json",
    ]
    .map(|name| folder.join(name))
    .into()
}

/// The names of its sign-ins, which are sealed one by one, and the keys the user
/// gave it: whether a plan is still paid for, only its driver finds out.
pub(super) fn zcode(env: &EffectiveEnv) -> Look {
    let stored = zcode_files(env);
    let [credentials, given, typed] = stored.as_slice() else {
        return Look::unknown();
    };
    let read = |file: &Path| json_in(file).ok().flatten().unwrap_or_default();
    let credentials = read(credentials);
    let is_a_login = |(name, value): (&String, &Value)| {
        let is_one = matches!(name.as_str(), "zcodejwttoken" | "oauth:linked_bigmodel")
            || (name.starts_with("oauth:") && name.ends_with(":access_token"))
            || (name.starts_with("account-provider:") && name.ends_with(":api-key"));
        is_one && value.as_str().is_some_and(|value| !value.trim().is_empty())
    };
    if credentials
        .as_object()
        .is_some_and(|names| names.iter().any(is_a_login))
    {
        return Uses::Several.into();
    }
    let has_key = |stored: &Value| holds_text(stored, "apiKey") || holds_text(stored, "api_key");
    match has_key(&read(given)) || has_key(&read(typed)) {
        true => Uses::Several.into(),
        false => Look::unknown(),
    }
}

/// Whether `value` has a text under `name`, however deep.
fn holds_text(value: &Value, name: &str) -> bool {
    match value {
        // One that was switched off pays for nothing.
        Value::Object(fields) if fields.get("enabled") == Some(&Value::Bool(false)) => false,
        Value::Object(fields) => fields.iter().any(|(field, value)| {
            let is_it = field == name && value.as_str().is_some_and(|text| !text.trim().is_empty());
            is_it || holds_text(value, name)
        }),
        Value::Array(values) => values.iter().any(|value| holds_text(value, name)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

    /// A user's home, with what the CLIs put there.
    struct Users(tempfile::TempDir);

    impl Users {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }

        fn put(&self, name: &str, text: impl ToString) {
            let file = self.path(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text.to_string()).unwrap();
        }

        /// The first row of `tables` in the database `name`, which is made anew.
        fn put_rows(&self, name: &str, statements: &str) {
            let file = self.path(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let _ = std::fs::remove_file(&file);
            Connection::open(file)
                .unwrap()
                .execute_batch(statements)
                .unwrap();
        }

        fn env(&self, set: &[(&str, &str)]) -> EffectiveEnv {
            let home = self.0.path().to_str().unwrap();
            let vars = set.iter().copied().chain([(HOME, home)]);
            let vars = vars.map(|(name, value)| (name.to_owned(), value.to_owned()));
            EffectiveEnv::with_parent(vars.collect(), Default::default())
        }

        fn look(&self, kind: AgentType) -> Look {
            self.look_with(kind, &[])
        }

        fn look_with(&self, kind: AgentType, set: &[(&str, &str)]) -> Look {
            look_at(kind, &self.env(set), false)
        }

        fn uses(&self, kind: AgentType) -> Uses {
            self.look(kind).uses
        }

        fn print(&self, kind: AgentType) -> Option<String> {
            login_fingerprint(kind, &self.env(&[]))
        }
    }

    fn signed_in(account: Option<&str>) -> Uses {
        Uses::Login {
            provider: None,
            account: account.map(str::to_owned),
        }
    }

    fn key_of(look: &Look) -> Option<&str> {
        match &look.uses {
            Uses::Endpoint(endpoint) => endpoint.key.as_deref(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cline_goes_by_the_provider_it_used_last() {
        let kind = AgentType::Cline;
        let users = Users::new();
        let file = ".cline/data/settings/providers.json";
        assert_eq!(users.uses(kind), Uses::Unknown);
        let stored = |last: &str| {
            json!({ "lastUsedProvider": last, "providers": {
                "cline": { "settings": { "auth": { "accessToken": "tok" } } },
                "openai-native": { "settings": { "apiKey": "sk", "baseUrl": "https://gw.example/v1" } },
                "bedrock": { "settings": {} },
            }})
        };
        users.put(file, stored("cline"));
        let login = Uses::Login {
            provider: Some("cline".to_owned()),
            account: None,
        };
        assert_eq!(users.uses(kind), login);
        users.put(file, stored("openai-native"));
        let look = users.look(kind);
        assert_eq!(key_of(&look), Some("sk"));
        assert!(
            matches!(&look.uses, Uses::Endpoint(to) if to.host.as_deref() == Some("gw.example"))
        );
        for open in [stored("bedrock"), stored("gone"), json!({}), json!("{")] {
            users.put(file, open);
            assert_eq!(users.uses(kind), Uses::Unknown);
        }
    }

    #[test]
    fn command_code_opens_nothing_without_its_key() {
        let kind = AgentType::CommandCode;
        let users = Users::new();
        let file = ".commandcode/auth.json";
        assert_eq!(users.uses(kind), Uses::Nothing);
        let none = users.print(kind);
        users.put(file, json!({ "apiKey": "k", "userName": "octo" }));
        assert_eq!(users.uses(kind), signed_in(Some("octo")));
        assert_ne!(users.print(kind), none, "another login");
        let keyed = users.look_with(kind, &[("COMMAND_CODE_API_KEY", "env")]);
        assert_eq!(key_of(&keyed), Some("env"));
        assert_eq!(keyed.login_beside, Some(Some("octo".to_owned())));
        users.put(
            file,
            json!({ "openrouter": { "key": "another provider's" } }),
        );
        assert_eq!(users.uses(kind), Uses::Nothing);
        users.put(file, "{");
        assert_eq!(users.uses(kind), Uses::Unknown);
    }

    #[test]
    fn hermes_goes_by_what_pays_the_provider_it_is_set_to() {
        let kind = AgentType::Hermes;
        let users = Users::new();
        let set_to = |provider: &str| {
            users.put(
                ".hermes/config.yaml",
                format!("model:\n  provider: {provider}\n"),
            );
        };
        let stored = json!({
            "active_provider": "nous",
            "providers": { "nous": { "access_token": "t" } },
            "credential_pool": { "custom:gw": [{ "id": "1" }], "zai": [] },
        });
        assert_eq!(users.uses(kind), Uses::Unknown);
        users.put(".hermes/auth.json", &stored);
        assert_eq!(
            users.uses(kind),
            Uses::Several,
            "the one it is signed in to"
        );
        for (provider, uses) in [
            ("auto", Uses::Several),
            ("custom:gw", Uses::Several),
            ("nous", Uses::Several),
            // It may be paid with something nobody looks at here.
            ("zai", Uses::Unknown),
            ("bedrock", Uses::Unknown),
        ] {
            set_to(provider);
            assert_eq!(users.uses(kind), uses, "{provider}");
        }
        users.put(
            ".hermes/.env",
            "# ZAI_API_KEY=old\nOPENAI_API_KEY=sk\nZAI_API_KEY=\n",
        );
        set_to("zai");
        assert_eq!(users.uses(kind), Uses::Unknown, "none of its own");
        users.put(".hermes/.env", "export ZAI_API_KEY='sk'\n");
        assert_eq!(users.uses(kind), Uses::Several);
        users.put(
            ".hermes/config.yaml",
            "model:\n  provider: custom:mine\nproviders:\n  mine:\n    api_key: sk\n",
        );
        assert_eq!(users.uses(kind), Uses::Several);
        users.put(".hermes/active_profile", "work\n");
        assert_eq!(users.uses(kind), Uses::Unknown, "its files are elsewhere");
    }

    #[test]
    fn kiro_is_signed_in_by_the_tokens_in_its_database() {
        let kind = AgentType::Kiro;
        let users = Users::new();
        let set = |name: &str| users.path(name).to_str().unwrap().to_owned();
        let database = set("kiro.sqlite3");
        let look = |more: &[(&str, &str)]| {
            let mut vars = vec![("KIRO_TEST_DB_PATH", database.as_str())];
            vars.extend_from_slice(more);
            users.look_with(kind, &vars)
        };
        let env = users.env(&[("KIRO_TEST_DB_PATH", &database)]);
        assert_eq!(look(&[]).uses, Uses::Elsewhere);
        assert!(has_room(kind, &env));

        let table = "CREATE TABLE auth_kv (key TEXT PRIMARY KEY, value TEXT);";
        users.put_rows("kiro.sqlite3", table);
        assert_eq!(look(&[]).uses, Uses::Nothing, "it was signed out of");
        let none = login_fingerprint(kind, &env);
        for key in KIRO_TOKENS {
            let row = format!(
                "{table} INSERT INTO auth_kv VALUES ('{key}', '{{\"access_token\":\"a\"}}');"
            );
            users.put_rows("kiro.sqlite3", &row);
            assert_eq!(look(&[]).uses, signed_in(None), "{key}");
            assert_ne!(login_fingerprint(kind, &env), none);
        }
        let keyed = look(&[("KIRO_API_KEY", "k")]);
        assert_eq!(key_of(&keyed), Some("k"));
        assert_eq!(keyed.login_beside, Some(None));

        // Conversations are kept there, too: they are no other login.
        let before = login_fingerprint(kind, &env);
        let conn = Connection::open(&database).unwrap();
        conn.execute_batch("CREATE TABLE conversations (key TEXT);")
            .unwrap();
        assert_eq!(login_fingerprint(kind, &env), before);
        // Windows replaces no file that is open.
        drop(conn);
        users.put_rows("kiro.sqlite3", "CREATE TABLE another (key TEXT);");
        assert_eq!(look(&[]).uses, Uses::Unknown);
        assert!(!has_room(kind, &env));
    }

    #[test]
    fn minimax_code_is_signed_in_for_either_region() {
        let kind = AgentType::MiniMaxCode;
        let users = Users::new();
        assert_eq!(users.uses(kind), Uses::Unknown);
        let kept = ".minimax/auth/prod/en/mcode-public";
        let records = json!({ "schemaVersion": 1, "records": { "k": { "accessToken": "t" } } });
        users.put(&format!("{kept}/auth.json"), &records);
        assert_eq!(users.uses(kind), signed_in(None));
        users.put(
            &format!("{kept}/auth-state.json"),
            json!({ "status": "anonymous" }),
        );
        assert_eq!(users.uses(kind), Uses::Unknown);
        let older = ".minimax/cli-auth/prod/cn/local-runtime.auth.json";
        users.put(older, json!({ "auth": { "accessToken": "t" } }));
        assert_eq!(users.uses(kind), signed_in(None));

        users.put(".minimax/config.yaml", "minimax_api:\n  apiKey: sk\n");
        let keyed = users.look(kind);
        assert_eq!(key_of(&keyed), Some("sk"));
        assert_eq!(keyed.login_beside, None, "its key comes first");
        users.put(
            ".minimax/config.yaml",
            "defaultModel: custom_provider:mine/m\n",
        );
        assert_eq!(users.uses(kind), Uses::Several);

        let before = Users::new();
        before.put(
            ".mavis/cli-auth/prod/cn/local-runtime.auth.json",
            json!({ "auth": { "accessToken": "t" } }),
        );
        assert_eq!(before.uses(kind), signed_in(None));
    }

    #[test]
    fn open_claw_has_a_login_when_a_profile_is_there() {
        let kind = AgentType::OpenClaw;
        let profiles = json!({ "profiles": { "anthropic:default": { "type": "api_key" } } });
        let own = "CREATE TABLE auth_profile_store (store_key TEXT, store_json TEXT);";
        let shared = "CREATE TABLE config_machine_state (state_key TEXT, value_json TEXT);";
        for (file, table, key) in [
            (
                ".openclaw/agents/main/agent/openclaw-agent.sqlite",
                own,
                "primary",
            ),
            (
                ".openclaw/state/openclaw.sqlite",
                shared,
                "authProfiles.store",
            ),
        ] {
            let users = Users::new();
            assert_eq!(users.uses(kind), Uses::Unknown);
            let name = table.split(' ').nth(2).unwrap();
            let with = |stored: &Value| {
                format!("{table} INSERT INTO {name} VALUES ('{key}', '{stored}');")
            };
            users.put_rows(file, &with(&json!({ "profiles": {} })));
            assert_eq!(users.uses(kind), Uses::Unknown, "{file}");
            let none = users.print(kind);
            users.put_rows(file, &with(&profiles));
            assert_eq!(users.uses(kind), Uses::Several, "{file}");
            assert_ne!(users.print(kind), none, "{file}");
        }
    }

    #[test]
    fn open_code_has_a_login_in_its_file_or_its_database() {
        let kind = AgentType::OpenCode;
        let users = Users::new();
        let vars = |users: &Users| users.path("data").to_str().unwrap().to_owned();
        let look = |users: &Users| {
            users
                .look_with(kind, &[("XDG_DATA_HOME", &vars(users))])
                .uses
        };
        assert_eq!(look(&users), Uses::Unknown, "its free models");
        users.put("data/opencode/auth.json", "{}");
        assert_eq!(look(&users), Uses::Unknown);
        users.put(
            "data/opencode/auth.json",
            json!({ "zai": { "type": "api", "key": "k" } }),
        );
        assert_eq!(look(&users), Uses::Several);

        let users = Users::new();
        let table =
            "CREATE TABLE credential (id TEXT, integration_id TEXT, value TEXT, active INTEGER);";
        for (active, uses) in [(0, Uses::Unknown), (1, Uses::Several)] {
            let row = format!("{table} INSERT INTO credential VALUES ('1', 'zai', 'k', {active});");
            users.put_rows("data/opencode/opencode.db", &row);
            assert_eq!(look(&users), uses);
        }
    }

    #[test]
    fn trae_is_signed_in_by_its_own_token() {
        let kind = AgentType::Trae;
        let users = Users::new();
        let file = ".trae/cli/auth.json";
        assert_eq!(
            users.uses(kind),
            Uses::Elsewhere,
            "it may be in the keyring"
        );
        users.put(
            file,
            json!({ "auth_mode": "trae", "trae": { "access_token": "t" } }),
        );
        assert_eq!(users.uses(kind), signed_in(None));
        let keyed = users.look_with(kind, &[("TRAECLI_PERSONAL_ACCESS_TOKEN", "pat")]);
        assert_eq!(key_of(&keyed), Some("pat"));
        assert_eq!(keyed.login_beside, Some(None));
        // A key of OpenAI's, which it doesn't take.
        users.put(
            file,
            json!({ "auth_mode": "apikey", "OPENAI_API_KEY": "sk" }),
        );
        assert_eq!(users.uses(kind), Uses::Unknown);
        users.put(file, json!({ "trae": { "access_token": "t" } }));
        users.put(".trae/traecli.toml", "model_provider = \"mine\"\n");
        assert_eq!(users.uses(kind), Uses::Unknown);
    }

    #[test]
    fn zcode_is_signed_in_by_the_names_in_its_store() {
        let kind = AgentType::ZCode;
        let users = Users::new();
        let store = ".zcode/v2/credentials.json";
        assert_eq!(users.uses(kind), Uses::Unknown);
        users.put(
            store,
            json!({ "oauth:session_revision": "enc:v1:x", "oauth:zai:access_token": "" }),
        );
        assert_eq!(users.uses(kind), Uses::Unknown, "signed out of");
        for name in [
            "oauth:zai:access_token",
            "zcodejwttoken",
            "account-provider:a:api-key",
        ] {
            users.put(store, json!({ name: "enc:v2:os:k:sealed" }));
            assert_eq!(users.uses(kind), Uses::Several, "{name}");
        }
        users.put(store, "{}");
        let typed = |enabled: bool| {
            json!({ "config": { "providers": [{ "enabled": enabled,
                "config": { "access": { "type": "api-key", "apiKey": "sk" } } }] } })
        };
        users.put(".zcode/v2/provider_config.json", typed(false));
        assert_eq!(users.uses(kind), Uses::Unknown);
        users.put(".zcode/v2/provider_config.json", typed(true));
        assert_eq!(users.uses(kind), Uses::Several);
    }

    /// Every agent Codeg has a record of: nothing there is never a login, and
    /// what isn't certain stops nobody.
    #[test]
    fn an_empty_home_is_no_login_for_any_agent() {
        let users = Users::new();
        for record in catalog::all() {
            let kind = record.kind;
            let uses = users.uses(kind);
            let is_none = matches!(
                uses,
                Uses::Nothing | Uses::Elsewhere | Uses::Unknown | Uses::Ask { .. }
            );
            assert!(is_none, "{kind}: {uses:?}");
            assert!(tells_sign_in(kind), "{kind}");
        }
    }
}
