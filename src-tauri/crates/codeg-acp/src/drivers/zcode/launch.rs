//! zcode driver: `launch`. What an app-server is started with: its program, its
//! environment, and the two tables of providers it reads
//! ([`account`](super::account)).
//!
//! - **The program** is the ZCode app's, which a Node of the user's runs
//!   ([`acp::zcode`]) with the flags ZCode is used to: the services of its models
//!   are slow to answer where IPv6 leads nowhere.
//! - **The tables** are named to the process both, or it looks for others. What is
//!   made for a launch is in a folder of its own, for the user alone, and goes with
//!   the server: Codeg's provider with its key, and a copy of ZCode's own table.
//!   ZCode makes a folder beside that one while it reads it, which it can't inside
//!   an app that belongs to the system, and then tries for half a minute.
//! - **The home** is the user's, as the environment names it. Nothing is written
//!   there but by ZCode itself.
//!
//! [`acp::zcode`]: crate::acp::zcode

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use codeg_extension::{atomic, platform};
use codeg_protocol::agent::ResolvedLaunch;
use codeg_protocol::cli_run::CLI_CALLER_ENV;
use serde::de::IgnoredAny;
use serde::Deserialize;

use super::account::{
    zcode_home, Account, Limit, BUILTIN_FILE_VAR, HOME_BASE_VAR, KEY_VAR, PERSONAL_FILE_VAR,
    SOURCE_VAR,
};
use super::credentials::Store;
use super::plans::{Home, Table};
use crate::acp::scratch_dir::{probe_pid, PidState};
use crate::acp::zcode::{is_js, resolve_cli_path, resolve_runtime};
use crate::agents::resolver::runtime_env;
use crate::driver::process::LaunchSpec;

/// Where the program is, for the search.
const PROGRAM_VAR: &str = "ZCODE_BIN";
/// The version of the app, which the service of the plans wants to be told.
const APP_VERSION_VAR: &str = "ZCODE_APP_VERSION";
/// Another place for ZCode's own service. Its table and its sign-ins would be
/// that one's.
const SERVICE_VAR: &str = "ZCODE_BASE_URL";

/// The name of ZCode's table of its own providers, wherever it is.
const TABLE_FILE: &str = "zcode-builtin.json";

/// What Node is run with.
const NODE_ARGS: [&str; 2] = [
    "--no-network-family-autoselection",
    "--dns-result-order=ipv4first",
];

/// A server that can be started.
pub(super) struct Prepared {
    pub spec: LaunchSpec,
    /// Has the program say its version.
    pub version: LaunchSpec,
    /// The program without a command: what comes before the arguments of one.
    pub bare: LaunchSpec,
    pub account: Arc<Account>,
    pub files: Files,
}

/// Where the files of launches are.
pub(super) fn default_files_root() -> PathBuf {
    crate::paths::codeg_acp_transcripts_root().with_file_name("zcode-launch")
}

/// Find out what `launch` starts, and make its files under `root`. The error is
/// for the user.
pub(super) async fn prepare(launch: &ResolvedLaunch, root: &Path) -> Result<Prepared, String> {
    let env = Env(launch);
    let home = env.user_home();
    let mut overrides = runtime_env(&launch.env_set, &launch.env_remove);
    if launch.program.is_absolute() {
        let program = launch.program.to_string_lossy().into_owned();
        overrides.insert(PROGRAM_VAR.to_owned(), program);
    }
    let program = resolve_cli_path(&overrides, &home).map_err(|error| error.to_string())?;
    let node = if is_js(&program) {
        let program = program.to_string_lossy().into_owned();
        overrides.insert(PROGRAM_VAR.to_owned(), program);
        let runtime = resolve_runtime(&overrides, &home).await;
        Some(runtime.map_err(|error| error.to_string())?.node)
    } else {
        None
    };
    assemble(launch, &program, node, root)
}

