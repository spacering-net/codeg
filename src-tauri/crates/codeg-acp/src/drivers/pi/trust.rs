//! pi driver: `trust` (task D5). Pi's project trust as a [`TrustStore`]
//! (DESIGN §6, §16.4).
//!
//! Pi loads a folder's own config (`.pi/settings.json`, `.pi/extensions`,
//! `.agents/skills`, …) only when the folder is trusted. Its decisions live
//! in `<agent dir>/trust.json`, `{"<real path>": true | false | null}`; the
//! nearest folder with `true` or `false` decides. In RPC mode Pi has no UI
//! to ask with, and runs an undecided folder untrusted. So Codeg asks
//! first, with Pi's own question and options:
//!
//! - a card only for a folder with project config and no saved decision,
//!   and only when `defaultProjectTrust` (global settings) is `ask`;
//! - "Trust" / "Trust parent folder" / "Do not trust" are remembered in
//!   `trust.json` exactly as Pi writes them (keys sorted, two-space JSON,
//!   other entries kept, Pi's lock taken); the "this session only" options
//!   write nothing;
//! - the launch passes `--approve` / `--no-approve` only for an answer or
//!   an unattended run ([`flag_for`], `session::trust_flag`), so a saved
//!   decision otherwise holds as Pi reads it;
//! - a `trust.json` Pi couldn't read either is never written over.
//!
//! An undecided folder whose config Pi skips without anyone asked (no card,
//! or an unattended run) gets one notice ([`skipped`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, Failure, FailureClass, IntentAction, IntentScope,
    OptionIntent, Request, RequestAnswer, RequestId, RequestPayload, ResolvedLaunch,
    ResponseRoute, TrustRecord,
};
use serde_json::Value;

use super::session::AGENT_DIR_VAR;
use crate::commands::mcp_engine::fsio;
use crate::driver::{DriverError, TrustAnswer, TrustDecision, TrustStore};

/// The card's request id (the shell publishes it per generation).
pub const CARD_ID: &str = "pi-workspace-trust";
/// The card's options, after Pi's (`getProjectTrustOptions`).
pub const TRUST: &str = "trust";
pub const TRUST_PARENT: &str = "trust-parent";
pub const TRUST_SESSION: &str = "trust-session";
pub const DENY: &str = "deny";
pub const DENY_SESSION: &str = "deny-session";

/// Pi's trust file in the agent dir.
pub const TRUST_FILE: &str = "trust.json";
/// Pi's global settings in the agent dir.
pub const SETTINGS_FILE: &str = "settings.json";

/// Pi's project config folder.
const CONFIG_DIR: &str = ".pi";
/// What in `.pi/` needs trust (`TRUST_REQUIRING_PROJECT_CONFIG_RESOURCES`).
const PROJECT_RESOURCES: [&str; 8] = [
    "settings.json",
    "mcp.json",
    "extensions",
    "skills",
    "prompts",
    "themes",
    "SYSTEM.md",
    "APPEND_SYSTEM.md",
];

const TITLE: &str = "Trust project folder?";
const DETAIL: &str = "This allows pi to load .pi settings and resources, install missing \
                      project packages, and execute project extensions.";

/// The launch flag a card answer sets: `--approve` for a trust option,
/// `--no-approve` for a "do not trust" one, nothing for anything else.
pub fn flag_for(option_id: &str) -> Option<&'static str> {
    match option_id {
        TRUST | TRUST_PARENT | TRUST_SESSION => Some("--approve"),
        DENY | DENY_SESSION => Some("--no-approve"),
        _ => None,
    }
}

/// The instance's Pi agent dir (`PI_CODING_AGENT_DIR`).
pub fn agent_dir(launch: &ResolvedLaunch) -> Option<PathBuf> {
    launch
        .home
        .get(AGENT_DIR_VAR)
        .cloned()
        .or_else(|| launch.env_set.get(AGENT_DIR_VAR).map(PathBuf::from))
        .filter(|dir| !dir.as_os_str().is_empty())
}

