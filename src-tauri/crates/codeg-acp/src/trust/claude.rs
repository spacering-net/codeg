//! Claude Code's workspace trust (DESIGN §6, §16.2; task B9a): the questions
//! the CLI asks before it works in a folder, asked when it would ask them, with
//! each answer written where the CLI keeps it, so the terminal and Codeg share
//! it. ConnectionShell asks [`ClaudeTrustStore::pending_card`] until it returns
//! `None` and hands each answer to [`TrustStore::record`]; the Claude driver
//! reads [`ClaudeTrustStore::mcpjson_servers_to_disable`] for its `--settings`
//! file.
//!
//! The rules of Claude Code 2.1.x; the quotes are from 2.1.352's string table
//! (its JavaScript ships as bytecode, so only its strings can be read):
//!
//! - **The file.** An instance's global config is `.claude.json` in
//!   `CLAUDE_CONFIG_DIR` when the child has that variable, else in the home
//!   directory (`HOME`, `USERPROFILE` on Windows); `CLAUDE_CODE_CUSTOM_OAUTH_URL`
//!   renames it `.claude-custom-oauth.json` (the bundle's
//!   `\.claude(?:|-staging-oauth|-local-oauth|-custom-oauth)\.json`). A legacy
//!   `<config dir>/.config.json` (`~/.claude` when the variable is unset) wins
//!   when it is a regular file that is not empty, or empty and writable while
//!   the primary file is missing; a non-empty legacy file beside a non-empty
//!   primary one must be spelled exactly so. `locate` is the one resolver
//!   reading, writing and revoking go through.
//! - **The key.** `projects[<root>].hasTrustDialogAccepted`, where `<root>` is
//!   the git root of the folder, a linked worktree's main checkout, or the
//!   folder itself outside git, as an NFC string with `/` separators on Windows.
//!   A worktree counts as linked only when its pointers check out (a real
//!   common git dir, the private dir under its `worktrees`, a `gitdir` backlink
//!   to this very folder); a copied one is keyed on itself. A folder counts as
//!   trusted when its root or a folder above it inside the same repository is
//!   (the bundle: "no trust dialog will appear there because a folder above it
//!   is already trusted"); trust never crosses a `.git` into a nested
//!   repository or submodule. An answer for the home folder is never recorded
//!   ("the home folder's trust is never recorded (its trust dialog's answer
//!   holds for one session only)"), nor does Codeg record one for a home folder
//!   that is itself the checkout a folder belongs to, so it is asked at every
//!   start. A record already there (written by hand) counts as any other does.
//!   Declining writes nothing: the CLI exits ("No, exit"). Revoking sets the
//!   key back to `false`, the value of a project entry nobody answered.
//! - **`.mcp.json` servers** (from every folder between the filesystem root
//!   and the working folder, the closer one winning) are asked one at a time
//!   ("New MCP server found in this project"; `yes_all`, `yes`, `no`), skipping
//!   the ones `enabledMcpjsonServers` / `disabledMcpjsonServers` (or
//!   `enableAllProjectMcpServers`) in managed, user, project or local settings
//!   or in the project's legacy `.claude.json` entry already decide. Answers go
//!   to the consent store, `.claude/settings.local.json` of the canonical repo
//!   root (the trust root: a subfolder's git root, a linked worktree's main
//!   checkout; "it resolves localSettings to the canonical repo root"), but only
//!   when the root, its `.git` entry and its `.claude` entry are all owned by
//!   the current user ("localSettings: not canonicalizing the consent store to …
//!   is not owned by the current user (uid …), its .git entry (uid …), or its
//!   .claude entry (uid …)"). A failed or impossible check, and every platform
//!   without uid semantics (Windows: "canonicalization is POSIX-only"), keeps
//!   the store at the session's folder ("the pre-canonicalization behavior");
//!   so does a root that is the home folder, whose `.claude` is the user's own.
//!   The session folder's own file, when it isn't the store, is read on top as
//!   a legacy overlay. Answers are written only once the folder is trusted under
//!   its own key: otherwise "your MCP server choices apply to this session only
//!   (workspace not explicitly trusted; .claude/settings.local.json is gated)"
//!   and nothing is written. Unanswered servers stay disabled. The listing
//!   shows the stores of every project in `.claude.json` and the session
//!   folders Codeg wrote answers in because the store stayed there
//!   ([`ClaudeTrustHost::answer_folders_file`]). Not listed (known limit): the
//!   legacy copies older CLIs made in worktrees and subfolders, and answers the
//!   terminal left in a session folder Codeg never wrote to.
//! - **External `CLAUDE.md` imports** (asked from 2.1.342 on, §16.2): a
//!   `CLAUDE.md`, `CLAUDE.local.md`, `.claude/CLAUDE.md` or `.claude/rules`
//!   file of the folder or a folder above it that imports (`@path`, up to five
//!   levels deep) a file outside the working folder. Headless runs skip such
//!   imports without a word (live check L7), so Codeg looks for them itself.
//!   The answer is `hasClaudeMdExternalIncludesApproved` plus
//!   `hasClaudeMdExternalIncludesWarningShown: true` in the project's
//!   `.claude.json` entry, exactly what `update_settings{source:"projectConfig"}`
//!   writes (L7).
//! - **Writing `.claude.json`.** The CLI saves it under a lock
//!   (`saveConfigWithLock`, proper-lockfile's `ECOMPROMISED`): a directory at
//!   `<file>.lock` (the literal path). Codeg takes the same lock, re-reads the
//!   file under it, changes one path and replaces the file in one step
//!   ([`fsio::write_atomic`]). A lock someone else holds is waited for, and one
//!   that is [`LOCK_STALE`] taken over, as the CLI does: whoever made it was
//!   killed. Every other key stays where it was (serde_json's
//!   `preserve_order`), and the trailing newline is kept.
//! - **Temporary chat folders** (`<data dir>/chat-sessions/…`) get no card and
//!   nothing is written for them.
//!
//! One card per `.mcp.json` server, while a [`TrustAnswer`] doesn't say which
//! server it answers: an answer is the one for the first server still
//! undecided. Where answers are written, that server is decided by the time the
//! next card is asked; where they hold for the session only, the n-th answer is
//! the n-th undecided server's.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, Failure, FailureClass, IntentAction, IntentScope,
    OptionIntent, Request, RequestAnswer, RequestId, RequestPayload, ResolvedLaunch,
    ResponseRoute, TrustRecord,
};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use crate::commands::mcp_engine::fsio;
use crate::driver::{DriverError, TrustAnswer, TrustStore};

/// Claude Code's home variable.
pub const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";
/// Set, it renames the global config file.
const CUSTOM_OAUTH_VAR: &str = "CLAUDE_CODE_CUSTOM_OAUTH_URL";
#[cfg(windows)]
const HOME_VAR: &str = "USERPROFILE";
#[cfg(not(windows))]
const HOME_VAR: &str = "HOME";

/// Where Codeg makes the folders of folderless chats, under its data dir
/// (`commands::conversation_ops::create_chat_dir_core`).
pub const CHAT_SESSIONS_DIR: &str = "chat-sessions";

/// Codeg's index of the folders it wrote MCP answers in, under its data dir.
pub const ANSWER_FOLDERS_FILE: &str = "claude-mcp-answer-folders.json";

/// The first Claude Code that asks about external imports (§16.2).
const EXTERNAL_IMPORTS_SINCE: (u64, u64, u64) = (2, 1, 342);

const TRUST_KEY: &str = "hasTrustDialogAccepted";
const IMPORTS_APPROVED_KEY: &str = "hasClaudeMdExternalIncludesApproved";
const IMPORTS_SHOWN_KEY: &str = "hasClaudeMdExternalIncludesWarningShown";
const ENABLED_KEY: &str = "enabledMcpjsonServers";
const DISABLED_KEY: &str = "disabledMcpjsonServers";
const ENABLE_ALL_KEY: &str = "enableAllProjectMcpServers";

/// The cards' options: the CLI's own choices.
pub const OPTION_YES: &str = "yes";
pub const OPTION_NO: &str = "no";
/// "Use this and all future MCP servers in this project".
pub const OPTION_YES_ALL: &str = "yes_all";

/// Settings that run commands on the session's behalf.
const HELPER_KEYS: &[&str] = &[
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
];

/// How deep imports nest (the CLI's limit).
const MAX_IMPORT_DEPTH: usize = 5;
/// Bounds that keep the import scan cheap.
const MAX_MEMORY_FILES: usize = 256;
const MAX_MEMORY_FILE_BYTES: u64 = 1024 * 1024;
const MAX_RULES_DEPTH: usize = 4;

const LOCK_RETRY: Duration = Duration::from_millis(50);
/// A lock this old is nobody's any more (proper-lockfile's `stale`): the CLI holds
/// one for as long as it takes to save the file.
const LOCK_STALE: Duration = Duration::from_secs(10);
/// How long a lock is waited for: until one that was just left behind is stale.
const LOCK_WITHIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 12 });

/// How many names a card entry lists before "and N more".
const LISTED_AT_MOST: usize = 6;

/// The Claude Code version an instance runs, when known. Unknown counts as
/// current.
pub type CliVersionLookup =
    Arc<dyn Fn(&ResolvedLaunch) -> Option<semver::Version> + Send + Sync>;

/// Whether the entry at a path (links not followed) is owned by the user the
/// CLI runs as; an error when its owner can't be read.
pub type OwnerCheck = Arc<dyn Fn(&Path) -> io::Result<bool> + Send + Sync>;

/// What the store needs from outside the launch. Production builds it with
/// [`ClaudeTrustHost::from_process`]; tests hand in fixture directories.
#[derive(Clone)]
pub struct ClaudeTrustHost {
    /// Codeg's home directory: the child's unless the launch sets or removes
    /// `HOME` (`USERPROFILE` on Windows).
    pub home_dir: Option<PathBuf>,
    /// Codeg's own `CLAUDE_CONFIG_DIR` and `CLAUDE_CODE_CUSTOM_OAUTH_URL`, which
    /// a child inherits unless the launch sets or removes them.
    pub inherited_env: BTreeMap<String, String>,
    /// `<data dir>/chat-sessions`.
    pub chat_sessions_dir: Option<PathBuf>,
    /// Claude Code's managed settings file, read for MCP server decisions.
    pub managed_settings_file: Option<PathBuf>,
    /// Codeg's index of the session folders whose `.claude/settings.local.json`
    /// it wrote MCP answers to because the consent store stayed there, so
    /// [`TrustStore::list`] finds them again (`.claude.json` names only the
    /// roots).
    pub answer_folders_file: Option<PathBuf>,
    /// No scan walks above this folder (tests: the fixture root). Production:
    /// `None`, every folder up to the filesystem root.
    pub scan_boundary: Option<PathBuf>,
    /// The ownership check that lets the consent store move to the canonical
    /// repo root. `None` where the platform has no uid semantics (Windows):
    /// the store stays at the session's folder.
    pub owner_check: Option<OwnerCheck>,
    pub cli_version: CliVersionLookup,
}

impl ClaudeTrustHost {
    /// Codeg's own environment and the platform's managed settings path.
    pub fn from_process(data_dir: &Path, cli_version: CliVersionLookup) -> Self {
        let inherited_env = [CONFIG_DIR_VAR, CUSTOM_OAUTH_VAR]
            .into_iter()
            .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
            .collect();
        Self {
            home_dir: dirs::home_dir(),
            inherited_env,
            chat_sessions_dir: Some(data_dir.join(CHAT_SESSIONS_DIR)),
            managed_settings_file: Some(default_managed_settings_file()),
            answer_folders_file: Some(data_dir.join(ANSWER_FOLDERS_FILE)),
            scan_boundary: None,
            owner_check: platform_owner_check(),
            cli_version,
        }
    }
}

#[cfg(unix)]
fn platform_owner_check() -> Option<OwnerCheck> {
    use std::os::unix::fs::MetadataExt;
    Some(Arc::new(|path: &Path| -> io::Result<bool> {
        // Always succeeds; `geteuid` has no failure mode.
        let me = unsafe { libc::geteuid() };
        Ok(fs::symlink_metadata(path)?.uid() == me)
    }))
}

#[cfg(not(unix))]
fn platform_owner_check() -> Option<OwnerCheck> {
    None
}

impl fmt::Debug for ClaudeTrustHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeTrustHost")
            .field("home_dir", &self.home_dir)
            .field("inherited_env", &self.inherited_env.keys().collect::<Vec<_>>())
            .field("chat_sessions_dir", &self.chat_sessions_dir)
            .field("managed_settings_file", &self.managed_settings_file)
            .field("answer_folders_file", &self.answer_folders_file)
            .field("scan_boundary", &self.scan_boundary)
            .field("owner_check", &self.owner_check.is_some())
            .finish_non_exhaustive()
    }
}

/// Where Claude Code reads managed settings from (the bundle's
/// `/Library/Application Support/ClaudeCode`, `/etc/claude-code`,
/// `C:\Program Files\ClaudeCode`).
fn default_managed_settings_file() -> PathBuf {
    let dir = if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode"
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode"
    } else {
        "/etc/claude-code"
    };
    Path::new(dir).join("managed-settings.json")
}

/// Claude Code's [`TrustStore`].
#[derive(Debug, Clone)]
pub struct ClaudeTrustStore {
    host: Arc<ClaudeTrustHost>,
}

impl ClaudeTrustStore {
    pub fn new(host: ClaudeTrustHost) -> Self {
        Self {
            host: Arc::new(host),
        }
    }

    /// The instance's global config file (trust, MCP and onboarding state).
    pub async fn global_config_file(
        &self,
        launch: &ResolvedLaunch,
    ) -> Result<PathBuf, DriverError> {
        let (host, launch) = (self.host.clone(), launch.clone());
        blocking(move || Ok(locate(&host, &launch)?.config_file)).await
    }