/// [`prepare`], with what was found.
fn assemble(
    launch: &ResolvedLaunch,
    program: &Path,
    node: Option<PathBuf>,
    root: &Path,
) -> Result<Prepared, String> {
    let env = Env(launch);
    let user_home = env.user_home();
    let var = |name: &str| env.var(name);
    let home = zcode_home(&user_home, var);
    let app_version = env.var(APP_VERSION_VAR).or_else(|| app_version(program));
    let table = newest_table(program, &home, app_version.as_deref());
    let limit = Limit::of(launch);
    if limit.is_some() && table.is_none() {
        return Err(format!(
            "there is no {TABLE_FILE} with {}, and without it ZCode takes no model provider. \
             Install the ZCode app again",
            program.display()
        ));
    }

    let files = Files::create(root).map_err(|error| {
        format!("its files can't be written to {}: {error}", root.display())
    })?;
    let written = |error: std::io::Error| {
        format!("its files can't be written to {}: {error}", files.0.display())
    };
    let mut set: BTreeMap<String, String> = BTreeMap::new();
    let mut table_read = None;
    if let Some(table) = &table {
        let file = files.0.join(TABLE_FILE);
        atomic::write_private_file(&file, table.as_bytes()).map_err(written)?;
        table_read = Table::read(&file, table);
        let personal = match &limit {
            Some(limit) => {
                let personal = files.0.join("provider.json");
                let key = launch.env_set.get(KEY_VAR).map_or("", String::as_str);
                let provider = limit.table(key).to_string();
                atomic::write_private_file(&personal, provider.as_bytes()).map_err(written)?;
                personal
            }
            None => home.join("v2").join("provider_config.json"),
        };
        for (name, file) in [(BUILTIN_FILE_VAR, file), (PERSONAL_FILE_VAR, personal)] {
            set.insert(name.to_owned(), file.to_string_lossy().into_owned());
        }
    }
    if let Some(version) = app_version {
        set.insert(APP_VERSION_VAR.to_owned(), version);
    }
    // ZCode adds the folder's own name by itself.
    if env.var(HOME_BASE_VAR).is_none() && home.ends_with(".zcode") {
        if let Some(base) = home.parent() {
            set.insert(HOME_BASE_VAR.to_owned(), base.to_string_lossy().into_owned());
        }
    }

    let account = match limit {
        Some(_) => Account::limited(table_read),
        None => {
            let store = Store::new(&home, &user_home, var);
            Account::own(table_read, Home::new(home, store))
        }
    };

    let start = |args: &[&str]| {
        let program = program.to_string_lossy().into_owned();
        let args = args.iter().map(|arg| (*arg).to_owned());
        let (runs, args) = match &node {
            Some(node) => {
                let flags = NODE_ARGS.iter().map(|flag| (*flag).to_owned());
                (node.clone(), flags.chain([program]).chain(args).collect())
            }
            None => (PathBuf::from(program), args.collect()),
        };
        LaunchSpec {
            program: runs,
            args,
            env: env.of_process(&set),
            current_dir: Some(user_home.clone()),
        }
    };
    let mut spec = start(&["app-server", "--stdio"]);
    spec.args.extend(launch.args.iter().cloned());
    Ok(Prepared {
        version: start(&["--version"]),
        bare: start(&[]),
        spec,
        account: Arc::new(account),
        files,
    })
}

/// ZCode's home for a launch: its accounts, and what `zcode-acp` writes, are in
/// there.
pub(super) fn home(launch: &ResolvedLaunch) -> PathBuf {
    let env = Env(launch);
    zcode_home(&env.user_home(), |name| env.var(name))
}

/// Where the program itself keeps its config and its sessions. That is in the
/// user's home, also when the app's data was moved to somewhere else.
pub(super) fn cli_home(launch: &ResolvedLaunch) -> PathBuf {
    Env(launch).user_home().join(".zcode").join("cli")
}