/// The home dir Pi runs with: the launch's `HOME`, else this user's.
pub(super) fn home_of(launch: &ResolvedLaunch) -> Option<PathBuf> {
    launch
        .env_set
        .get("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

#[derive(Debug, thiserror::Error)]
pub enum TrustFileError {
    #[error("the Pi launch names no agent directory ({AGENT_DIR_VAR})")]
    NoAgentDir,
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} can't be read as Pi's trust store ({reason}); left as it is", .path.display())]
    Unreadable { path: PathBuf, reason: String },
}

impl From<TrustFileError> for DriverError {
    fn from(error: TrustFileError) -> Self {
        DriverError::failed(Failure::new(FailureClass::Other, error.to_string()))
    }
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> TrustFileError + '_ {
    move |source| TrustFileError::Io {
        path: path.to_path_buf(),
        source,
    }
}

// ---------------------------------------------------------------------------
// Pi's lock (proper-lockfile): a directory beside the file.
// ---------------------------------------------------------------------------

/// A lock held the way `proper-lockfile` holds one: the directory exists
/// while it is held. One untouched for 10 s is stale and taken over.
#[derive(Debug)]
pub(crate) struct DirLock(PathBuf);

impl DirLock {
    const ATTEMPTS: u32 = 10;
    const DELAY: Duration = Duration::from_millis(20);
    const STALE: Duration = Duration::from_secs(10);

    /// Take the lock `dir`, waiting as Pi does (10 tries, 20 ms apart).
    pub(crate) fn acquire(dir: PathBuf) -> io::Result<Self> {
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
        for attempt in 1..=Self::ATTEMPTS {
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if Self::is_stale(&dir) {
                        let _ = fs::remove_dir(&dir);
                    } else if attempt < Self::ATTEMPTS {
                        std::thread::sleep(Self::DELAY);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("{} is held by another process", dir.display()),
        ))
    }

    fn is_stale(dir: &Path) -> bool {
        fs::metadata(dir)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > Self::STALE)
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

// ---------------------------------------------------------------------------
// Paths as Pi compares them.
// ---------------------------------------------------------------------------

/// `canonicalizePath(resolvePath(path))`: the real path, else the absolute
/// one.
pub fn normalize(path: &Path) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(real) => crate::paths::simplify_verbatim_path(&real),
        Err(_) => std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()),
    }
}

/// Pi's `pathsEqual`: case-insensitive on Windows.
fn same_path(key: &str, path: &Path) -> bool {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        key.to_lowercase() == path.to_lowercase()
    } else {
        key == path
    }
}

/// What in `cwd` needs trust (`hasTrustRequiringProjectResources`): the
/// entries of `.pi/` Pi gates, and a `.agents/skills` in the folder or
/// above it (never `<home>/.agents/skills`, the user's own). Empty when
/// nothing does.
pub fn project_resources(cwd: &Path, home: Option<&Path>) -> Vec<String> {
    let cwd = normalize(cwd);
    let config = cwd.join(CONFIG_DIR);
    let mut found: Vec<String> = PROJECT_RESOURCES
        .iter()
        .filter(|entry| config.join(entry).exists())
        .map(|entry| format!("{CONFIG_DIR}/{entry}"))
        .collect();
    let user_skills = home.map(|home| normalize(home).join(".agents").join("skills"));
    let mut dir = Some(cwd.as_path());
    while let Some(at) = dir {
        let skills = at.join(".agents").join("skills");
        let is_users = user_skills
            .as_deref()
            .is_some_and(|user| same_path(&user.to_string_lossy(), &skills));
        if !is_users && skills.exists() {
            found.push(match skills.strip_prefix(&cwd) {
                Ok(inside) => inside.to_string_lossy().replace('\\', "/"),
                Err(_) => skills.to_string_lossy().into_owned(),
            });
            break;
        }
        dir = at.parent();
    }
    found
}

// ---------------------------------------------------------------------------
// trust.json.
// ---------------------------------------------------------------------------

type Entries = BTreeMap<String, Value>;