    /// The folder's `.mcp.json` servers a session in `cwd` starts with
    /// disabled (`--settings` `disabledMcpjsonServers`): every one neither the
    /// settings nor an answer in `answered` approve.
    pub async fn mcpjson_servers_to_disable(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answered: &[TrustAnswer],
    ) -> Result<Vec<String>, DriverError> {
        let (host, launch, cwd, answered) = owned(&self.host, launch, cwd, answered);
        blocking(move || {
            let folder = resolve_folder(&host, &launch, &cwd)?;
            if is_temporary_chat(&host, &folder) {
                return Ok(Vec::new());
            }
            let location = locate(&host, &launch)?;
            let config = read_lenient(&location.config_file);
            let mcp = mcp_state(&host, &location, &folder, &config);
            Ok(mcp.to_disable(&answers_for(&answered, ApprovalSubject::McpServers)))
        })
        .await
    }
}

#[async_trait]
impl TrustStore for ClaudeTrustStore {
    async fn pending_card(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answered: &[TrustAnswer],
    ) -> Result<Option<Request>, DriverError> {
        let (host, launch, cwd, answered) = owned(&self.host, launch, cwd, answered);
        blocking(move || pending_card(&host, &launch, &cwd, &answered)).await
    }

    /// "No, exit"; "no" on its later cards goes on without what they are about.
    fn ends_start(&self, answer: &TrustAnswer) -> bool {
        answer.subject == ApprovalSubject::WorkspaceTrust
            && matches!(accepted(answer, "workspace trust"), Ok(false))
    }

    async fn record(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answer: &TrustAnswer,
    ) -> Result<(), DriverError> {
        let (host, launch, cwd, answer) = (
            self.host.clone(),
            launch.clone(),
            cwd.to_path_buf(),
            answer.clone(),
        );
        blocking(move || record(&host, &launch, &cwd, &answer)).await
    }

    async fn list(&self, launch: &ResolvedLaunch) -> Result<Vec<TrustRecord>, DriverError> {
        let (host, launch) = (self.host.clone(), launch.clone());
        blocking(move || list(&host, &launch)).await
    }

    async fn revoke(
        &self,
        launch: &ResolvedLaunch,
        record: &TrustRecord,
    ) -> Result<(), DriverError> {
        if !matches!(
            record.subject,
            ApprovalSubject::WorkspaceTrust
                | ApprovalSubject::McpServers
                | ApprovalSubject::ExternalImports
        ) {
            return Err(DriverError::Unsupported { op: "revoke_trust" });
        }
        let (host, launch, record) = (self.host.clone(), launch.clone(), record.clone());
        blocking(move || revoke(&host, &launch, &record)).await
    }
}

type Owned = (Arc<ClaudeTrustHost>, ResolvedLaunch, PathBuf, Vec<TrustAnswer>);

fn owned(
    host: &Arc<ClaudeTrustHost>,
    launch: &ResolvedLaunch,
    cwd: &Path,
    answered: &[TrustAnswer],
) -> Owned {
    (host.clone(), launch.clone(), cwd.to_path_buf(), answered.to_vec())
}

/// Files are read and written off the async runtime (a write may wait for the
/// CLI's lock).
async fn blocking<T, F>(work: F) -> Result<T, DriverError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, TrustError> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(driver_error),
        Err(join) => Err(driver_error(TrustError::Task(join.to_string()))),
    }
}

#[derive(Debug, thiserror::Error)]
enum TrustError {
    #[error("the folder {} is not an absolute path", .0.display())]
    RelativeFolder(PathBuf),
    #[error(
        "Claude Code's home directory can't be located for this account \
         (HOME / USERPROFILE is removed or not an absolute path)"
    )]
    NoHome,
    #[error("Claude Code's config directory {} is not an absolute path", .0.display())]
    RelativeConfigDir(PathBuf),
    #[error("could not read {}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is not a JSON object; fix or remove it, then answer again", .path.display())]
    NotAnObject { path: PathBuf },
    #[error("{}: `{key}` is not what Claude Code writes there; nothing was saved", .path.display())]
    Shape { path: PathBuf, key: String },
    #[error("could not write {}: {source}", .path.display())]
    Write { path: PathBuf, source: io::Error },
    #[error("{} is locked by a running Claude Code; try again in a moment", .path.display())]
    Locked { path: PathBuf },
    #[error("could not take the lock {}: {source}", .path.display())]
    Lock { path: PathBuf, source: io::Error },
    #[error("`{option}` is not an answer to Claude Code's {subject} question")]
    UnknownOption {
        subject: &'static str,
        option: String,
    },
    #[error("Claude Code's {subject} question takes one of its options")]
    UnknownAnswer { subject: &'static str },
    #[error("the trust store task failed: {0}")]
    Task(String),
}

fn driver_error(error: TrustError) -> DriverError {
    let class = match error {
        TrustError::RelativeFolder(_)
        | TrustError::UnknownOption { .. }
        | TrustError::UnknownAnswer { .. } => FailureClass::Request,
        _ => FailureClass::Other,
    };
    let retryable = matches!(error, TrustError::Locked { .. });
    let mut failure = Failure::new(class, error.to_string());
    failure.retryable = retryable;
    DriverError::failed(failure)
}

// ---------------------------------------------------------------------------
// The resolver: which file, which key.
// ---------------------------------------------------------------------------