/// The environment a launch has.
pub(super) struct Env<'a>(pub(super) &'a ResolvedLaunch);

impl Env<'_> {
    /// `name`, as the process will see it.
    pub(super) fn var(&self, name: &str) -> Option<String> {
        let launch = self.0;
        if let Some(value) = launch.env_set.get(name) {
            return (!value.is_empty()).then(|| value.clone());
        }
        if let Some(folder) = launch.home.get(name) {
            return Some(folder.to_string_lossy().into_owned());
        }
        if launch.env_remove.iter().any(|removed| removed == name) {
            return None;
        }
        std::env::var(name).ok().filter(|value| !value.is_empty())
    }

    fn user_home(&self) -> PathBuf {
        let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let named = self.var(name).map(PathBuf::from);
        named.or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir)
    }

    /// What is changed for the process: what it doesn't get, by an empty value,
    /// then what the launch sets, then `set`.
    fn of_process(&self, set: &BTreeMap<String, String>) -> Vec<(String, String)> {
        // Codeg's own word to itself, and what is one conversation's.
        const NOT_FOR_ZCODE: [&str; 4] = [SOURCE_VAR, KEY_VAR, SERVICE_VAR, CLI_CALLER_ENV];
        let removed = self.0.env_remove.iter().map(String::as_str).chain(NOT_FOR_ZCODE);
        let removed = removed.map(|name| (name.to_owned(), String::new()));
        let its = self.0.env_set.iter();
        let its = its.filter(|(name, _)| !NOT_FOR_ZCODE.contains(&name.as_str()));
        let its = its.chain(set).map(|(name, value)| (name.clone(), value.clone()));
        removed.chain(its).collect()
    }
}

/// ZCode's table of its own providers: the one that came with `program`, or the
/// newer one that the app has got since.
fn newest_table(program: &Path, home: &Path, app_version: Option<&str>) -> Option<String> {
    let folder = program.parent()?;
    let its = [folder.join("provider"), folder.join("../config/provider")];
    let its = its.iter().find_map(|folder| Release::read(&folder.join(TABLE_FILE)));
    let fetched = app_version.into_iter().flat_map(|version| fetched_tables(home, version));
    let newest = fetched.filter_map(|file| Release::read(&file));
    // Of two that are the same, the app's own.
    let newest = its.into_iter().chain(newest).reduce(|newest, other| {
        if other.revision > newest.revision {
            other
        } else {
            newest
        }
    });
    newest.map(|release| release.text)
}

/// Where the app keeps the tables it fetched for its version `version`: one for
/// each service it was used with.
fn fetched_tables(home: &Path, version: &str) -> Vec<PathBuf> {
    // A name, not a way to somewhere.
    if version.contains(['/', '\\']) || version.starts_with('.') {
        return Vec::new();
    }
    let system = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let platform = format!("{system}-{}", std::env::consts::ARCH);
    let folder = home.join("v2/runtime/provider").join(platform).join(version);
    let services = std::fs::read_dir(folder).into_iter().flatten().flatten();
    services.map(|service| service.path().join(TABLE_FILE)).collect()
}

struct Release {
    revision: u64,
    text: String,
}

impl Release {
    /// The table in `file`, when it is one ZCode would take.
    fn read(file: &Path) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Table {
            schema_version: u32,
            revision: u64,
            #[serde(rename = "config")]
            _config: IgnoredAny,
        }
        let text = std::fs::read_to_string(file).ok()?;
        let table: Table = serde_json::from_str(&text).ok()?;
        (table.schema_version == 1).then_some(Self {
            revision: table.revision,
            text,
        })
    }
}