/// `trust.json` as Pi reads it (`readTrustFile`): missing is empty; anything
/// but an object of `true` / `false` / `null` is unreadable.
fn read_entries(path: &Path) -> Result<Entries, TrustFileError> {
    let Some(bytes) = fsio::read_bytes(path).map_err(io_error(path))? else {
        return Ok(Entries::new());
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let unreadable = |reason: String| TrustFileError::Unreadable {
        path: path.to_path_buf(),
        reason,
    };
    let parsed: Value = serde_json::from_str(text).map_err(|error| unreadable(error.to_string()))?;
    let Value::Object(object) = parsed else {
        return Err(unreadable("expected an object".to_owned()));
    };
    let mut entries = Entries::new();
    for (key, value) in object {
        if !matches!(value, Value::Bool(_) | Value::Null) {
            return Err(unreadable(format!(
                "the value for {key:?} must be true, false or null"
            )));
        }
        entries.insert(key, value);
    }
    Ok(entries)
}

/// `writeTrustFile`: keys sorted, `JSON.stringify(…, null, 2)` and a
/// newline.
fn render(entries: &Entries) -> String {
    let mut text = serde_json::to_string_pretty(entries).unwrap_or_else(|_| "{}".to_owned());
    text.push('\n');
    text
}

/// The nearest saved decision for `cwd` (normalized): the folder or the
/// closest one above it with `true` / `false`.
fn nearest(entries: &Entries, cwd: &Path) -> Option<(String, bool)> {
    let mut dir = Some(cwd);
    while let Some(at) = dir {
        for (key, value) in entries {
            if let (true, Value::Bool(decision)) = (same_path(key, at), value) {
                return Some((key.clone(), *decision));
            }
        }
        dir = at.parent();
    }
    None
}

/// One change `setMany` makes: `None` removes the entry.
type Update = (PathBuf, Option<bool>);

/// Apply `updates` under Pi's lock, keeping every other entry; never over
/// a file Pi couldn't read.
fn write_updates(agent_dir: &Path, updates: &[Update]) -> Result<(), TrustFileError> {
    let path = agent_dir.join(TRUST_FILE);
    let _lock = DirLock::acquire(lock_path(&path)).map_err(io_error(&path))?;
    let mut entries = read_entries(&path)?;
    for (at, decision) in updates {
        entries.retain(|key, _| !same_path(key, at));
        if let Some(decision) = decision {
            entries.insert(at.to_string_lossy().into_owned(), Value::Bool(*decision));
        }
    }
    fsio::write_atomic(&path, render(&entries).as_bytes()).map_err(io_error(&path))
}

/// `trust.json.lock`, as Pi names it (`lockfilePath`, not resolved).
fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// The saved decisions, under Pi's lock.
fn read_locked(agent_dir: &Path) -> Result<Entries, TrustFileError> {
    let path = agent_dir.join(TRUST_FILE);
    if !path.exists() {
        return Ok(Entries::new());
    }
    let _lock = DirLock::acquire(lock_path(&path)).map_err(io_error(&path))?;
    read_entries(&path)
}

/// `defaultProjectTrust` of the global settings; `ask` when unset or
/// unreadable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultTrust {
    Ask,
    Always,
    Never,
}

pub fn default_trust(agent_dir: &Path) -> DefaultTrust {
    let path = agent_dir.join(SETTINGS_FILE);
    let settings: Option<Value> = fsio::read_bytes(&path)
        .ok()
        .flatten()
        .and_then(|bytes| {
            let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            serde_json::from_slice(text).ok()
        });
    match settings
        .as_ref()
        .and_then(|settings| settings.get("defaultProjectTrust"))
        .and_then(Value::as_str)
    {
        Some("always") => DefaultTrust::Always,
        Some("never") => DefaultTrust::Never,
        _ => DefaultTrust::Ask,
    }
}

// ---------------------------------------------------------------------------
// The card.
// ---------------------------------------------------------------------------

fn option(
    option_id: &str,
    label: String,
    action: IntentAction,
    scope: IntentScope,
) -> ApprovalOption {
    ApprovalOption {
        option_id: option_id.to_owned(),
        label,
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    }
}

/// Pi's question for `cwd` (normalized), its options in Pi's order.
pub fn card(cwd: &Path, entries: Vec<String>) -> Request {
    let mut options = vec![option(
        TRUST,
        "Trust".to_owned(),
        IntentAction::Allow,
        IntentScope::Always,
    )];
    if let Some(parent) = cwd.parent() {
        options.push(option(
            TRUST_PARENT,
            format!("Trust parent folder ({})", parent.display()),
            IntentAction::Allow,
            IntentScope::Always,
        ));
    }
    options.extend([
        option(
            TRUST_SESSION,
            "Trust (this session only)".to_owned(),
            IntentAction::Allow,
            IntentScope::Session,
        ),
        option(
            DENY,
            "Do not trust".to_owned(),
            IntentAction::Reject,
            IntentScope::Always,
        ),
        option(
            DENY_SESSION,
            "Do not trust (this session only)".to_owned(),
            IntentAction::Reject,
            IntentScope::Session,
        ),
    ]);
    Request {
        request_id: RequestId::new(CARD_ID),
        turn_id: None,
        item_id: None,
        response_route: ResponseRoute::Live,
        outlives_turn: false,
        payload: RequestPayload::Approval {
            subject: ApprovalSubject::WorkspaceTrust,
            title: TITLE.to_owned(),
            detail: Some(DETAIL.to_owned()),
            path: Some(cwd.to_string_lossy().into_owned()),
            entries,
            options,
        },
    }
}