/// Where an instance keeps its answers.
#[derive(Debug, Clone)]
struct Location {
    /// The global config (`.claude.json`, or the legacy `.config.json`).
    config_file: PathBuf,
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`: user settings and memory.
    config_dir: PathBuf,
    /// The child's home directory (`~` in imports).
    user_home: PathBuf,
}

/// The folder a session starts in, as the CLI keys it.
#[derive(Debug, Clone)]
struct Folder {
    /// The working folder, with links resolved.
    cwd: PathBuf,
    /// Its git root (a linked worktree's main checkout), else itself.
    root: PathBuf,
    /// `root` as a `projects` key.
    key: String,
    /// The keys whose trust covers the folder: `key`, then the folder and the
    /// folders above it up to the first one holding `.git` (trust never
    /// crosses into another repository).
    trust_keys: Vec<String>,
    /// The working folder or its trust root is the home directory.
    is_home: bool,
    /// The folder whose `.claude/settings.local.json` is the MCP consent
    /// store: `root` when it isn't the home directory and the ownership check
    /// lets the store move there, else `cwd`.
    store: PathBuf,
    /// Scans stop here ([`ClaudeTrustHost::scan_boundary`]).
    boundary: Option<PathBuf>,
}

impl Folder {
    /// The session folder's own `settings.local.json`, read on top of the
    /// store as a legacy overlay when the store moved to the root.
    fn overlay(&self) -> Option<&Path> {
        (self.store != self.cwd).then_some(self.cwd.as_path())
    }
}

fn same_var(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn env_get<'a>(env: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| same_var(key, name))
        .map(|(_, value)| value.as_str())
}

fn is_removed(launch: &ResolvedLaunch, name: &str) -> bool {
    launch.env_remove.iter().any(|removed| same_var(removed, name))
}

/// The value the child sees for one of the variables the store reads: the
/// launch's, else Codeg's unless the launch removes it. Empty counts as unset.
fn child_var(host: &ClaudeTrustHost, launch: &ResolvedLaunch, name: &str) -> Option<String> {
    if let Some(value) = env_get(&launch.env_set, name) {
        return (!value.is_empty()).then(|| value.to_owned());
    }
    if is_removed(launch, name) {
        return None;
    }
    env_get(&host.inherited_env, name)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn child_home(host: &ClaudeTrustHost, launch: &ResolvedLaunch) -> Option<PathBuf> {
    let home = if let Some(value) = env_get(&launch.env_set, HOME_VAR) {
        (!value.is_empty()).then(|| PathBuf::from(value))?
    } else if is_removed(launch, HOME_VAR) {
        return None;
    } else {
        host.home_dir.clone()?
    };
    home.is_absolute().then_some(home)
}

/// The one resolver of the instance's global config file (module docs).
fn locate(host: &ClaudeTrustHost, launch: &ResolvedLaunch) -> Result<Location, TrustError> {
    let user_home = child_home(host, launch).ok_or(TrustError::NoHome)?;
    let relocated = child_var(host, launch, CONFIG_DIR_VAR);
    let config_dir = launch
        .home
        .get(CONFIG_DIR_VAR)
        .cloned()
        .or_else(|| relocated.as_ref().map(PathBuf::from))
        .unwrap_or_else(|| user_home.join(".claude"));
    if !config_dir.is_absolute() {
        return Err(TrustError::RelativeConfigDir(config_dir));
    }
    let suffix = if child_var(host, launch, CUSTOM_OAUTH_VAR).is_some() {
        "-custom-oauth"
    } else {
        ""
    };
    let file_name = format!(".claude{suffix}.json");
    let primary = if relocated.is_some() {
        config_dir.join(file_name)
    } else {
        user_home.join(file_name)
    };
    let legacy = config_dir.join(".config.json");
    let config_file = if prefers_legacy(&legacy, &primary) {
        legacy
    } else {
        primary
    };
    Ok(Location {
        config_file,
        config_dir,
        user_home,
    })
}

/// Whether the CLI reads the legacy `.config.json` instead of `primary`.
fn prefers_legacy(legacy: &Path, primary: &Path) -> bool {
    let Ok(meta) = fs::metadata(legacy) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if meta.len() == 0 {
        // An empty read-only file is ignored; an empty writable one stands in
        // only for a missing primary file.
        return !meta.permissions().readonly() && fs::metadata(primary).is_err();
    }
    match fs::metadata(primary) {
        Ok(primary) if primary.is_file() && primary.len() > 0 => has_exact_entry(legacy),
        _ => true,
    }
}

/// On a case-insensitive file system, `.CONFIG.json` answers for
/// `.config.json`; the CLI wants the exact name. An unlistable folder counts
/// as having it, a missing one doesn't.
fn has_exact_entry(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return true;
    };
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .any(|entry| entry.file_name().as_os_str() == name),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .map(|real| crate::paths::simplify_verbatim_path(&real))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// A `projects` key: NFC, `/` separators on Windows.
fn trust_key(path: &Path) -> String {
    let key: String = path.to_string_lossy().nfc().collect();
    if cfg!(windows) {
        key.replace('\\', "/")
    } else {
        key
    }
}

/// `path` and the folders above it, none above `boundary`.
fn within<'a>(path: &'a Path, boundary: Option<&'a Path>) -> impl Iterator<Item = &'a Path> {
    path.ancestors().take_while(move |dir| match boundary {
        Some(boundary) => dir.starts_with(boundary),
        None => true,
    })
}

fn has_git_entry(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(".git")).is_ok()
}

/// The path with links resolved, `None` when it can't be.
fn real(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path)
        .ok()
        .map(|real| crate::paths::simplify_verbatim_path(&real))
}

/// A git pointer (`gitdir`, `commondir`) read against `base`.
fn resolve_against(base: &Path, raw: &str) -> Option<PathBuf> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let path = Path::new(value);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    })
}

fn is_dot_git(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            if cfg!(windows) {
                name.eq_ignore_ascii_case(".git")
            } else {
                name == ".git"
            }
        })
}

/// A real common git dir holds a `HEAD` file and an `objects` folder.
fn is_git_directory(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir()
}

/// The main checkout (or bare repository) a linked worktree at `dir` belongs
/// to, as the CLI checks it: its `gitdir` pointer leads to
/// `<common>/worktrees/<name>` of a real common git dir, and that folder's
/// `gitdir` backlink leads back to `dir/.git`. `None` for a submodule or any
/// pointer that doesn't check out (a copied worktree), which is then keyed on
/// itself.
fn linked_worktree_main(dir: &Path, dot_git: &Path) -> Option<PathBuf> {
    let pointer = fs::read_to_string(dot_git).ok()?;
    let marker = pointer.lines().next()?.strip_prefix("gitdir:")?;
    let git_dir = real(&resolve_against(dir, marker)?)?;
    let common_raw = fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = real(&resolve_against(&git_dir, &common_raw)?)?;
    let backlink_raw = fs::read_to_string(git_dir.join("gitdir")).ok()?;
    let linked_dot_git = resolve_against(&git_dir, &backlink_raw)?;
    if !is_dot_git(&linked_dot_git) || !is_git_directory(&common) {
        return None;
    }
    let linked_dir = real(linked_dot_git.parent()?)?;
    let worktrees = real(&common.join("worktrees"))?;
    let this_dir = real(dir)?;
    if this_dir.starts_with(&git_dir)
        || git_dir.parent() != Some(worktrees.as_path())
        || linked_dir != this_dir
    {
        return None;
    }
    if is_dot_git(&common) {
        common.parent().map(Path::to_path_buf)
    } else {
        Some(common)
    }
}

/// The folder the CLI keys trust on: the nearest folder holding `.git` (a
/// linked worktree's main checkout, a submodule's own root), `None` outside
/// git. A `.git` link counts only when it leads to a directory.
fn git_trust_root(cwd: &Path, boundary: Option<&Path>) -> Option<PathBuf> {
    for dir in within(cwd, boundary) {
        let dot_git = dir.join(".git");
        let meta = match fs::symlink_metadata(&dot_git) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let file_type = meta.file_type();
        if file_type.is_dir() {
            return Some(dir.to_path_buf());
        }
        if file_type.is_file() {
            return Some(linked_worktree_main(dir, &dot_git).unwrap_or_else(|| dir.to_path_buf()));
        }
        return fs::metadata(&dot_git)
            .is_ok_and(|meta| meta.is_dir())
            .then(|| dir.to_path_buf());
    }
    None
}

fn resolve_folder(
    host: &ClaudeTrustHost,
    launch: &ResolvedLaunch,
    cwd: &Path,
) -> Result<Folder, TrustError> {
    if !cwd.is_absolute() {
        return Err(TrustError::RelativeFolder(cwd.to_path_buf()));
    }
    let cwd = canonical(cwd);
    let boundary = host.scan_boundary.as_deref().map(canonical);
    let root = git_trust_root(&cwd, boundary.as_deref()).unwrap_or_else(|| cwd.clone());
    let key = trust_key(&root);
    let mut trust_keys = vec![key.clone()];
    for dir in within(&cwd, boundary.as_deref()) {
        let dir_key = trust_key(dir);
        if !trust_keys.contains(&dir_key) {
            trust_keys.push(dir_key);
        }
        if has_git_entry(dir) {
            break;
        }
    }
    // A home folder that is itself a checkout is the trust root of every
    // folder in it: its answer is never recorded either.
    let is_home = child_home(host, launch)
        .map(|home| canonical(&home))
        .is_some_and(|home| home == cwd || home == root);
    let store = if root != cwd && !is_home && root_owned(host, &root) {
        root.clone()
    } else {
        cwd.clone()
    };
    Ok(Folder {
        cwd,
        root,
        key,
        trust_keys,
        is_home,
        store,
        boundary,
    })
}

/// Whether the consent store may move to the canonical repo root: the root,
/// its `.git` entry and its `.claude` entry are each owned by the current user
/// ("If you own this repo, chown it (including .git and .claude)"). A
/// `.claude` not made yet has nothing to check; any other owner that can't be
/// read fails the check ("its ownership could not be verified"), as does a
/// platform without uid semantics.
fn root_owned(host: &ClaudeTrustHost, root: &Path) -> bool {
    let Some(check) = &host.owner_check else {
        return false;
    };
    let is_owned = |path: &Path, may_be_missing: bool| match check(path) {
        Ok(owned) => owned,
        Err(error) => may_be_missing && error.kind() == io::ErrorKind::NotFound,
    };
    let owned = is_owned(root, false)
        && is_owned(&root.join(".git"), false)
        && is_owned(&root.join(".claude"), true);
    if !owned {
        tracing::debug!(target: "codeg_lib::trust::claude",
            root = %root.display(),
            "Claude trust: the consent store stays at the session folder (ownership not verified)"
        );
    }
    owned
}

fn is_temporary_chat(host: &ClaudeTrustHost, folder: &Folder) -> bool {
    host.chat_sessions_dir
        .as_deref()
        .is_some_and(|dir| folder.cwd.starts_with(canonical(dir)))
}

// ---------------------------------------------------------------------------
// Reading and writing the JSON files.
// ---------------------------------------------------------------------------

type Object = Map<String, Value>;

/// The file as an object and whether it ended with a newline; `None` when it
/// doesn't exist. An empty file reads as an empty object.
fn read_object(path: &Path) -> Result<Option<(Object, bool)>, TrustError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(TrustError::Read {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if body.trim().is_empty() {
        return Ok(Some((Object::new(), false)));
    }
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(object)) => Ok(Some((object, text.ends_with('\n')))),
        _ => Err(TrustError::NotAnObject {
            path: path.to_path_buf(),
        }),
    }
}

/// For deciding what to ask: a missing or unreadable file reads as empty, as
/// the CLI starts from its defaults.
fn read_lenient(path: &Path) -> Object {
    read_object(path)
        .ok()
        .flatten()
        .map(|(object, _)| object)
        .unwrap_or_default()
}

/// Read `path`, let `edit` change it (it says whether it did), and replace
/// the file in one step when it did. A file that isn't a JSON object is never
/// overwritten.
fn edit_object(
    path: &Path,
    edit: impl FnOnce(&mut Object) -> Result<bool, TrustError>,
) -> Result<(), TrustError> {
    let (mut object, newline) = read_object(path)?.unwrap_or_default();
    if !edit(&mut object)? {
        return Ok(());
    }
    let mut text =
        serde_json::to_string_pretty(&Value::Object(object)).map_err(|error| TrustError::Write {
            path: path.to_path_buf(),
            source: io::Error::other(error),
        })?;
    if newline {
        text.push('\n');
    }
    fsio::write_atomic(path, text.as_bytes()).map_err(|source| TrustError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// [`edit_object`] on the global config, under the CLI's own lock, so the
/// re-read and the write sit between two of the CLI's own saves.
fn edit_global_config(
    file: &Path,
    edit: impl FnOnce(&mut Object) -> Result<bool, TrustError>,
) -> Result<(), TrustError> {
    let _lock = ConfigLock::acquire(file)?;
    edit_object(file, edit)
}

/// Claude Code's proper-lockfile lock on its config: a directory at
/// `<file>.lock`, made with `mkdir`, removed on drop.
struct ConfigLock {
    path: PathBuf,
}

impl ConfigLock {
    fn acquire(file: &Path) -> Result<Self, TrustError> {
        let mut name = file.as_os_str().to_os_string();
        name.push(".lock");
        let path = PathBuf::from(name);
        if let Some(parent) = path.parent() {
            create_private_dir_all(parent).map_err(|source| TrustError::Lock {
                path: path.clone(),
                source,
            })?;
        }
        let since = Instant::now();
        loop {
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(TrustError::Lock { path, source }),
            }
            if since.elapsed() >= LOCK_WITHIN {
                return Err(TrustError::Locked { path });
            }
            if !is_stale(&path) || fs::remove_dir(&path).is_err() {
                std::thread::sleep(LOCK_RETRY);
            }
        }
    }
}

fn is_stale(lock: &Path) -> bool {
    let made = fs::metadata(lock).and_then(|lock| lock.modified());
    made.is_ok_and(|made| made.elapsed().is_ok_and(|age| age > LOCK_STALE))
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

/// A config directory the CLI hasn't made yet is its owner's alone.
fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn project<'a>(config: &'a Object, key: &str) -> Option<&'a Object> {
    config.get("projects")?.as_object()?.get(key)?.as_object()
}

fn existing_project_mut<'a>(config: &'a mut Object, key: &str) -> Option<&'a mut Object> {
    config
        .get_mut("projects")?
        .as_object_mut()?
        .get_mut(key)?
        .as_object_mut()
}

/// The project entry under `key`, made when missing.
fn project_mut<'a>(
    config: &'a mut Object,
    file: &Path,
    key: &str,
) -> Result<&'a mut Object, TrustError> {
    let projects = config
        .entry("projects")
        .or_insert_with(|| Value::Object(Object::new()))
        .as_object_mut()
        .ok_or_else(|| TrustError::Shape {
            path: file.to_path_buf(),
            key: "projects".to_owned(),
        })?;
    projects
        .entry(key)
        .or_insert_with(|| Value::Object(Object::new()))
        .as_object_mut()
        .ok_or_else(|| TrustError::Shape {
            path: file.to_path_buf(),
            key: format!("projects[{key}]"),
        })
}

fn flag(entry: Option<&Object>, key: &str) -> bool {
    entry
        .and_then(|entry| entry.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Set `key` to `value`; whether that changed anything. An existing key keeps
/// its place.
fn set_value(object: &mut Object, key: &str, value: Value) -> bool {
    if object.get(key) == Some(&value) {
        return false;
    }
    object.insert(key.to_owned(), value);
    true
}

fn names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn add_name(object: &mut Object, file: &Path, key: &str, name: &str) -> Result<bool, TrustError> {
    let list = object
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| TrustError::Shape {
            path: file.to_path_buf(),
            key: key.to_owned(),
        })?;
    if list.iter().any(|item| item.as_str() == Some(name)) {
        return Ok(false);
    }
    list.push(Value::String(name.to_owned()));
    Ok(true)
}

fn remove_name(object: &mut Object, key: &str, name: &str) -> bool {
    let Some(list) = object.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    let before = list.len();
    list.retain(|item| item.as_str() != Some(name));
    list.len() != before
}

fn user_settings(location: &Location) -> PathBuf {
    location.config_dir.join("settings.json")
}

fn project_settings(cwd: &Path) -> PathBuf {
    cwd.join(".claude").join("settings.json")
}

fn local_settings(cwd: &Path) -> PathBuf {
    cwd.join(".claude").join("settings.local.json")
}

// ---------------------------------------------------------------------------
// What the folder holds.
// ---------------------------------------------------------------------------

/// Trusted under its own key or a folder above it inside the same
/// repository. The home folder too: its answer is never recorded, but a
/// record that is there counts.
fn is_trusted(config: &Object, folder: &Folder) -> bool {
    folder
        .trust_keys
        .iter()
        .any(|key| flag(project(config, key), TRUST_KEY))
}

/// Trusted under its own key: only then are MCP answers kept.
fn explicitly_trusted(config: &Object, folder: &Folder) -> bool {
    flag(project(config, &folder.key), TRUST_KEY)
}

fn imports_answered(config: &Object, folder: &Folder) -> bool {
    let entry = project(config, &folder.key);
    flag(entry, IMPORTS_SHOWN_KEY) || flag(entry, IMPORTS_APPROVED_KEY)
}

fn imports_supported(host: &ClaudeTrustHost, launch: &ResolvedLaunch) -> bool {
    let (major, minor, patch) = EXTERNAL_IMPORTS_SINCE;
    match (host.cli_version)(launch) {
        Some(version) => version >= semver::Version::new(major, minor, patch),
        None => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct McpJsonServer {
    name: String,
    /// The `.mcp.json` that defines it.
    file: PathBuf,
}

/// The `.mcp.json` servers of every folder from below the filesystem root down
/// to `cwd`, a closer file redefining a farther one's server.
fn mcp_json_servers(cwd: &Path, boundary: Option<&Path>) -> Vec<McpJsonServer> {
    let dirs: Vec<&Path> = within(cwd, boundary)
        .filter(|dir| dir.parent().is_some())
        .collect();
    let mut servers: Vec<McpJsonServer> = Vec::new();
    for dir in dirs.into_iter().rev() {
        let file = dir.join(".mcp.json");
        let config = read_lenient(&file);
        let Some(Value::Object(defined)) = config.get("mcpServers") else {
            continue;
        };
        for name in defined.keys() {
            match servers.iter_mut().find(|server| &server.name == name) {
                Some(server) => server.file = file.clone(),
                None => servers.push(McpJsonServer {
                    name: name.clone(),
                    file: file.clone(),
                }),
            }
        }
    }
    servers
}

#[derive(Debug, Default)]
struct McpDecisions {
    enabled: HashSet<String>,
    disabled: HashSet<String>,
    enable_all: bool,
}

impl McpDecisions {
    fn absorb(&mut self, settings: &Object) {
        self.enabled.extend(names(settings.get(ENABLED_KEY)));
        self.disabled.extend(names(settings.get(DISABLED_KEY)));
        self.enable_all |= settings
            .get(ENABLE_ALL_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }

    /// A rejection wins over an approval.
    fn rejected(&self, name: &str) -> bool {
        self.disabled.contains(name)
    }

    fn decided(&self, name: &str) -> bool {
        self.rejected(name) || self.enable_all || self.enabled.contains(name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpChoice {
    YesAll,
    Yes,
    No,
}

/// Declining the card is "Continue without using this MCP server".
fn mcp_choice(answer: &TrustAnswer) -> Result<McpChoice, TrustError> {
    match &answer.answer {
        RequestAnswer::Decline { .. } => Ok(McpChoice::No),
        RequestAnswer::Option { option_id, .. } => match option_id.as_str() {
            OPTION_YES_ALL => Ok(McpChoice::YesAll),
            OPTION_YES => Ok(McpChoice::Yes),
            OPTION_NO => Ok(McpChoice::No),
            other => Err(TrustError::UnknownOption {
                subject: "MCP server",
                option: other.to_owned(),
            }),
        },
        _ => Err(TrustError::UnknownAnswer {
            subject: "MCP server",
        }),
    }
}

/// Whether a yes/no card was answered yes; declining is no.
fn accepted(answer: &TrustAnswer, subject: &'static str) -> Result<bool, TrustError> {
    match &answer.answer {
        RequestAnswer::Decline { .. } => Ok(false),
        RequestAnswer::Option { option_id, .. } => match option_id.as_str() {
            OPTION_YES => Ok(true),
            OPTION_NO => Ok(false),
            other => Err(TrustError::UnknownOption {
                subject,
                option: other.to_owned(),
            }),
        },
        _ => Err(TrustError::UnknownAnswer { subject }),
    }
}

fn find(answered: &[TrustAnswer], subject: ApprovalSubject) -> Option<&TrustAnswer> {
    answered.iter().find(|answer| answer.subject == subject)
}

fn answers_for(answered: &[TrustAnswer], subject: ApprovalSubject) -> Vec<&TrustAnswer> {
    answered
        .iter()
        .filter(|answer| answer.subject == subject)
        .collect()
}

struct McpState {
    servers: Vec<McpJsonServer>,
    decisions: McpDecisions,
    /// Answers are written (the folder is trusted under its own key).
    persists: bool,
}

fn mcp_state(
    host: &ClaudeTrustHost,
    location: &Location,
    folder: &Folder,
    config: &Object,
) -> McpState {
    let servers = mcp_json_servers(&folder.cwd, folder.boundary.as_deref());
    let mut decisions = McpDecisions::default();
    if !servers.is_empty() {
        if let Some(file) = &host.managed_settings_file {
            decisions.absorb(&read_lenient(file));
        }
        decisions.absorb(&read_lenient(&user_settings(location)));
        decisions.absorb(&read_lenient(&project_settings(&folder.cwd)));
        decisions.absorb(&read_lenient(&local_settings(&folder.store)));
        // The legacy overlay is one more layer: an approval left in it still
        // counts after the store forgets it (why the CLI won't copy the file
        // into new worktrees: "a stale, revocation-resurrecting legacy
        // overlay"), and a rejection anywhere wins, as across the other layers.
        if let Some(overlay) = folder.overlay() {
            decisions.absorb(&read_lenient(&local_settings(overlay)));
        }
        if let Some(entry) = project(config, &folder.key) {
            // Answers older CLIs kept in the project entry.
            decisions.absorb(entry);
        }
    }
    McpState {
        servers,
        decisions,
        persists: explicitly_trusted(config, folder),
    }
}

impl McpState {
    /// The servers no settings file decides, in `.mcp.json` order.
    fn undecided(&self) -> Vec<&McpJsonServer> {
        self.servers
            .iter()
            .filter(|server| !self.decisions.decided(&server.name))
            .collect()
    }

    /// The answers that hold for this session only, the n-th for the n-th
    /// undecided server; none where answers are written.
    fn session_answers<'a>(&self, answers: &'a [&'a TrustAnswer]) -> &'a [&'a TrustAnswer] {
        if self.persists {
            &[]
        } else {
            answers
        }
    }

    fn next_card(&self, answers: &[&TrustAnswer]) -> Option<&McpJsonServer> {
        let all_approved = answers
            .iter()
            .any(|answer| mcp_choice(answer).ok() == Some(McpChoice::YesAll));
        if all_approved {
            return None;
        }
        let skip = self.session_answers(answers).len();
        self.undecided().get(skip).copied()
    }

    fn to_disable(&self, answers: &[&TrustAnswer]) -> Vec<String> {
        let session = self.session_answers(answers);
        let mut undecided = 0;
        let mut approve_rest = false;
        let mut out = Vec::new();
        for server in &self.servers {
            if self.decisions.rejected(&server.name) {
                out.push(server.name.clone());
                continue;
            }
            if self.decisions.decided(&server.name) {
                continue;
            }
            let answer = session.get(undecided);
            undecided += 1;
            if approve_rest {
                continue;
            }
            match answer.map(|answer| mcp_choice(answer).unwrap_or(McpChoice::No)) {
                Some(McpChoice::YesAll) => approve_rest = true,
                Some(McpChoice::Yes) => {}
                Some(McpChoice::No) | None => out.push(server.name.clone()),
            }
        }
        out
    }
}

/// What a trusted folder would run, as the CLI's dialog names it.
fn folder_contents(folder: &Folder, servers: &[McpJsonServer]) -> Vec<String> {
    let cwd = folder.cwd.as_path();
    let mut files = vec![
        (".claude/settings.json".to_owned(), project_settings(cwd)),
        (
            if folder.overlay().is_some() {
                local_settings(&folder.store).display().to_string()
            } else {
                ".claude/settings.local.json".to_owned()
            },
            local_settings(&folder.store),
        ),
    ];
    if let Some(overlay) = folder.overlay() {
        files.push((
            ".claude/settings.local.json (legacy copy)".to_owned(),
            local_settings(overlay),
        ));
    }
    let mut out = Vec::new();
    for (label, file) in files {
        let settings = read_lenient(&file);
        if let Some(hooks) = settings
            .get("hooks")
            .and_then(Value::as_object)
            .filter(|hooks| !hooks.is_empty())
        {
            out.push(format!(
                "Hooks that run commands, declared in {label}: {}",
                listing(hooks.keys())
            ));
        }
        let helpers: Vec<&str> = HELPER_KEYS
            .iter()
            .copied()
            .filter(|key| settings.get(*key).is_some_and(|value| !value.is_null()))
            .collect();
        if !helpers.is_empty() {
            out.push(format!(
                "Commands run on the session's behalf (auth / header helpers), declared in \
                 {label}: {}",
                listing(helpers)
            ));
        }
        if let Some(env) = settings
            .get("env")
            .and_then(Value::as_object)
            .filter(|env| !env.is_empty())
        {
            out.push(format!(
                "Environment variables, declared in {label}: {}",
                listing(env.keys())
            ));
        }
        let permissions = settings.get("permissions");
        let allow = names(permissions.and_then(|permissions| permissions.get("allow")));
        if !allow.is_empty() {
            out.push(format!(
                "Pre-approved tools, declared in {label}: {}",
                listing(allow)
            ));
        }
        let dirs = names(
            permissions.and_then(|permissions| permissions.get("additionalDirectories")),
        );
        if !dirs.is_empty() {
            out.push(format!(
                "Access to more directories, declared in {label}: {}",
                listing(dirs)
            ));
        }
    }
    if !servers.is_empty() {
        out.push(format!(
            "MCP servers, declared in .mcp.json: {}",
            listing(servers.iter().map(|server| server.name.as_str()))
        ));
    }
    let dot_claude = cwd.join(".claude");
    let loaded: Vec<&str> = ["skills", "commands", "agents"]
        .into_iter()
        .filter(|kind| dot_claude.join(kind).is_dir())
        .collect();
    if !loaded.is_empty() {
        out.push(format!(
            "Skills, commands and agents that load and can run commands, in .claude/: {}",
            listing(loaded)
        ));
    }
    out
}

fn listing<I, S>(items: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = items
        .into_iter()
        .map(|item| item.as_ref().to_owned())
        .collect();
    if items.len() <= LISTED_AT_MOST {
        return items.join(", ");
    }
    format!(
        "{} and {} more",
        items[..LISTED_AT_MOST].join(", "),
        items.len() - LISTED_AT_MOST
    )
}

// ---------------------------------------------------------------------------
// External imports.
// ---------------------------------------------------------------------------

/// The `@path` imports of a memory file, outside code blocks and code spans.
fn import_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker));
        if let Some(marker) = marker {
            match fence {
                Some(open) if open == marker => fence = None,
                None => fence = Some(marker),
                Some(_) => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut in_code = false;
        let mut after_space = true;
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '`' {
                in_code = !in_code;
                after_space = false;
                i += 1;
                continue;
            }
            if c == '@' && after_space && !in_code {
                let mut path = String::new();
                let mut j = i + 1;
                while j < chars.len() {
                    match chars[j] {
                        '\\' if chars.get(j + 1) == Some(&' ') => {
                            path.push(' ');
                            j += 2;
                        }
                        ch if ch.is_whitespace() || ch == '`' => break,
                        ch => {
                            path.push(ch);
                            j += 1;
                        }
                    }
                }
                if let Some(path) = import_target(&path) {
                    out.push(path);
                }
                after_space = false;
                i = j;
                continue;
            }
            after_space = c.is_whitespace();
            i += 1;
        }
    }
    out
}