/// The version of the app that has `program`: that of the package its other code
/// is in.
fn app_version(program: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Archive {
        files: BTreeMap<String, Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        size: u64,
        /// A number, as text.
        #[serde(default)]
        offset: String,
    }
    #[derive(Deserialize)]
    struct Package {
        version: String,
    }
    /// More than its list of files ever takes, and more than one description.
    const MAX_LIST: u32 = 64 * 1024 * 1024;
    const MAX_PACKAGE: u64 = 1024 * 1024;

    let resources = program.parent()?.parent()?;
    let mut archive = File::open(resources.join("app.asar")).ok()?;
    // Four numbers: the second says how long what comes after it is, the fourth
    // how much of that is the list of files.
    let mut head = [0; 16];
    archive.read_exact(&mut head).ok()?;
    let number = |at: usize| {
        let bytes = [head[at], head[at + 1], head[at + 2], head[at + 3]];
        u32::from_le_bytes(bytes)
    };
    let (after, list) = (number(4), number(12));
    if list > MAX_LIST {
        return None;
    }
    let mut read = |from: u64, len: u64| -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        archive.seek(SeekFrom::Start(from)).ok()?;
        archive.by_ref().take(len).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    };
    let list: Archive = serde_json::from_slice(&read(16, u64::from(list))?).ok()?;
    let package = list.files.get("package.json")?;
    let from = 8 + u64::from(after) + package.offset.parse::<u64>().ok()?;
    let package = read(from, package.size.min(MAX_PACKAGE))?;
    let package: Package = serde_json::from_slice(&package).ok()?;
    let version = package.version.trim();
    (!version.is_empty()).then(|| version.to_owned())
}

/// The folder with the files of one launch. It goes when this is dropped.
pub(super) struct Files(PathBuf);

impl Files {
    fn create(root: &Path) -> Result<Self, platform::PlatformError> {
        platform::create_private_dir_all(root)?;
        remove_left_behind(root);
        let folder = root.join(format!("{}{}", own_prefix(), uuid::Uuid::new_v4().simple()));
        platform::create_private_dir(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        remove(&self.0);
    }
}

fn remove(folder: &Path) {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => tracing::warn!(
            target: "codeg_lib::drivers::zcode::launch",
            "[zcode] {} can't be removed: {error}",
            folder.display()
        ),
        _ => {}
    }
}

/// How this process names its folders: by its number, which says later whether it
/// is gone, and a mark of this run, since the next one may have the same number.
fn own_prefix() -> &'static str {
    static OWN: OnceLock<String> = OnceLock::new();
    OWN.get_or_init(|| {
        let run = uuid::Uuid::new_v4().simple().to_string();
        format!("{}-{}-", std::process::id(), &run[..8])
    })
}