/// The card for `cwd`, when Pi would ask: project config, no saved
/// decision, `defaultProjectTrust` = `ask`.
pub fn pending_in(
    agent_dir: &Path,
    home: Option<&Path>,
    cwd: &Path,
) -> Result<Option<Request>, TrustFileError> {
    let resources = project_resources(cwd, home);
    if resources.is_empty() || default_trust(agent_dir) != DefaultTrust::Ask {
        return Ok(None);
    }
    let cwd = normalize(cwd);
    if nearest(&read_locked(agent_dir)?, &cwd).is_some() {
        return Ok(None);
    }
    Ok(Some(card(&cwd, resources)))
}

/// Remember `answer` for `cwd` as Pi's own prompt does (`setMany`).
pub fn record_in(
    agent_dir: &Path,
    cwd: &Path,
    answer: &TrustAnswer,
) -> Result<(), TrustFileError> {
    if answer.subject != ApprovalSubject::WorkspaceTrust {
        return Ok(());
    }
    let RequestAnswer::Option { option_id, .. } = &answer.answer else {
        return Ok(());
    };
    let cwd = normalize(cwd);
    let updates: Vec<Update> = match option_id.as_str() {
        TRUST => vec![(cwd, Some(true))],
        TRUST_PARENT => match cwd.parent() {
            Some(parent) => vec![(parent.to_path_buf(), Some(true)), (cwd.clone(), None)],
            None => vec![(cwd, Some(true))],
        },
        DENY => vec![(cwd, Some(false))],
        _ => return Ok(()),
    };
    write_updates(agent_dir, &updates)
}

/// The saved decisions (`true` / `false`; a `null` decides nothing).
pub fn list_in(agent_dir: &Path) -> Result<Vec<TrustRecord>, TrustFileError> {
    Ok(read_locked(agent_dir)?
        .into_iter()
        .filter_map(|(path, value)| match value {
            Value::Bool(decision) => Some(TrustRecord {
                path,
                subject: ApprovalSubject::WorkspaceTrust,
                value: decision.to_string(),
                detail: None,
            }),
            _ => None,
        })
        .collect())
}

/// Forget the saved decision `record` names; every other entry stays.
pub fn revoke_in(agent_dir: &Path, record: &TrustRecord) -> Result<(), TrustFileError> {
    if record.subject != ApprovalSubject::WorkspaceTrust {
        return Ok(());
    }
    let path = agent_dir.join(TRUST_FILE);
    if !path.exists() {
        return Ok(());
    }
    write_updates(agent_dir, &[(PathBuf::from(&record.path), None)])
}

/// The folder whose project config Pi skips without anyone asked: an
/// undecided folder with config under `ask` and no card answered (no trust
/// store asked), or one an unattended run skipped (`--no-approve`). `None`
/// otherwise; the path is the one Pi keys it by.
pub fn skipped(launch: &ResolvedLaunch, cwd: &Path, trust: &TrustDecision) -> Option<String> {
    let home = home_of(launch);
    let resources = project_resources(cwd, home.as_deref());
    if resources.is_empty() {
        return None;
    }
    let path = normalize(cwd);
    let quiet = match trust {
        TrustDecision::Answered(_) => false,
        TrustDecision::Unattended => true,
        TrustDecision::NotAsked => {
            let agent_dir = agent_dir(launch)?;
            default_trust(&agent_dir) == DefaultTrust::Ask
                && read_locked(&agent_dir)
                    .map(|entries| nearest(&entries, &path).is_none())
                    .unwrap_or(false)
        }
    };
    quiet.then(|| path.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// The store.
// ---------------------------------------------------------------------------

/// Pi's [`TrustStore`].
#[derive(Debug, Default)]
pub struct PiTrustStore;

/// Pi's trust store, for the trust registry (B9b: `trust::store_for(Pi)`).
pub fn trust_store() -> Arc<dyn TrustStore> {
    Arc::new(PiTrustStore)
}

/// Run `work` on the blocking pool (file locks wait synchronously).
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, TrustFileError> + Send + 'static,
) -> Result<T, DriverError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(DriverError::from),
        Err(error) => Err(DriverError::failed(Failure::new(
            FailureClass::Other,
            format!("the pi trust store task failed: {error}"),
        ))),
    }
}