/// The path an `@` token names, without its `#fragment`, when it can be one.
fn import_target(raw: &str) -> Option<String> {
    let path = raw.split('#').next().unwrap_or_default();
    if path.is_empty() || path == "/" {
        return None;
    }
    let valid = path.starts_with("./")
        || path.starts_with("~/")
        || path.starts_with('/')
        || (!path.is_empty()
            && !path.starts_with('@')
            && !path.starts_with(&['#', '%', '^', '&', '*', '(', ')'][..]));
    valid.then(|| path.to_owned())
}

fn resolve_import(path: &str, base: &Path, home: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        return home.join(rest);
    }
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// A memory file's text: a regular file of bounded size that is UTF-8.
fn read_memory_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_MEMORY_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn rule_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            if depth > 0 {
                rule_files(&path, depth - 1, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
}

/// The files outside `cwd` that the folder's memory files import, in the
/// order they are found. The user's own memory (in the config dir) is not
/// the project's and is not scanned.
fn external_imports(cwd: &Path, location: &Location, boundary: Option<&Path>) -> Vec<PathBuf> {
    let user_dir = canonical(&location.config_dir);
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    for dir in within(cwd, boundary) {
        queue.push_back((dir.join("CLAUDE.md"), 0));
        queue.push_back((dir.join("CLAUDE.local.md"), 0));
        let dot_claude = dir.join(".claude");
        if canonical(&dot_claude) == user_dir {
            continue;
        }
        queue.push_back((dot_claude.join("CLAUDE.md"), 0));
        let mut rules = Vec::new();
        rule_files(&dot_claude.join("rules"), MAX_RULES_DEPTH, &mut rules);
        queue.extend(rules.into_iter().map(|file| (file, 0)));
    }
    let mut seen = HashSet::new();
    let mut external = Vec::new();
    while let Some((file, depth)) = queue.pop_front() {
        if seen.len() >= MAX_MEMORY_FILES {
            break;
        }
        let Some(text) = read_memory_file(&file) else {
            continue;
        };
        let file = canonical(&file);
        if !seen.insert(file.clone()) {
            continue;
        }
        if depth > 0 && !file.starts_with(cwd) && !external.contains(&file) {
            external.push(file.clone());
        }
        if depth >= MAX_IMPORT_DEPTH {
            continue;
        }
        let base = file.parent().map(Path::to_path_buf).unwrap_or_default();
        for path in import_paths(&text) {
            queue.push_back((resolve_import(&path, &base, &location.user_home), depth + 1));
        }
    }
    external
}

// ---------------------------------------------------------------------------
// The cards.
// ---------------------------------------------------------------------------

fn option(id: &str, label: &str, action: IntentAction, scope: IntentScope) -> ApprovalOption {
    ApprovalOption {
        option_id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    }
}

fn approval(
    request_id: String,
    subject: ApprovalSubject,
    title: String,
    detail: String,
    path: &Path,
    entries: Vec<String>,
    options: Vec<ApprovalOption>,
) -> Request {
    Request {
        request_id: RequestId::new(request_id),
        turn_id: None,
        item_id: None,
        response_route: ResponseRoute::NotResumable,
        outlives_turn: false,
        payload: RequestPayload::Approval {
            subject,
            title,
            detail: Some(detail),
            path: Some(path.to_string_lossy().into_owned()),
            entries,
            options,
        },
    }
}

fn trust_card(folder: &Folder, entries: Vec<String>) -> Request {
    let in_repo = folder.root != folder.cwd && !folder.is_home;
    let mut detail = vec![
        "Claude Code'll be able to read, edit, and execute files here. Files here can run \
         code and change settings without asking."
            .to_owned(),
    ];
    if folder.is_home {
        detail.push("This is your home folder, so Yes lasts for this session only.".to_owned());
    } else if in_repo {
        detail.push(format!(
            "This folder is part of the repository at: {}. Saying yes trusts that whole \
             repository, including anything added there later, and its settings can run \
             commands.",
            folder.root.display()
        ));
    }
    detail.push("Security guide: https://code.claude.com/docs/en/security".to_owned());
    let yes = if in_repo {
        "Yes, I trust this folder and its repository"
    } else {
        "Yes, I trust this folder"
    };
    let scope = if folder.is_home {
        IntentScope::Session
    } else {
        IntentScope::Always
    };
    approval(
        format!("trust:claude:{}", folder.key),
        ApprovalSubject::WorkspaceTrust,
        "Is this a directory you created or one you trust?".to_owned(),
        detail.join("\n\n"),
        &folder.cwd,
        entries,
        vec![
            option(OPTION_YES, yes, IntentAction::Allow, scope),
            option(OPTION_NO, "No, exit", IntentAction::Reject, IntentScope::Once),
        ],
    )
}

fn mcp_card(folder: &Folder, server: &McpJsonServer, persists: bool) -> Request {
    let mut detail = "MCP servers may execute code or access system resources. All tool calls \
                      require approval. Learn more in the MCP documentation: \
                      https://code.claude.com/docs/en/mcp"
        .to_owned();
    if !persists {
        detail.push_str(
            "\n\nYour MCP server choices apply to this session only (workspace not explicitly \
             trusted).",
        );
    }
    let scope = if persists {
        IntentScope::Always
    } else {
        IntentScope::Session
    };
    approval(
        format!("trust:claude:mcp:{}:{}", folder.key, server.name),
        ApprovalSubject::McpServers,
        format!("New MCP server found in this project: {}", server.name),
        detail,
        &server.file,
        vec![server.name.clone()],
        vec![
            option(
                OPTION_YES_ALL,
                "Use this and all future MCP servers in this project",
                IntentAction::Allow,
                scope,
            ),
            option(OPTION_YES, "Use this MCP server", IntentAction::Allow, scope),
            option(
                OPTION_NO,
                "Continue without using this MCP server",
                IntentAction::Reject,
                scope,
            ),
        ],
    )
}

fn imports_card(folder: &Folder, imports: &[PathBuf]) -> Request {
    approval(
        format!("trust:claude:imports:{}", folder.key),
        ApprovalSubject::ExternalImports,
        "Allow external CLAUDE.md file imports?".to_owned(),
        "This project's CLAUDE.md or .claude/rules imports files outside the current working \
         directory. Never allow this for third-party repositories.\n\nImportant: Only use \
         Claude Code with files you trust. Accessing untrusted files may pose security risks"
            .to_owned(),
        &folder.cwd,
        imports
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        vec![
            option(
                OPTION_YES,
                "Yes, allow external imports",
                IntentAction::Allow,
                IntentScope::Always,
            ),
            option(
                OPTION_NO,
                "No, disable external imports",
                IntentAction::Reject,
                IntentScope::Always,
            ),
        ],
    )
}

// ---------------------------------------------------------------------------
// The store's operations.
// ---------------------------------------------------------------------------

fn pending_card(
    host: &ClaudeTrustHost,
    launch: &ResolvedLaunch,
    cwd: &Path,
    answered: &[TrustAnswer],
) -> Result<Option<Request>, TrustError> {
    let folder = resolve_folder(host, launch, cwd)?;
    if is_temporary_chat(host, &folder) {
        return Ok(None);
    }
    let location = locate(host, launch)?;
    let config = read_lenient(&location.config_file);

    match find(answered, ApprovalSubject::WorkspaceTrust) {
        // Declined: the session doesn't start, so nothing more is asked.
        Some(answer) if !accepted(answer, "workspace trust").unwrap_or(false) => return Ok(None),
        Some(_) => {}
        None if !is_trusted(&config, &folder) => {
            let servers = mcp_json_servers(&folder.cwd, folder.boundary.as_deref());
            return Ok(Some(trust_card(
                &folder,
                folder_contents(&folder, &servers),
            )));
        }
        None => {}
    }

    let mcp = mcp_state(host, &location, &folder, &config);
    if let Some(server) = mcp.next_card(&answers_for(answered, ApprovalSubject::McpServers)) {
        return Ok(Some(mcp_card(&folder, server, mcp.persists)));
    }

    if find(answered, ApprovalSubject::ExternalImports).is_none()
        && imports_supported(host, launch)
        && !imports_answered(&config, &folder)
    {
        let imports = external_imports(&folder.cwd, &location, folder.boundary.as_deref());
        if !imports.is_empty() {
            return Ok(Some(imports_card(&folder, &imports)));
        }
    }
    Ok(None)
}

fn record(
    host: &ClaudeTrustHost,
    launch: &ResolvedLaunch,
    cwd: &Path,
    answer: &TrustAnswer,
) -> Result<(), TrustError> {
    let folder = resolve_folder(host, launch, cwd)?;
    if is_temporary_chat(host, &folder) {
        return Ok(());
    }
    let location = locate(host, launch)?;
    let file = &location.config_file;
    match answer.subject {
        ApprovalSubject::WorkspaceTrust => {
            // "No, exit" writes nothing, and the home folder's answer holds for
            // the session only.
            if !accepted(answer, "workspace trust")? || folder.is_home {
                return Ok(());
            }
            edit_global_config(file, |config| {
                let entry = project_mut(config, file, &folder.key)?;
                Ok(set_value(entry, TRUST_KEY, Value::Bool(true)))
            })
        }
        ApprovalSubject::McpServers => {
            let choice = mcp_choice(answer)?;
            let config = read_lenient(file);
            let mcp = mcp_state(host, &location, &folder, &config);
            if !mcp.persists {
                return Ok(());
            }
            let Some(server) = mcp.undecided().first().map(|server| server.name.clone()) else {
                return Ok(());
            };
            let settings_file = local_settings(&folder.store);
            edit_object(&settings_file, |settings| {
                let list_key = match choice {
                    McpChoice::No => DISABLED_KEY,
                    McpChoice::Yes | McpChoice::YesAll => ENABLED_KEY,
                };
                let mut changed = add_name(settings, &settings_file, list_key, &server)?;
                if choice == McpChoice::YesAll {
                    changed |= set_value(settings, ENABLE_ALL_KEY, Value::Bool(true));
                }
                Ok(changed)
            })?;
            // A store at the root is a project `.claude.json` names; one that
            // stayed at a session folder is found again through the index.
            if folder.store != folder.root {
                note_answer_folder(host, &location, &folder.store);
            }
            Ok(())
        }
        ApprovalSubject::ExternalImports => {
            let approved = accepted(answer, "external imports")?;
            edit_global_config(file, |config| {
                let entry = project_mut(config, file, &folder.key)?;
                let answer_changed = set_value(entry, IMPORTS_APPROVED_KEY, Value::Bool(approved));
                let shown_changed = set_value(entry, IMPORTS_SHOWN_KEY, Value::Bool(true));
                Ok(answer_changed | shown_changed)
            })
        }
        _ => Ok(()),
    }
}

/// Serializes this process's updates of the answer-folder index; the
/// `<index>.lock` directory serializes them with other Codeg runtimes sharing
/// the data dir.
static ANSWER_FOLDERS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Remember that the consent store of the instance whose global config is
/// `location`'s stayed at the session folder `folder`. The answer is saved
/// either way; an index that can't be updated only costs the listing that
/// folder.
fn note_answer_folder(host: &ClaudeTrustHost, location: &Location, folder: &Path) {
    let Some(index_file) = &host.answer_folders_file else {
        return;
    };
    let _serialized = ANSWER_FOLDERS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let config_key = location.config_file.to_string_lossy().into_owned();
    let folder = trust_key(folder);
    let indexed = ConfigLock::acquire(index_file).and_then(|_lock| {
        edit_object(index_file, |index| {
            add_name(index, index_file, &config_key, &folder)
        })
    });
    if let Err(error) = indexed {
        tracing::warn!(target: "codeg_lib::trust::claude",
            %error,
            "Claude trust: the folder of an MCP answer was not indexed; it is saved but not listed"
        );
    }
}

/// The session folders the index names for the instance.
fn indexed_folders(host: &ClaudeTrustHost, location: &Location) -> Vec<String> {
    let Some(index_file) = &host.answer_folders_file else {
        return Vec::new();
    };
    let config_key = location.config_file.to_string_lossy();
    names(read_lenient(index_file).get(&*config_key))
}

/// The folders whose `.claude/settings.local.json` may hold MCP answers of
/// the instance: the stores of every project in its global config, and the
/// session folders the store stayed at when Codeg wrote answers.
fn answer_folders(indexed: &[String], projects: &Object) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for folder in projects.keys().chain(indexed) {
        if !out.contains(folder) {
            out.push(folder.clone());
        }
    }
    out
}