/// Remove the folders of processes that are gone: there are keys in them, and
/// after a crash nobody else does.
fn remove_left_behind(root: &Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let owner = name.split_once('-').and_then(|(pid, _)| pid.parse::<u32>().ok());
        let is_gone = |pid: u32| pid == std::process::id() || probe_pid(pid) == PidState::Dead;
        if !name.starts_with(own_prefix()) && owner.is_some_and(is_gone) {
            remove(&entry.path());
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;

    use super::*;
    use crate::acp::provider_binding::OnlyProvider;
    use crate::drivers::zcode::account::tests::binding;
    use crate::drivers::zcode::account::{limit_env, HOME_VAR};
    use crate::drivers::zcode::tests::launch;
    use crate::models::model_provider::ProviderProtocol;

    /// An app with its table at revision 7 and its version, under `root`.
    fn app(root: &Path) -> PathBuf {
        let resources = root.join("Resources");
        let program = resources.join("glm/zcode.cjs");
        for folder in ["glm", "config/provider"] {
            std::fs::create_dir_all(resources.join(folder)).unwrap();
        }
        std::fs::write(&program, "").unwrap();
        write_table(&resources.join("config/provider"), 7);
        std::fs::write(resources.join("app.asar"), archive("4.2.1")).unwrap();
        program
    }

    pub(in crate::drivers::zcode) fn write_table(folder: &Path, revision: u64) {
        std::fs::create_dir_all(folder).unwrap();
        let table = json!({
            "schemaVersion": 1,
            "revision": revision,
            "config": { "providerConfigRules": { "providerRules": [] } },
        });
        std::fs::write(folder.join(TABLE_FILE), table.to_string()).unwrap();
    }

    fn archive(version: &str) -> Vec<u8> {
        let package = json!({ "name": "zcode", "version": version }).to_string();
        let list = json!({ "files": {
            "out": { "files": {} },
            "package.json": { "size": package.len(), "offset": "3" },
        } });
        let mut list = list.to_string();
        while list.len() % 4 != 0 {
            list.push(' ');
        }
        let len = u32::try_from(list.len()).unwrap();
        let mut bytes = Vec::new();
        for number in [4, len + 8, len + 4, len] {
            bytes.extend_from_slice(&number.to_le_bytes());
        }
        bytes.extend_from_slice(list.as_bytes());
        bytes.extend_from_slice(b"abc");
        bytes.extend_from_slice(package.as_bytes());
        bytes
    }

    /// A launch whose user has the home `home`.
    fn launch_in(home: &Path) -> ResolvedLaunch {
        let mut launch = launch();
        let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        launch.env_set.insert(name.to_owned(), home.display().to_string());
        for name in [HOME_VAR, HOME_BASE_VAR, APP_VERSION_VAR] {
            launch.env_remove.push(name.to_owned());
        }
        launch
    }

    fn started(launch: &ResolvedLaunch, program: &Path, root: &Path) -> Prepared {
        let node = Some(PathBuf::from("/bin/node"));
        assemble(launch, program, node, root).unwrap_or_else(|error| panic!("{error}"))
    }

    fn env_of(prepared: &Prepared) -> BTreeMap<String, String> {
        prepared.spec.env.iter().cloned().collect()
    }

    #[test]
    fn a_source_of_codeg_s_has_its_table_in_a_folder_that_goes_with_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let (home, root) = (dir.path().join("home"), dir.path().join("launches"));
        let program = app(dir.path());
        let mut launch = launch_in(&home);
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw/v1");
        limit_env(&mut launch.env_set, OnlyProvider::Model(&gateway), None);
        launch.env_set.insert(SERVICE_VAR.to_owned(), "https://x".to_owned());
        launch.env_set.insert(CLI_CALLER_ENV.to_owned(), "conversation".to_owned());
        launch.args.push("--extra".to_owned());

        let prepared = started(&launch, &program, &root);
        assert_eq!(prepared.spec.program, PathBuf::from("/bin/node"));
        let program = program.display().to_string();
        let mut args: Vec<&str> = NODE_ARGS.to_vec();
        args.extend([program.as_str(), "app-server", "--stdio", "--extra"]);
        assert_eq!(prepared.spec.args, args);
        assert_eq!(prepared.version.args.last().unwrap(), "--version");
        assert_eq!(prepared.bare.args, args[..3]);
        assert_eq!(prepared.bare.env, prepared.spec.env);

        let env = env_of(&prepared);
        for name in [SOURCE_VAR, KEY_VAR, SERVICE_VAR, CLI_CALLER_ENV] {
            assert_eq!(env[name], "", "{name} doesn't get to ZCode");
        }
        assert_eq!(env[APP_VERSION_VAR], "4.2.1");
        assert_eq!(env[HOME_BASE_VAR], home.display().to_string());
        let folder = prepared.files.0.clone();
        assert_eq!(folder.parent(), Some(root.as_path()));
        let provider = std::fs::read_to_string(&env[PERSONAL_FILE_VAR]).unwrap();
        assert!(provider.contains("sk-secret"));
        assert!(env[PERSONAL_FILE_VAR].starts_with(&folder.display().to_string()));
        assert!(env[BUILTIN_FILE_VAR].starts_with(&folder.display().to_string()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode(&folder) & 0o777, 0o700);
            assert_eq!(mode(Path::new(&env[PERSONAL_FILE_VAR])) & 0o777, 0o600);
        }

        drop(prepared);
        assert!(!folder.exists());
        assert!(!home.exists(), "nothing is written to the user's home");
    }

    #[test]
    fn the_user_s_own_settings_are_read_where_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let program = app(dir.path());
        let launch = launch_in(&home);
        let env = env_of(&started(&launch, &program, dir.path()));
        // As paths: Windows takes either slash.
        let own = home.join(".zcode/v2/provider_config.json");
        assert_eq!(Path::new(&env[PERSONAL_FILE_VAR]), own);

        // Kept elsewhere.
        let mut launch = launch;
        let kept = dir.path().join("kept/.zcode");
        launch.env_set.insert(HOME_VAR.to_owned(), kept.display().to_string());
        let env = env_of(&started(&launch, &program, dir.path()));
        let base = dir.path().join("kept");
        assert_eq!(env[HOME_BASE_VAR], base.display().to_string());
        let own = kept.join("v2/provider_config.json");
        assert_eq!(Path::new(&env[PERSONAL_FILE_VAR]), own);
    }

    #[test]
    fn the_newest_table_the_app_has_is_the_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".zcode");
        let program = app(dir.path());
        let revision = |version: Option<&str>| {
            let table = newest_table(&program, &home, version).unwrap();
            let table: serde_json::Value = serde_json::from_str(&table).unwrap();
            table["revision"].as_u64().unwrap()
        };
        assert_eq!(app_version(&program).as_deref(), Some("4.2.1"));
        assert_eq!(revision(Some("4.2.1")), 7);

        let system = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        let platform = format!("{system}-{}", std::env::consts::ARCH);
        let fetched = home.join("v2/runtime/provider").join(platform);
        write_table(&fetched.join("4.2.1/endpoint-1"), 6);
        assert_eq!(revision(Some("4.2.1")), 7, "an older one");
        write_table(&fetched.join("4.2.1/endpoint-2"), 9);
        write_table(&fetched.join("4.1.0/endpoint-2"), 12);
        assert_eq!(revision(Some("4.2.1")), 9);
        assert_eq!(revision(None), 7);
        std::fs::write(fetched.join("4.2.1/endpoint-2").join(TABLE_FILE), "{").unwrap();
        assert_eq!(revision(Some("4.2.1")), 7, "half a file");
        assert_eq!(revision(Some("../4.1.0")), 7);
    }

    #[test]
    fn without_a_table_only_the_user_s_own_settings_can_be_run_on() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("bin/zcode");
        let mut launch = launch_in(&dir.path().join("home"));
        let env = env_of(&started(&launch, &program, dir.path()));
        assert!(!env.contains_key(BUILTIN_FILE_VAR) && !env.contains_key(PERSONAL_FILE_VAR));

        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw/v1");
        limit_env(&mut launch.env_set, OnlyProvider::Model(&gateway), None);
        let error = assemble(&launch, &program, None, dir.path()).err().unwrap();
        assert!(error.contains(TABLE_FILE), "{error}");
        assert!(!error.contains("sk-secret"));
    }

    #[test]
    fn what_a_crash_left_goes_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        // This process's number, and the mark of another run.
        let left = dir.path().join(format!("{}-00000000-x", std::process::id()));
        let other = dir.path().join("notes");
        for folder in [&left, &other] {
            std::fs::create_dir(folder).unwrap();
        }
        let ours = Files::create(dir.path()).unwrap();
        let another = Files::create(dir.path()).unwrap();
        assert!(!left.exists());
        assert!(other.exists() && ours.0.exists() && another.0.exists());
    }

    #[test]
    fn a_native_program_runs_without_node() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("zcode");
        let prepared = assemble(&launch_in(dir.path()), &program, None, dir.path()).unwrap();
        assert_eq!(prepared.spec.program, program);
        assert_eq!(prepared.spec.args, ["app-server", "--stdio"]);
    }
}