#[async_trait]
impl TrustStore for PiTrustStore {
    async fn pending_card(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answered: &[TrustAnswer],
    ) -> Result<Option<Request>, DriverError> {
        // One card per start.
        if answered
            .iter()
            .any(|answer| answer.subject == ApprovalSubject::WorkspaceTrust)
        {
            return Ok(None);
        }
        let agent_dir = agent_dir(launch).ok_or(TrustFileError::NoAgentDir)?;
        let home = home_of(launch);
        let cwd = cwd.to_path_buf();
        blocking(move || pending_in(&agent_dir, home.as_deref(), &cwd)).await
    }

    async fn record(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answer: &TrustAnswer,
    ) -> Result<(), DriverError> {
        let agent_dir = agent_dir(launch).ok_or(TrustFileError::NoAgentDir)?;
        let cwd = cwd.to_path_buf();
        let answer = answer.clone();
        blocking(move || record_in(&agent_dir, &cwd, &answer)).await
    }

    async fn list(&self, launch: &ResolvedLaunch) -> Result<Vec<TrustRecord>, DriverError> {
        let agent_dir = agent_dir(launch).ok_or(TrustFileError::NoAgentDir)?;
        blocking(move || list_in(&agent_dir)).await
    }

    async fn revoke(
        &self,
        launch: &ResolvedLaunch,
        record: &TrustRecord,
    ) -> Result<(), DriverError> {
        let agent_dir = agent_dir(launch).ok_or(TrustFileError::NoAgentDir)?;
        let record = record.clone();
        blocking(move || revoke_in(&agent_dir, &record)).await
    }
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;
    use serde_json::json;

    use super::*;

    struct Dirs {
        _root: tempfile::TempDir,
        agent: PathBuf,
        home: PathBuf,
        project: PathBuf,
    }

    /// An agent dir, a home and a project folder (`<root>/work/project`),
    /// all in a temp dir.
    fn dirs() -> Dirs {
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("agent");
        let home = root.path().join("home");
        let project = root.path().join("work").join("project");
        for dir in [&agent, &home, &project] {
            fs::create_dir_all(dir).unwrap();
        }
        Dirs {
            agent,
            home,
            project,
            _root: root,
        }
    }

    fn with_config(dirs: &Dirs) {
        fs::create_dir_all(dirs.project.join(".pi")).unwrap();
        fs::write(dirs.project.join(".pi/settings.json"), "{}").unwrap();
    }