fn trust_record(
    path: &str,
    subject: ApprovalSubject,
    value: &str,
    detail: Option<String>,
) -> TrustRecord {
    TrustRecord {
        path: path.to_owned(),
        subject,
        value: value.to_owned(),
        detail,
    }
}

/// The MCP answers in one settings object (or a legacy project entry).
fn push_mcp_records(out: &mut Vec<TrustRecord>, key: &str, settings: &Object) {
    for list in [ENABLED_KEY, DISABLED_KEY] {
        for name in names(settings.get(list)) {
            let entry = trust_record(key, ApprovalSubject::McpServers, list, Some(name));
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    if flag(Some(settings), ENABLE_ALL_KEY) {
        let entry = trust_record(key, ApprovalSubject::McpServers, ENABLE_ALL_KEY, None);
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
}

fn list(host: &ClaudeTrustHost, launch: &ResolvedLaunch) -> Result<Vec<TrustRecord>, TrustError> {
    let location = locate(host, launch)?;
    let config = read_object(&location.config_file)?
        .map(|(config, _)| config)
        .unwrap_or_default();
    let mut out = Vec::new();
    // No `projects` yet: nothing trusted, but answers may still sit in the
    // session folders the index names.
    let no_projects = Object::new();
    let projects = config
        .get("projects")
        .and_then(Value::as_object)
        .unwrap_or(&no_projects);
    for (key, entry) in projects {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        if flag(Some(entry), TRUST_KEY) {
            out.push(trust_record(key, ApprovalSubject::WorkspaceTrust, "true", None));
        }
        if flag(Some(entry), IMPORTS_SHOWN_KEY) || flag(Some(entry), IMPORTS_APPROVED_KEY) {
            let approved = flag(Some(entry), IMPORTS_APPROVED_KEY).to_string();
            out.push(trust_record(
                key,
                ApprovalSubject::ExternalImports,
                &approved,
                None,
            ));
        }
        push_mcp_records(&mut out, key, entry);
    }
    // MCP answers live in the consent store: a project root's, or a session
    // folder's where the store stayed there. A record's path is the folder
    // holding the file.
    let indexed = indexed_folders(host, &location);
    for folder in answer_folders(&indexed, projects) {
        if let Ok(Some((settings, _))) = read_object(&local_settings(Path::new(&folder))) {
            push_mcp_records(&mut out, &folder, &settings);
        }
    }
    Ok(out)
}

/// Forget one server's answer (or "all future servers" when `name` is
/// `None`); whether anything changed.
fn forget_mcp(settings: &mut Object, name: Option<&str>) -> bool {
    match name {
        Some(name) => {
            let enabled = remove_name(settings, ENABLED_KEY, name);
            let disabled = remove_name(settings, DISABLED_KEY, name);
            enabled | disabled
        }
        None => settings.shift_remove(ENABLE_ALL_KEY).is_some(),
    }
}

fn revoke(
    host: &ClaudeTrustHost,
    launch: &ResolvedLaunch,
    entry: &TrustRecord,
) -> Result<(), TrustError> {
    let location = locate(host, launch)?;
    let file = &location.config_file;
    let key = entry.path.as_str();
    match entry.subject {
        ApprovalSubject::WorkspaceTrust => edit_global_config(file, |config| {
            Ok(match existing_project_mut(config, key) {
                Some(project) if project.contains_key(TRUST_KEY) => {
                    set_value(project, TRUST_KEY, Value::Bool(false))
                }
                _ => false,
            })
        }),
        ApprovalSubject::ExternalImports => edit_global_config(file, |config| {
            let Some(project) = existing_project_mut(config, key) else {
                return Ok(false);
            };
            let mut changed = false;
            for flag_key in [IMPORTS_APPROVED_KEY, IMPORTS_SHOWN_KEY] {
                if project.contains_key(flag_key) {
                    changed |= set_value(project, flag_key, Value::Bool(false));
                }
            }
            Ok(changed)
        }),
        ApprovalSubject::McpServers => {
            let name = entry.detail.as_deref();
            let legacy_answered = read_lenient(file)
                .get("projects")
                .and_then(|projects| projects.get(key))
                .and_then(Value::as_object)
                .is_some_and(|project| forget_mcp(&mut project.clone(), name));
            if legacy_answered {
                edit_global_config(file, |config| {
                    Ok(existing_project_mut(config, key)
                        .is_some_and(|project| forget_mcp(project, name)))
                })?;
            }
            // The store itself, then every legacy overlay Codeg knows of over
            // it (an indexed session folder in the same repository): an
            // approval left there would bring the answer back. The home folder
            // is the store of no other folder: what the folders of a home
            // checkout hold are answers of their own.
            let is_home =
                child_home(host, launch).is_some_and(|home| trust_key(&canonical(&home)) == key);
            let boundary = host.scan_boundary.as_deref().map(canonical);
            let overlays = indexed_folders(host, &location)
                .into_iter()
                .filter(|folder| !is_home && folder != key)
                .filter(|folder| {
                    git_trust_root(Path::new(folder), boundary.as_deref())
                        .is_some_and(|root| trust_key(&root) == key)
                });
            for folder in std::iter::once(key.to_owned()).chain(overlays) {
                let settings_file = local_settings(Path::new(&folder));
                if fs::metadata(&settings_file).is_ok() {
                    edit_object(&settings_file, |settings| Ok(forget_mcp(settings, name)))?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;

    /// A fixture machine under a temporary directory: `home/` is the home
    /// directory, nothing reads the real one.
    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("tempdir");
            let root = canonical(tmp.path());
            let home = root.join("home");
            fs::create_dir_all(home.join(".claude")).expect("home");
            Self {
                _tmp: tmp,
                root,
                home,
            }
        }

        fn host(&self, version: Option<semver::Version>) -> ClaudeTrustHost {
            ClaudeTrustHost {
                home_dir: Some(self.home.clone()),
                inherited_env: BTreeMap::new(),
                chat_sessions_dir: Some(self.root.join("data").join(CHAT_SESSIONS_DIR)),
                managed_settings_file: None,
                answer_folders_file: Some(self.root.join("data").join(ANSWER_FOLDERS_FILE)),
                // Nothing above the fixture is read, wherever the temp dir is.
                scan_boundary: Some(self.root.clone()),
                // Everything in the fixture is "ours", on every platform; a
                // missing entry can't be checked, as with the real check.
                owner_check: Some(Arc::new(|path: &Path| {
                    fs::symlink_metadata(path).map(|_| true)
                })),
                cli_version: Arc::new(move |_: &ResolvedLaunch| version.clone()),
            }
        }

        fn store(&self) -> ClaudeTrustStore {
            ClaudeTrustStore::new(self.host(None))
        }

        /// The default instance: `CLAUDE_CONFIG_DIR` unset, its home entry the
        /// directory the CLI uses.
        fn launch(&self) -> ResolvedLaunch {
            launch_with(&[], &self.home.join(".claude"))
        }

        fn dir(&self, rel: &str) -> PathBuf {
            let dir = self.root.join(rel);
            fs::create_dir_all(&dir).expect("dir");
            dir
        }

        fn config_file(&self) -> PathBuf {
            self.home.join(".claude.json")
        }

        fn config(&self) -> Value {
            read_json(&self.config_file())
        }

        /// A checkout at `main` with a linked worktree at `worktree`, laid
        /// out as git does: `<worktree>/.git` points at
        /// `<main>/.git/worktrees/<name>`, which points back.
        fn linked_worktree(&self, main: &str, worktree: &str) -> (PathBuf, PathBuf) {
            let main = self.dir(main);
            fs::create_dir_all(main.join(".git/objects")).unwrap();
            write(&main.join(".git/HEAD"), "ref: refs/heads/main\n");
            let worktree = self.dir(worktree);
            let name = worktree.file_name().unwrap().to_owned();
            let private = main.join(".git").join("worktrees").join(name);
            fs::create_dir_all(&private).unwrap();
            write(&private.join("commondir"), "../..\n");
            write(
                &worktree.join(".git"),
                &format!("gitdir: {}\n", private.display()),
            );
            write(
                &private.join("gitdir"),
                &format!("{}\n", worktree.join(".git").display()),
            );
            (main, worktree)
        }
    }

    fn launch_with(env: &[(&str, &str)], config_dir: &Path) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("claude"),
            args: Vec::new(),
            env_set: env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(CONFIG_DIR_VAR.to_owned(), config_dir.to_path_buf())]),
            credential_binding: CredentialBinding::new("claude:fixture"),
            provider_binding: None,
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        fs::write(path, text).expect("write");
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).expect("read")).expect("json")
    }

    fn answer(subject: ApprovalSubject, option_id: &str) -> TrustAnswer {
        TrustAnswer {
            subject,
            answer: RequestAnswer::Option {
                option_id: option_id.to_owned(),
                feedback: None,
            },
        }
    }

    /// The card's subject, entries and path.
    fn card(request: &Request) -> (ApprovalSubject, Vec<String>, String) {
        match &request.payload {
            RequestPayload::Approval {
                subject,
                entries,
                path,
                ..
            } => (*subject, entries.clone(), path.clone().unwrap_or_default()),
            other => panic!("not an approval: {other:?}"),
        }
    }

    fn option_ids(request: &Request) -> Vec<String> {
        match &request.payload {
            RequestPayload::Approval { options, .. } => {
                options.iter().map(|option| option.option_id.clone()).collect()
            }
            other => panic!("not an approval: {other:?}"),
        }
    }

    fn key(path: &Path) -> String {
        trust_key(path)
    }

    #[tokio::test]
    async fn the_default_instance_keeps_its_config_beside_the_home() {
        let fx = Fixture::new();
        let file = fx.store().global_config_file(&fx.launch()).await.unwrap();
        assert_eq!(file, fx.home.join(".claude.json"));
    }

    #[tokio::test]
    async fn claude_config_dir_moves_the_config_into_it() {
        let fx = Fixture::new();
        let config_dir = fx.dir("accounts/work");
        let dir = config_dir.to_str().unwrap();

        // Set by the launch.
        let launch = launch_with(&[(CONFIG_DIR_VAR, dir)], &config_dir);
        let file = fx.store().global_config_file(&launch).await.unwrap();
        assert_eq!(file, config_dir.join(".claude.json"));

        // Inherited from Codeg's environment.
        let mut host = fx.host(None);
        host.inherited_env
            .insert(CONFIG_DIR_VAR.to_owned(), dir.to_owned());
        let store = ClaudeTrustStore::new(host);
        let file = store.global_config_file(&launch_with(&[], &config_dir)).await.unwrap();
        assert_eq!(file, config_dir.join(".claude.json"));

        // Inherited but removed by the launch: back beside the home.
        let mut removed = launch_with(&[], &fx.home.join(".claude"));
        removed.env_remove.push(CONFIG_DIR_VAR.to_owned());
        let file = store.global_config_file(&removed).await.unwrap();
        assert_eq!(file, fx.home.join(".claude.json"));

        // A custom OAuth URL renames the file.
        let launch = launch_with(
            &[(CONFIG_DIR_VAR, dir), (CUSTOM_OAUTH_VAR, "https://sso.example")],
            &config_dir,
        );
        let file = fx.store().global_config_file(&launch).await.unwrap();
        assert_eq!(file, config_dir.join(".claude-custom-oauth.json"));
    }

    #[tokio::test]
    async fn a_valid_legacy_config_json_takes_precedence() {
        let fx = Fixture::new();
        let config_dir = fx.dir("accounts/legacy");
        let dir = config_dir.to_str().unwrap();
        let launch = launch_with(&[(CONFIG_DIR_VAR, dir)], &config_dir);
        let store = fx.store();
        let legacy = config_dir.join(".config.json");
        let primary = config_dir.join(".claude.json");

        write(&legacy, "{\"projects\":{}}");
        assert_eq!(store.global_config_file(&launch).await.unwrap(), legacy);

        // An empty legacy file stands in only while the primary one is missing.
        write(&legacy, "");
        assert_eq!(store.global_config_file(&launch).await.unwrap(), legacy);
        write(&primary, "{}");
        assert_eq!(store.global_config_file(&launch).await.unwrap(), primary);

        // The default instance reads `~/.claude/.config.json` too.
        write(&fx.home.join(".claude").join(".config.json"), "{}");
        assert_eq!(
            store.global_config_file(&fx.launch()).await.unwrap(),
            fx.home.join(".claude").join(".config.json")
        );
    }

    #[tokio::test]
    async fn trust_keys_on_the_git_root() {
        let fx = Fixture::new();
        let repo = fx.dir("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let sub = repo.join("src").join("deep");
        fs::create_dir_all(&sub).unwrap();
        let store = fx.store();
        let launch = fx.launch();

        let request = store.pending_card(&launch, &sub, &[]).await.unwrap().unwrap();
        let (subject, _, path) = card(&request);
        assert_eq!(subject, ApprovalSubject::WorkspaceTrust);
        assert_eq!(path, sub.to_string_lossy());
        assert_eq!(option_ids(&request), [OPTION_YES, OPTION_NO]);

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &sub, &yes).await.unwrap();
        let config = fx.config();
        assert_eq!(config["projects"][key(&repo)][TRUST_KEY], Value::Bool(true));
        assert!(config["projects"].get(key(&sub)).is_none());

        // The whole repository is trusted now.
        let other = fx.dir("repo/docs");
        assert!(store.pending_card(&launch, &other, &[]).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_worktree_uses_its_main_checkout() {
        let fx = Fixture::new();
        let (main, worktree) = fx.linked_worktree("main", "wt");
        let store = fx.store();
        let launch = fx.launch();

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &worktree, &yes).await.unwrap();
        let config = fx.config();
        assert_eq!(config["projects"][key(&main)][TRUST_KEY], Value::Bool(true));
        assert!(config["projects"].get(key(&worktree)).is_none());

        // The main checkout, and every other worktree of it, needs no card.
        assert!(store.pending_card(&launch, &main, &[]).await.unwrap().is_none());
        assert!(store.pending_card(&launch, &worktree, &[]).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_copied_worktree_is_keyed_on_itself() {
        let fx = Fixture::new();
        let (main, worktree) = fx.linked_worktree("main", "wt");
        // A copy keeps the `.git` pointer, but the backlink names the original.
        let copy = fx.dir("copy");
        fs::copy(worktree.join(".git"), copy.join(".git")).unwrap();
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&main): {TRUST_KEY: true}}}).to_string(),
        );
        let store = fx.store();
        let launch = fx.launch();

        let request = store.pending_card(&launch, &copy, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).0, ApprovalSubject::WorkspaceTrust);
        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &copy, &yes).await.unwrap();
        assert_eq!(fx.config()["projects"][key(&copy)][TRUST_KEY], Value::Bool(true));
    }

    #[tokio::test]
    async fn trust_never_crosses_into_another_repository() {
        let fx = Fixture::new();
        let outer = fx.dir("outer");
        fs::create_dir_all(outer.join(".git")).unwrap();
        let nested = fx.dir("outer/vendor/lib");
        fs::create_dir_all(nested.join(".git")).unwrap();
        let submodule = fx.dir("outer/modules/sub");
        write(&submodule.join(".git"), "gitdir: ../../.git/modules/sub\n");
        let plain = fx.dir("outer/docs/guide");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&outer): {TRUST_KEY: true}}}).to_string(),
        );
        let store = fx.store();
        let launch = fx.launch();

        // A folder of the trusted repository needs no card …
        assert!(store.pending_card(&launch, &plain, &[]).await.unwrap().is_none());
        // … a nested repository and a submodule are asked on their own.
        for folder in [&nested, &submodule] {
            let request = store.pending_card(&launch, folder, &[]).await.unwrap().unwrap();
            assert_eq!(card(&request).0, ApprovalSubject::WorkspaceTrust);
        }
    }

    #[tokio::test]
    async fn a_home_folder_that_is_a_checkout_is_never_saved() {
        let fx = Fixture::new();
        fs::create_dir_all(fx.home.join(".git")).unwrap();
        let folder = fx.home.join("notes");
        fs::create_dir_all(&folder).unwrap();
        write(&folder.join(".mcp.json"), r#"{"mcpServers":{"alpha":{}}}"#);
        let store = fx.store();
        let launch = fx.launch();

        let request = store.pending_card(&launch, &folder, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).0, ApprovalSubject::WorkspaceTrust);
        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &folder, &yes).await.unwrap();
        assert!(!fx.config_file().exists());

        // The MCP answer holds for the session only, too.
        let request = store
            .pending_card(&launch, &folder, std::slice::from_ref(&yes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card(&request).0, ApprovalSubject::McpServers);
        let use_it = answer(ApprovalSubject::McpServers, OPTION_YES);
        store.record(&launch, &folder, &use_it).await.unwrap();
        assert!(!folder.join(".claude").exists());
    }

    #[tokio::test]
    async fn the_home_folders_answer_is_never_saved_but_a_record_counts() {
        let fx = Fixture::new();
        let store = fx.store();
        let launch = fx.launch();

        let request = store.pending_card(&launch, &fx.home, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).0, ApprovalSubject::WorkspaceTrust);

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &fx.home, &yes).await.unwrap();
        assert!(!fx.config_file().exists());

        // Asked again at the next start; this session's answer covers it.
        assert!(store.pending_card(&launch, &fx.home, &[]).await.unwrap().is_some());
        assert!(store
            .pending_card(&launch, &fx.home, &[yes])
            .await
            .unwrap()
            .is_none());

        // `false` is no record; a hand-made `true` counts, as in the CLI,
        // until it is revoked.
        let record = |trusted: bool| {
            write(
                &fx.config_file(),
                &serde_json::json!({"projects": {key(&fx.home): {TRUST_KEY: trusted}}})
                    .to_string(),
            );
        };
        record(false);
        assert!(store.pending_card(&launch, &fx.home, &[]).await.unwrap().is_some());
        record(true);
        assert!(store.pending_card(&launch, &fx.home, &[]).await.unwrap().is_none());
        let listed = store.list(&launch).await.unwrap();
        assert_eq!(listed.len(), 1);
        store.revoke(&launch, &listed[0]).await.unwrap();
        assert!(store.pending_card(&launch, &fx.home, &[]).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_recorded_home_folder_keeps_mcp_answers_in_the_session_folder() {
        for case in ["home", "subfolder", "worktree"] {
            let fx = Fixture::new();
            let folder = match case {
                "subfolder" => {
                    fs::create_dir_all(fx.home.join(".git")).unwrap();
                    fx.dir("home/notes")
                }
                "worktree" => fx.linked_worktree("home", "worktree").1,
                _ => fx.home.clone(),
            };
            let checkout = case != "home";
            write(&folder.join(".mcp.json"), r#"{"mcpServers":{"alpha":{}}}"#);
            write(
                &fx.config_file(),
                &serde_json::json!({"projects": {key(&fx.home): {TRUST_KEY: true}}}).to_string(),
            );
            let home_local = fx.home.join(".claude/settings.local.json");
            if checkout {
                // The home folder's own file decides nothing for a folder in it.
                write(&home_local, r#"{"enabledMcpjsonServers":["alpha"]}"#);
            }
            let store = fx.store();
            let launch = fx.launch();

            let request = store.pending_card(&launch, &folder, &[]).await.unwrap().unwrap();
            assert_eq!(card(&request).0, ApprovalSubject::McpServers);
            let no = answer(ApprovalSubject::McpServers, OPTION_NO);
            store.record(&launch, &folder, &no).await.unwrap();

            let local = read_json(&folder.join(".claude/settings.local.json"));
            assert_eq!(local[DISABLED_KEY], serde_json::json!(["alpha"]));
            if checkout {
                assert!(read_json(&home_local).get(DISABLED_KEY).is_none());
            }
            // Not asked again at the next start, and the answer holds.
            assert!(store.pending_card(&launch, &folder, &[]).await.unwrap().is_none());
            assert_eq!(
                store
                    .mcpjson_servers_to_disable(&launch, &folder, &[])
                    .await
                    .unwrap(),
                ["alpha"]
            );

            if checkout {
                // Revoking the home folder's own answer leaves this one.
                let homes = mcp_record(&fx.home, ENABLED_KEY, "alpha");
                assert!(store.list(&launch).await.unwrap().contains(&homes));
                store.revoke(&launch, &homes).await.unwrap();
                assert_eq!(read_json(&home_local)[ENABLED_KEY], serde_json::json!([]));
                let local = read_json(&folder.join(".claude/settings.local.json"));
                assert_eq!(local[DISABLED_KEY], serde_json::json!(["alpha"]));
            }

            // Listed under the folder that holds it, and revocable.
            let mcp = mcp_record(&folder, DISABLED_KEY, "alpha");
            assert!(store.list(&launch).await.unwrap().contains(&mcp));
            store.revoke(&launch, &mcp).await.unwrap();
            assert!(store.pending_card(&launch, &folder, &[]).await.unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn declining_trust_ends_the_questions_and_writes_nothing() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(&folder.join(".mcp.json"), r#"{"mcpServers":{"db":{"command":"db"}}}"#);
        let store = fx.store();
        let launch = fx.launch();

        let no = answer(ApprovalSubject::WorkspaceTrust, OPTION_NO);
        store.record(&launch, &folder, &no).await.unwrap();
        assert!(!fx.config_file().exists());
        assert!(store.pending_card(&launch, &folder, &[no]).await.unwrap().is_none());

        let declined = TrustAnswer {
            subject: ApprovalSubject::WorkspaceTrust,
            answer: RequestAnswer::Decline { feedback: None },
        };
        assert!(store
            .pending_card(&launch, &folder, &[declined])
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn the_trust_card_lists_what_the_folder_would_run() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(
            &folder.join(".claude/settings.json"),
            r#"{"hooks":{"PreToolUse":[]},"apiKeyHelper":"./key.sh",
                "env":{"TOKEN_URL":"x"},"permissions":{"allow":["Bash(make:*)"]}}"#,
        );
        write(&folder.join(".mcp.json"), r#"{"mcpServers":{"db":{"command":"db"}}}"#);
        fs::create_dir_all(folder.join(".claude/skills")).unwrap();

        let request = fx
            .store()
            .pending_card(&fx.launch(), &folder, &[])
            .await
            .unwrap()
            .unwrap();
        let (_, entries, _) = card(&request);
        assert_eq!(
            entries,
            [
                "Hooks that run commands, declared in .claude/settings.json: PreToolUse",
                "Commands run on the session's behalf (auth / header helpers), declared in \
                 .claude/settings.json: apiKeyHelper",
                "Environment variables, declared in .claude/settings.json: TOKEN_URL",
                "Pre-approved tools, declared in .claude/settings.json: Bash(make:*)",
                "MCP servers, declared in .mcp.json: db",
                "Skills, commands and agents that load and can run commands, in .claude/: skills",
            ]
        );
    }

    #[tokio::test]
    async fn cards_come_in_order_and_answers_land_where_the_cli_keeps_them() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        fs::create_dir_all(folder.join(".git")).unwrap();
        write(
            &folder.join(".mcp.json"),
            r#"{"mcpServers":{"alpha":{"command":"a"},"beta":{"command":"b"}}}"#,
        );
        let outside = fx.dir("shared");
        write(&outside.join("notes.md"), "shared notes");
        write(&outside.join("fenced.md"), "never read");
        write(&outside.join("span.md"), "never read");
        write(&folder.join("inside.md"), "inside");
        write(
            &folder.join("CLAUDE.md"),
            "See @../shared/notes.md and @./inside.md\n```\n@../shared/fenced.md\n```\n\
             and `@../shared/span.md`\n",
        );
        let store = fx.store();
        let launch = fx.launch();
        let mut answered = Vec::new();

        let next = |answered: Vec<TrustAnswer>| {
            let (store, launch, folder) = (store.clone(), launch.clone(), folder.clone());
            async move { store.pending_card(&launch, &folder, &answered).await.unwrap() }
        };

        let trust = next(answered.clone()).await.unwrap();
        assert_eq!(card(&trust).0, ApprovalSubject::WorkspaceTrust);
        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &folder, &yes).await.unwrap();
        answered.push(yes);

        let alpha = next(answered.clone()).await.unwrap();
        assert_eq!(card(&alpha).0, ApprovalSubject::McpServers);
        assert_eq!(card(&alpha).1, ["alpha"]);
        assert_eq!(card(&alpha).2, folder.join(".mcp.json").to_string_lossy());
        assert_eq!(option_ids(&alpha), [OPTION_YES_ALL, OPTION_YES, OPTION_NO]);
        let use_alpha = answer(ApprovalSubject::McpServers, OPTION_YES);
        store.record(&launch, &folder, &use_alpha).await.unwrap();
        answered.push(use_alpha);

        let beta = next(answered.clone()).await.unwrap();
        assert_eq!(card(&beta).1, ["beta"]);
        let skip_beta = answer(ApprovalSubject::McpServers, OPTION_NO);
        store.record(&launch, &folder, &skip_beta).await.unwrap();
        answered.push(skip_beta);

        let imports = next(answered.clone()).await.unwrap();
        let (subject, entries, _) = card(&imports);
        assert_eq!(subject, ApprovalSubject::ExternalImports);
        assert_eq!(entries, [outside.join("notes.md").to_string_lossy()]);
        let allow = answer(ApprovalSubject::ExternalImports, OPTION_YES);
        store.record(&launch, &folder, &allow).await.unwrap();
        answered.push(allow);

        assert!(next(answered.clone()).await.is_none());
        // Everything is on disk, so a fresh start asks nothing.
        assert!(next(Vec::new()).await.is_none());

        let local = read_json(&folder.join(".claude/settings.local.json"));
        assert_eq!(local[ENABLED_KEY], serde_json::json!(["alpha"]));
        assert_eq!(local[DISABLED_KEY], serde_json::json!(["beta"]));
        let entry = &fx.config()["projects"][key(&folder)];
        assert_eq!(entry[TRUST_KEY], Value::Bool(true));
        assert_eq!(entry[IMPORTS_APPROVED_KEY], Value::Bool(true));
        assert_eq!(entry[IMPORTS_SHOWN_KEY], Value::Bool(true));
        assert_eq!(
            store
                .mcpjson_servers_to_disable(&launch, &folder, &[])
                .await
                .unwrap(),
            ["beta"]
        );
    }

    #[tokio::test]
    async fn answered_subjects_are_skipped_without_reading_the_disk_again() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(&folder.join("CLAUDE.md"), "@../elsewhere.md\n");
        write(&fx.root.join("elsewhere.md"), "outside");
        let store = fx.store();
        let launch = fx.launch();

        let answered = [
            answer(ApprovalSubject::WorkspaceTrust, OPTION_YES),
            answer(ApprovalSubject::ExternalImports, OPTION_NO),
        ];
        assert!(store
            .pending_card(&launch, &folder, &answered)
            .await
            .unwrap()
            .is_none());
        let request = store
            .pending_card(&launch, &folder, &answered[..1])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card(&request).0, ApprovalSubject::ExternalImports);
    }

    #[tokio::test]
    async fn mcp_servers_the_settings_decide_get_no_card() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&folder): {TRUST_KEY: true}}}).to_string(),
        );
        write(
            &folder.join(".mcp.json"),
            r#"{"mcpServers":{"alpha":{},"beta":{},"gamma":{}}}"#,
        );
        write(
            &folder.join(".claude/settings.local.json"),
            r#"{"enabledMcpjsonServers":["alpha"]}"#,
        );
        write(
            &fx.home.join(".claude/settings.json"),
            r#"{"disabledMcpjsonServers":["beta"]}"#,
        );
        let store = fx.store();
        let launch = fx.launch();

        let request = store.pending_card(&launch, &folder, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).1, ["gamma"]);
        assert_eq!(
            store
                .mcpjson_servers_to_disable(&launch, &folder, &[])
                .await
                .unwrap(),
            ["beta", "gamma"]
        );

        // "Use this and all future MCP servers in this project".
        let all = answer(ApprovalSubject::McpServers, OPTION_YES_ALL);
        store.record(&launch, &folder, &all).await.unwrap();
        let local = read_json(&folder.join(".claude/settings.local.json"));
        assert_eq!(local[ENABLED_KEY], serde_json::json!(["alpha", "gamma"]));
        assert_eq!(local[ENABLE_ALL_KEY], Value::Bool(true));
        assert!(store.pending_card(&launch, &folder, &[]).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn without_its_own_trust_record_mcp_answers_hold_for_the_session() {
        let fx = Fixture::new();
        let parent = fx.dir("parent");
        let folder = fx.dir("parent/child");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&parent): {TRUST_KEY: true}}}).to_string(),
        );
        write(&folder.join(".mcp.json"), r#"{"mcpServers":{"alpha":{},"beta":{}}}"#);
        let store = fx.store();
        let launch = fx.launch();

        // Trusted through the folder above: no trust card.
        let request = store.pending_card(&launch, &folder, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).1, ["alpha"]);

        let yes = answer(ApprovalSubject::McpServers, OPTION_YES);
        store.record(&launch, &folder, &yes).await.unwrap();
        assert!(!folder.join(".claude").exists());

        let request = store
            .pending_card(&launch, &folder, std::slice::from_ref(&yes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card(&request).1, ["beta"]);

        let no = answer(ApprovalSubject::McpServers, OPTION_NO);
        let both = [yes, no];
        assert!(store
            .pending_card(&launch, &folder, &both)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            store
                .mcpjson_servers_to_disable(&launch, &folder, &both)
                .await
                .unwrap(),
            ["beta"]
        );
        assert_eq!(
            store
                .mcpjson_servers_to_disable(&launch, &folder, &[])
                .await
                .unwrap(),
            ["alpha", "beta"]
        );
    }

    #[tokio::test]
    async fn record_keeps_every_other_key_in_place() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        let original = concat!(
            "{\n",
            "  \"numStartups\": 3,\n",
            "  \"projects\": {\n",
            "    \"/elsewhere\": {\n",
            "      \"allowedTools\": [],\n",
            "      \"hasTrustDialogAccepted\": true\n",
            "    }\n",
            "  },\n",
            "  \"oauthAccount\": {\n",
            "    \"emailAddress\": \"someone@example.com\"\n",
            "  },\n",
            "  \"zeta\": 1\n",
            "}\n",
        );
        write(&fx.config_file(), original);
        let store = fx.store();
        let launch = fx.launch();

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &folder, &yes).await.unwrap();

        let text = fs::read_to_string(fx.config_file()).unwrap();
        assert!(text.ends_with("}\n"));
        let config: Value = serde_json::from_str(&text).unwrap();
        let top: Vec<&String> = config.as_object().unwrap().keys().collect();
        assert_eq!(top, ["numStartups", "projects", "oauthAccount", "zeta"]);
        let projects: Vec<String> = config["projects"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(projects, ["/elsewhere".to_owned(), key(&folder)]);
        assert_eq!(
            config["projects"]["/elsewhere"],
            serde_json::json!({"allowedTools": [], "hasTrustDialogAccepted": true})
        );
        assert_eq!(config["oauthAccount"]["emailAddress"], "someone@example.com");
        assert!(!fx.home.join(".claude.json.lock").exists());

        // The local settings keep theirs too.
        write(
            &folder.join(".mcp.json"),
            r#"{"mcpServers":{"alpha":{}}}"#,
        );
        write(
            &folder.join(".claude/settings.local.json"),
            r#"{"permissions":{"allow":["Read"]},"model":"opus"}"#,
        );
        let use_it = answer(ApprovalSubject::McpServers, OPTION_YES);
        store.record(&launch, &folder, &use_it).await.unwrap();
        let local = read_json(&folder.join(".claude/settings.local.json"));
        let keys: Vec<&String> = local.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["permissions", "model", ENABLED_KEY]);
        assert_eq!(local["permissions"]["allow"], serde_json::json!(["Read"]));
    }

    #[tokio::test]
    async fn an_unreadable_config_is_never_overwritten() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(&fx.config_file(), "{ not json");
        let store = fx.store();
        let launch = fx.launch();

        // Asked as the CLI would (it starts from defaults) …
        assert!(store.pending_card(&launch, &folder, &[]).await.unwrap().is_some());
        // … but the answer is refused rather than written over the file.
        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        assert!(store.record(&launch, &folder, &yes).await.is_err());
        assert_eq!(fs::read_to_string(fx.config_file()).unwrap(), "{ not json");
    }

    #[tokio::test]
    async fn a_lock_the_cli_holds_is_waited_for_and_not_taken() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        let lock = fx.home.join(".claude.json.lock");
        fs::create_dir(&lock).unwrap();

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        let error = fx
            .store()
            .record(&fx.launch(), &folder, &yes)
            .await
            .unwrap_err();
        assert!(matches!(error, DriverError::Failed(ref failure) if failure.retryable));
        assert!(lock.is_dir());
        assert!(!fx.config_file().exists());

        // One that a CLI left behind when it was killed is nobody's.
        #[cfg(unix)]
        {
            let long_ago = std::time::SystemTime::now() - 2 * LOCK_STALE;
            fs::File::open(&lock).unwrap().set_modified(long_ago).unwrap();
            fx.store().record(&fx.launch(), &folder, &yes).await.unwrap();
            assert!(fx.config_file().exists());
            assert!(!lock.exists());
        }
    }

    #[tokio::test]
    async fn list_and_revoke_round_trip() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(&folder.join(".mcp.json"), r#"{"mcpServers":{"alpha":{},"beta":{}}}"#);
        write(&folder.join("CLAUDE.md"), "@../notes.md\n");
        write(&fx.root.join("notes.md"), "notes");
        let store = fx.store();
        let launch = fx.launch();
        for (subject, option_id) in [
            (ApprovalSubject::WorkspaceTrust, OPTION_YES),
            (ApprovalSubject::McpServers, OPTION_YES),
            (ApprovalSubject::McpServers, OPTION_NO),
            (ApprovalSubject::ExternalImports, OPTION_NO),
        ] {
            store
                .record(&launch, &folder, &answer(subject, option_id))
                .await
                .unwrap();
        }

        let folder_key = key(&folder);
        let records = store.list(&launch).await.unwrap();
        let expected = [
            trust_record(&folder_key, ApprovalSubject::WorkspaceTrust, "true", None),
            trust_record(&folder_key, ApprovalSubject::ExternalImports, "false", None),
            trust_record(
                &folder_key,
                ApprovalSubject::McpServers,
                ENABLED_KEY,
                Some("alpha".to_owned()),
            ),
            trust_record(
                &folder_key,
                ApprovalSubject::McpServers,
                DISABLED_KEY,
                Some("beta".to_owned()),
            ),
        ];
        assert_eq!(records, expected);

        for entry in &records {
            store.revoke(&launch, entry).await.unwrap();
        }
        assert!(store.list(&launch).await.unwrap().is_empty());
        // Revoked means unanswered: the CLI's own `false`.
        assert_eq!(fx.config()["projects"][&folder_key][TRUST_KEY], Value::Bool(false));
        let request = store.pending_card(&launch, &folder, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).0, ApprovalSubject::WorkspaceTrust);

        // Revoking again is no error; other subjects aren't Claude's.
        store.revoke(&launch, &expected[0]).await.unwrap();
        let hooks = trust_record(&folder_key, ApprovalSubject::Hooks, "x", None);
        assert!(matches!(
            store.revoke(&launch, &hooks).await,
            Err(DriverError::Unsupported { .. })
        ));
    }

    /// The fixture's index of session folders, under the instance's config.
    fn indexed(fx: &Fixture) -> Vec<String> {
        let index = fx.root.join("data").join(ANSWER_FOLDERS_FILE);
        if !index.exists() {
            return Vec::new();
        }
        names(read_json(&index).get(&*fx.config_file().to_string_lossy()))
    }

    /// A store whose ownership check fails at `.git` entries.
    fn foreign_git_store(fx: &Fixture) -> ClaudeTrustStore {
        let mut host = fx.host(None);
        host.owner_check = Some(Arc::new(|path: &Path| {
            fs::symlink_metadata(path).map(|_| !is_dot_git(path))
        }));
        ClaudeTrustStore::new(host)
    }

    fn mcp_record(path: &Path, list: &str, name: &str) -> TrustRecord {
        trust_record(
            &key(path),
            ApprovalSubject::McpServers,
            list,
            Some(name.to_owned()),
        )
    }

    #[tokio::test]
    async fn a_subfolder_session_keeps_mcp_answers_in_the_root_store() {
        let fx = Fixture::new();
        let repo = fx.dir("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(&repo.join(".mcp.json"), r#"{"mcpServers":{"alpha":{}}}"#);
        let sub = fx.dir("repo/packages/app");
        let other = fx.dir("repo/packages/web");
        let store = fx.store();
        let launch = fx.launch();

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &sub, &yes).await.unwrap();
        let use_it = answer(ApprovalSubject::McpServers, OPTION_YES);
        store.record(&launch, &sub, &use_it).await.unwrap();
        // The canonical repo root's store, not the session folder's.
        let local = repo.join(".claude/settings.local.json");
        assert_eq!(read_json(&local)[ENABLED_KEY], serde_json::json!(["alpha"]));
        assert!(!sub.join(".claude").exists());
        // A project `.claude.json` names: nothing indexed.
        assert!(indexed(&fx).is_empty());
        // Read back from the store by every session in the repository.
        for folder in [&sub, &other, &repo] {
            assert!(store.pending_card(&launch, folder, &[]).await.unwrap().is_none());
            let disabled = store
                .mcpjson_servers_to_disable(&launch, folder, &[])
                .await
                .unwrap();
            assert!(disabled.is_empty());
        }

        let mcp = mcp_record(&repo, ENABLED_KEY, "alpha");
        assert!(store.list(&launch).await.unwrap().contains(&mcp));
        store.revoke(&launch, &mcp).await.unwrap();
        assert!(!store.list(&launch).await.unwrap().contains(&mcp));
        assert_eq!(read_json(&local)[ENABLED_KEY], serde_json::json!([]));
        let request = store.pending_card(&launch, &sub, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).1, ["alpha"]);
    }

    #[tokio::test]
    async fn a_linked_worktree_shares_the_main_checkouts_store() {
        let fx = Fixture::new();
        let (main, worktree) = fx.linked_worktree("main", "wt");
        let (_, sibling) = fx.linked_worktree("main", "wt2");
        for folder in [&worktree, &sibling] {
            write(&folder.join(".mcp.json"), r#"{"mcpServers":{"alpha":{}}}"#);
        }
        let store = fx.store();
        let launch = fx.launch();

        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &worktree, &yes).await.unwrap();
        let use_it = answer(ApprovalSubject::McpServers, OPTION_YES);
        store.record(&launch, &worktree, &use_it).await.unwrap();
        let local = main.join(".claude/settings.local.json");
        assert_eq!(read_json(&local)[ENABLED_KEY], serde_json::json!(["alpha"]));
        assert!(!worktree.join(".claude").exists());
        assert!(indexed(&fx).is_empty());
        // The other worktree is answered too.
        assert!(store.pending_card(&launch, &sibling, &[]).await.unwrap().is_none());

        let records = store.list(&launch).await.unwrap();
        let alpha = mcp_record(&main, ENABLED_KEY, "alpha");
        assert!(records.contains(&alpha));
        assert!(records.contains(&trust_record(
            &key(&main),
            ApprovalSubject::WorkspaceTrust,
            "true",
            None
        )));

        store.revoke(&launch, &alpha).await.unwrap();
        assert!(!store.list(&launch).await.unwrap().contains(&alpha));
        let request = store.pending_card(&launch, &sibling, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).1, ["alpha"]);
    }

    #[tokio::test]
    async fn a_root_that_fails_the_ownership_check_keeps_the_store_at_the_session() {
        let fx = Fixture::new();
        let repo = fx.dir("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(&repo.join(".mcp.json"), r#"{"mcpServers":{"alpha":{},"beta":{}}}"#);
        let sub = fx.dir("repo/packages/app");
        let web = fx.dir("repo/packages/web");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&repo): {TRUST_KEY: true}}}).to_string(),
        );
        let launch = fx.launch();
        // A `.git` someone else owns, and a platform without uid semantics.
        let mut no_uids = fx.host(None);
        no_uids.owner_check = None;
        let stores = [foreign_git_store(&fx), ClaudeTrustStore::new(no_uids)];

        let cases = [(&sub, OPTION_YES), (&web, OPTION_NO)];
        for (store, (folder, option)) in stores.iter().zip(cases) {
            let answer_it = answer(ApprovalSubject::McpServers, option);
            store.record(&launch, folder, &answer_it).await.unwrap();
            assert!(folder.join(".claude/settings.local.json").is_file());
        }
        assert!(!repo.join(".claude").exists());
        let sub_local = read_json(&sub.join(".claude/settings.local.json"));
        assert_eq!(sub_local[ENABLED_KEY], serde_json::json!(["alpha"]));
        let web_local = read_json(&web.join(".claude/settings.local.json"));
        assert_eq!(web_local[DISABLED_KEY], serde_json::json!(["alpha"]));
        // Each landed at a session folder, so each is indexed.
        assert_eq!(indexed(&fx), [key(&sub), key(&web)]);
        assert!(!fx
            .root
            .join("data")
            .join(format!("{ANSWER_FOLDERS_FILE}.lock"))
            .exists());

        let records = fx.store().list(&launch).await.unwrap();
        let alpha_sub = mcp_record(&sub, ENABLED_KEY, "alpha");
        let alpha_web = mcp_record(&web, DISABLED_KEY, "alpha");
        assert!(records.contains(&alpha_sub) && records.contains(&alpha_web));
        stores[0].revoke(&launch, &alpha_sub).await.unwrap();
        assert_eq!(
            read_json(&sub.join(".claude/settings.local.json"))[ENABLED_KEY],
            serde_json::json!([])
        );
        assert!(!stores[0].list(&launch).await.unwrap().contains(&alpha_sub));
    }

    #[tokio::test]
    async fn the_index_is_updated_under_its_lock() {
        let fx = Fixture::new();
        let repo = fx.dir("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(&repo.join(".mcp.json"), r#"{"mcpServers":{"alpha":{}}}"#);
        let sub = fx.dir("repo/app");
        let web = fx.dir("repo/web");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&repo): {TRUST_KEY: true}}}).to_string(),
        );
        let launch = fx.launch();
        let use_it = answer(ApprovalSubject::McpServers, OPTION_YES);

        // Another runtime holds the index: the answer is saved, the index
        // is left alone, and so is the lock.
        let lock = fx.root.join("data").join(format!("{ANSWER_FOLDERS_FILE}.lock"));
        fs::create_dir_all(&lock).unwrap();
        foreign_git_store(&fx).record(&launch, &sub, &use_it).await.unwrap();
        assert!(sub.join(".claude/settings.local.json").is_file());
        assert!(indexed(&fx).is_empty());
        assert!(lock.is_dir());

        // Two runtimes sharing the data dir both keep their entries.
        fs::remove_dir(&lock).unwrap();
        let index = fx.root.join("data").join(ANSWER_FOLDERS_FILE);
        let config_key = fx.config_file().to_string_lossy().into_owned();
        let other_instance = "/elsewhere/.claude.json";
        let seeded = serde_json::json!({ config_key: [key(&sub)], other_instance: ["/x"] });
        write(&index, &seeded.to_string());
        foreign_git_store(&fx).record(&launch, &web, &use_it).await.unwrap();
        assert_eq!(indexed(&fx), [key(&sub), key(&web)]);
        assert_eq!(read_json(&index)[other_instance], serde_json::json!(["/x"]));
        assert!(!lock.exists());
    }

    #[tokio::test]
    async fn indexed_folders_are_listed_without_any_projects() {
        let fx = Fixture::new();
        let folder = fx.dir("loose");
        write(
            &folder.join(".claude/settings.local.json"),
            r#"{"enabledMcpjsonServers":["alpha"]}"#,
        );
        let index = fx.root.join("data").join(ANSWER_FOLDERS_FILE);
        let config_key = fx.config_file().to_string_lossy().into_owned();
        write(&index, &serde_json::json!({ config_key: [key(&folder)] }).to_string());
        let store = fx.store();
        let launch = fx.launch();
        let alpha = mcp_record(&folder, ENABLED_KEY, "alpha");

        // No `.claude.json` at all, then one without `projects`.
        assert_eq!(store.list(&launch).await.unwrap(), std::slice::from_ref(&alpha));
        write(&fx.config_file(), r#"{"numStartups":1}"#);
        assert_eq!(store.list(&launch).await.unwrap(), std::slice::from_ref(&alpha));
        store.revoke(&launch, &alpha).await.unwrap();
        assert!(store.list(&launch).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_session_folders_legacy_copy_counts_and_revoke_clears_both() {
        let fx = Fixture::new();
        let repo = fx.dir("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(&repo.join(".mcp.json"), r#"{"mcpServers":{"alpha":{},"beta":{}}}"#);
        let sub = fx.dir("repo/app");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&repo): {TRUST_KEY: true}}}).to_string(),
        );
        let launch = fx.launch();
        // An answer written while the store stayed at the session folder …
        let use_it = answer(ApprovalSubject::McpServers, OPTION_YES);
        foreign_git_store(&fx).record(&launch, &sub, &use_it).await.unwrap();
        assert_eq!(indexed(&fx), [key(&sub)]);
        let overlay = sub.join(".claude/settings.local.json");
        assert_eq!(read_json(&overlay)[ENABLED_KEY], serde_json::json!(["alpha"]));

        // … still counts once the store is at the root, which doesn't have it.
        let store = fx.store();
        let request = store.pending_card(&launch, &sub, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).1, ["beta"]);
        assert_eq!(
            store
                .mcpjson_servers_to_disable(&launch, &sub, &[])
                .await
                .unwrap(),
            ["beta"]
        );
        // The next answer goes to the root store.
        let skip = answer(ApprovalSubject::McpServers, OPTION_NO);
        store.record(&launch, &sub, &skip).await.unwrap();
        let root_store = repo.join(".claude/settings.local.json");
        assert_eq!(read_json(&root_store)[DISABLED_KEY], serde_json::json!(["beta"]));
        assert!(read_json(&overlay).get(DISABLED_KEY).is_none());

        // The root store approves alpha too; revoking it there clears the
        // overlay as well, so the approval doesn't come back.
        write(
            &root_store,
            r#"{"enabledMcpjsonServers":["alpha"],"disabledMcpjsonServers":["beta"]}"#,
        );
        store
            .revoke(&launch, &mcp_record(&repo, ENABLED_KEY, "alpha"))
            .await
            .unwrap();
        assert_eq!(read_json(&root_store)[ENABLED_KEY], serde_json::json!([]));
        assert_eq!(read_json(&overlay)[ENABLED_KEY], serde_json::json!([]));
        let request = store.pending_card(&launch, &sub, &[]).await.unwrap().unwrap();
        assert_eq!(card(&request).1, ["alpha"]);
    }

    #[tokio::test]
    async fn temporary_chat_folders_get_no_card_and_nothing_is_written() {
        let fx = Fixture::new();
        let chat = fx.dir("data/chat-sessions/2026-12-22/abc");
        write(&chat.join(".mcp.json"), r#"{"mcpServers":{"alpha":{}}}"#);
        let store = fx.store();
        let launch = fx.launch();

        assert!(store.pending_card(&launch, &chat, &[]).await.unwrap().is_none());
        let yes = answer(ApprovalSubject::WorkspaceTrust, OPTION_YES);
        store.record(&launch, &chat, &yes).await.unwrap();
        assert!(!fx.config_file().exists());
    }

    #[tokio::test]
    async fn external_imports_are_asked_from_2_1_342_on() {
        let fx = Fixture::new();
        let folder = fx.dir("project");
        write(
            &fx.config_file(),
            &serde_json::json!({"projects": {key(&folder): {TRUST_KEY: true}}}).to_string(),
        );
        write(&folder.join(".claude/rules/style.md"), "Follow @~/team/style.md\n");
        let style = fx.home.join("team").join("style.md");
        write(&style, "style");
        let launch = fx.launch();

        let old = ClaudeTrustStore::new(fx.host(Some(semver::Version::new(2, 1, 341))));
        assert!(old.pending_card(&launch, &folder, &[]).await.unwrap().is_none());

        let new = ClaudeTrustStore::new(fx.host(Some(semver::Version::new(2, 1, 342))));
        let request = new.pending_card(&launch, &folder, &[]).await.unwrap().unwrap();
        let (subject, entries, _) = card(&request);
        assert_eq!(subject, ApprovalSubject::ExternalImports);
        assert_eq!(entries, [style.to_string_lossy()]);
    }

    #[test]
    fn imports_are_read_outside_code_only() {
        let text = "Use @./a.md, then @docs/b.md#part\n\
                    mail me at someone@example.com\n\
                    `@inline.md` and @with\\ space.md\n\
                    ~~~\n@fenced.md\n~~~\n\
                    @/ and @@twice and @/abs/c.md";
        assert_eq!(
            import_paths(text),
            ["./a.md,", "docs/b.md", "with space.md", "/abs/c.md"]
        );
    }
}