    fn launch(dirs: &Dirs) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Pi),
            program: PathBuf::from("pi"),
            args: Vec::new(),
            env_set: BTreeMap::from([(
                "HOME".to_owned(),
                dirs.home.to_string_lossy().into_owned(),
            )]),
            env_remove: Vec::new(),
            home: BTreeMap::from([(AGENT_DIR_VAR.to_owned(), dirs.agent.clone())]),
            credential_binding: CredentialBinding::new("pi:trust-fixture"),
            provider_binding: None,
        }
    }

    fn answer(option_id: &str) -> TrustAnswer {
        TrustAnswer {
            subject: ApprovalSubject::WorkspaceTrust,
            answer: RequestAnswer::Option {
                option_id: option_id.to_owned(),
                feedback: None,
            },
        }
    }

    fn key(path: &Path) -> String {
        normalize(path).to_string_lossy().into_owned()
    }

    fn saved(dirs: &Dirs) -> Value {
        serde_json::from_str(&fs::read_to_string(dirs.agent.join(TRUST_FILE)).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_card_only_for_an_undecided_folder_with_project_config() {
        let dirs = dirs();
        let store = PiTrustStore;
        let launch = launch(&dirs);
        // Nothing to trust: no card.
        let none = store.pending_card(&launch, &dirs.project, &[]).await.unwrap();
        assert!(none.is_none());

        with_config(&dirs);
        let card = store
            .pending_card(&launch, &dirs.project, &[])
            .await
            .unwrap()
            .expect("an undecided folder with config");
        assert_eq!(card.request_id.as_str(), CARD_ID);
        assert_eq!(card.turn_id, None);
        let RequestPayload::Approval {
            subject,
            title,
            path,
            entries,
            options,
            ..
        } = &card.payload
        else {
            panic!("expected an approval, got {:?}", card.payload);
        };
        assert_eq!(*subject, ApprovalSubject::WorkspaceTrust);
        assert_eq!(title, TITLE);
        assert_eq!(path.as_deref(), Some(key(&dirs.project).as_str()));
        assert_eq!(entries, &[".pi/settings.json"]);
        let ids: Vec<&str> = options.iter().map(|option| option.option_id.as_str()).collect();
        assert_eq!(ids, [TRUST, TRUST_PARENT, TRUST_SESSION, DENY, DENY_SESSION]);
        assert!(options[1].label.starts_with("Trust parent folder ("));

        // Answered once this start: nothing more to ask.
        let again = store
            .pending_card(&launch, &dirs.project, &[answer(TRUST_SESSION)])
            .await
            .unwrap();
        assert!(again.is_none());

        // A saved decision (here the parent's) holds: no card.
        let parent = dirs.project.parent().unwrap();
        fs::write(
            dirs.agent.join(TRUST_FILE),
            json!({ key(parent): false }).to_string(),
        )
        .unwrap();
        let decided = store.pending_card(&launch, &dirs.project, &[]).await.unwrap();
        assert!(decided.is_none());
    }

    #[test]
    fn agents_skills_above_the_folder_needs_trust_but_the_user_s_own_doesn_t() {
        let dirs = dirs();
        assert!(project_resources(&dirs.project, Some(&dirs.home)).is_empty());
        let work = dirs.project.parent().unwrap();
        fs::create_dir_all(work.join(".agents/skills")).unwrap();
        let found = project_resources(&dirs.project, Some(&dirs.home));
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("skills"), "{found:?}");

        // A project inside home sees home's skills as the user's.
        let inside = dirs.home.join("code");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(dirs.home.join(".agents/skills")).unwrap();
        assert!(project_resources(&inside, Some(&dirs.home)).is_empty());
    }

    #[test]
    fn always_or_never_asks_nothing() {
        let dirs = dirs();
        with_config(&dirs);
        for setting in ["always", "never"] {
            fs::write(
                dirs.agent.join(SETTINGS_FILE),
                json!({ "defaultProjectTrust": setting }).to_string(),
            )
            .unwrap();
            let card = pending_in(&dirs.agent, Some(&dirs.home), &dirs.project).unwrap();
            assert!(card.is_none(), "{setting}");
        }
        // Read past a byte order mark, as Pi does.
        let text = format!("\u{feff}{}", json!({ "defaultProjectTrust": "never" }));
        fs::write(dirs.agent.join(SETTINGS_FILE), text).unwrap();
        assert_eq!(default_trust(&dirs.agent), DefaultTrust::Never);
    }

    #[test]
    fn flags_only_for_answers() {
        assert_eq!(flag_for(TRUST), Some("--approve"));
        assert_eq!(flag_for(TRUST_PARENT), Some("--approve"));
        assert_eq!(flag_for(TRUST_SESSION), Some("--approve"));
        assert_eq!(flag_for(DENY), Some("--no-approve"));
        assert_eq!(flag_for(DENY_SESSION), Some("--no-approve"));
        assert_eq!(flag_for("something-else"), None);
    }

    #[tokio::test]
    async fn remembering_writes_pi_s_format_and_keeps_other_entries() {
        let dirs = dirs();
        let store = PiTrustStore;
        let launch = launch(&dirs);
        fs::write(
            dirs.agent.join(TRUST_FILE),
            "{\n  \"/zz/other\": true,\n  \"/aa/undecided\": null\n}\n",
        )
        .unwrap();
        store
            .record(&launch, &dirs.project, &answer(TRUST))
            .await
            .unwrap();
        let project = key(&dirs.project);
        let mut expected = BTreeMap::from([
            ("/aa/undecided".to_owned(), Value::Null),
            ("/zz/other".to_owned(), Value::Bool(true)),
        ]);
        expected.insert(project.clone(), Value::Bool(true));
        let text = fs::read_to_string(dirs.agent.join(TRUST_FILE)).unwrap();
        assert_eq!(text, serde_json::to_string_pretty(&expected).unwrap() + "\n");
        assert!(text.starts_with("{\n  \""), "two-space JSON: {text}");
        // The lock is released.
        assert!(!dirs.agent.join("trust.json.lock").exists());

        // "Trust parent folder": the parent trusted, the folder's own entry gone.
        store
            .record(&launch, &dirs.project, &answer(TRUST_PARENT))
            .await
            .unwrap();
        let parent = key(dirs.project.parent().unwrap());
        let now = saved(&dirs);
        assert_eq!(now[&parent], true);
        assert!(now.get(&project).is_none());
        assert_eq!(now["/zz/other"], true);

        // "Do not trust" is remembered; a session-only answer writes nothing.
        store
            .record(&launch, &dirs.project, &answer(DENY))
            .await
            .unwrap();
        assert_eq!(saved(&dirs)[&project], false);
        let before = fs::read_to_string(dirs.agent.join(TRUST_FILE)).unwrap();
        store
            .record(&launch, &dirs.project, &answer(DENY_SESSION))
            .await
            .unwrap();
        store
            .record(&launch, &dirs.project, &answer(TRUST_SESSION))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(dirs.agent.join(TRUST_FILE)).unwrap(), before);
    }

    #[tokio::test]
    async fn an_unreadable_trust_file_is_never_written_over() {
        let dirs = dirs();
        let path = dirs.agent.join(TRUST_FILE);
        for broken in ["{not json", "[]", "{\"/p\": \"yes\"}"] {
            fs::write(&path, broken).unwrap();
            let error = PiTrustStore
                .record(&launch(&dirs), &dirs.project, &answer(TRUST))
                .await
                .expect_err("an unreadable file");
            assert!(error.to_string().contains("left as it is"), "{error}");
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        }
    }

    #[tokio::test]
    async fn list_and_revoke_work_on_the_same_file() {
        let dirs = dirs();
        let store = PiTrustStore;
        let launch = launch(&dirs);
        fs::write(
            dirs.agent.join(TRUST_FILE),
            json!({"/a/trusted": true, "/b/denied": false, "/c/undecided": null}).to_string(),
        )
        .unwrap();
        let records = store.list(&launch).await.unwrap();
        let listed: Vec<(&str, &str)> = records
            .iter()
            .map(|record| (record.path.as_str(), record.value.as_str()))
            .collect();
        assert_eq!(listed, [("/a/trusted", "true"), ("/b/denied", "false")]);
        assert!(records
            .iter()
            .all(|record| record.subject == ApprovalSubject::WorkspaceTrust));

        store.revoke(&launch, &records[1]).await.unwrap();
        let left = saved(&dirs);
        assert_eq!(left, json!({"/a/trusted": true, "/c/undecided": null}));
    }

    #[test]
    fn a_held_lock_is_waited_for_then_given_up() {
        let dirs = dirs();
        let lock = dirs.agent.join("trust.json.lock");
        let held = DirLock::acquire(lock.clone()).unwrap();
        assert!(lock.is_dir());
        let error = DirLock::acquire(lock.clone()).expect_err("held");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        drop(held);
        assert!(!lock.exists());
    }

    #[test]
    fn a_skipped_folder_is_one_nobody_was_asked_about() {
        let dirs = dirs();
        let launch = launch(&dirs);
        assert_eq!(skipped(&launch, &dirs.project, &TrustDecision::NotAsked), None);
        with_config(&dirs);
        let project = key(&dirs.project);
        assert_eq!(
            skipped(&launch, &dirs.project, &TrustDecision::NotAsked),
            Some(project.clone())
        );
        assert_eq!(
            skipped(&launch, &dirs.project, &TrustDecision::Unattended),
            Some(project.clone())
        );
        let answered = TrustDecision::Answered(vec![answer(DENY_SESSION)]);
        assert_eq!(skipped(&launch, &dirs.project, &answered), None);
        // A saved decision is the user's: no notice.
        fs::write(
            dirs.agent.join(TRUST_FILE),
            json!({ project: false }).to_string(),
        )
        .unwrap();
        assert_eq!(skipped(&launch, &dirs.project, &TrustDecision::NotAsked), None);
    }
}
