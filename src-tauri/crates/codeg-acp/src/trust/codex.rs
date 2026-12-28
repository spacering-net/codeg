//! Codex's saved trust (DESIGN §6, §16.3; task B9b) as a [`TrustStore`]:
//! `projects.<folder>.trust_level` and `hooks.state.<key>.trusted_hash` in the
//! instance's `config.toml`.
//!
//! [`list`](TrustStore::list) reads that file and starts nothing. The cards
//! and every write are `drivers::codex::trust`'s, through an app-server: Codex
//! is the only writer of its file. ConnectionShell's launch names the binary
//! to run; the settings page's doesn't, so there the installed one is looked
//! up first ([`CodexLocator`]).
//!
//! **Temporary chat folders** (`<data dir>/chat-sessions/…`) get no folder
//! card: each chat has a new, empty one, made by Codeg. Its thread is started
//! with the folder untrusted ([`own_answer`](TrustStore::own_answer)), so
//! Codex doesn't save a trust for every chat in the user's config.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, ApprovalSubject, Failure, FailureClass, Request, ResolvedLaunch, TrustRecord,
};
use serde_json::{Map, Value};

use crate::driver::{DriverError, TrustAnswer, TrustStore};
use crate::drivers::codex::pool::{CodexPool, CODEX_HOME_ENV};
use crate::drivers::codex::trust;
use crate::runtime_store::{
    detect, login_shell_path, CatalogCompat, Cli, DetectRequest, HostEnv, RuntimeStore,
    SourceSetting,
};

const CONFIG_FILE: &str = "config.toml";

/// The `codex` to run, and the variables it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexProgram {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
}

/// Finds the `codex` binary for a launch resolved without one.
#[async_trait]
pub trait CodexLocator: Send + Sync {
    /// `None` when none usable is installed.
    async fn locate(&self, instance: &AgentInstanceId) -> Option<CodexProgram>;
}

/// The runtime store's detection: the user's own install, else Codeg's copy.
/// Which copy runs makes no difference to the entry it clears.
struct InstalledCodex;

#[async_trait]
impl CodexLocator for InstalledCodex {
    async fn locate(&self, _instance: &AgentInstanceId) -> Option<CodexProgram> {
        let host = HostEnv::from_process(login_shell_path().await)?;
        let store = RuntimeStore::new(RuntimeStore::default_root().ok()?);
        let detection = detect(&DetectRequest {
            cli: Cli::Codex,
            source: SourceSetting::default(),
            explicit_path: None,
            host: &host,
            store: &store,
            compat: &CatalogCompat,
            cwd: None,
        })
        .await;
        let chosen = detection.chosen?;
        let launch_env = Cli::Codex
            .launch_env()
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        Some(CodexProgram {
            program: chosen.program,
            env: launch_env.chain(chosen.env).collect(),
        })
    }
}

pub struct CodexTrustStore {
    pool: CodexPool,
    locator: Arc<dyn CodexLocator>,
    /// `<data dir>/chat-sessions`.
    chat_sessions_dir: Option<PathBuf>,
}

impl CodexTrustStore {
    /// The store over `pool`'s app-servers.
    pub fn new(pool: CodexPool) -> Self {
        Self::with_locator(pool, Arc::new(InstalledCodex))
    }

    pub fn with_locator(pool: CodexPool, locator: Arc<dyn CodexLocator>) -> Self {
        Self {
            pool,
            locator,
            chat_sessions_dir: None,
        }
    }

    pub fn with_chat_sessions_dir(mut self, dir: PathBuf) -> Self {
        self.chat_sessions_dir = Some(dir);
        self
    }

    fn is_temporary_chat(&self, cwd: &Path) -> bool {
        self.chat_sessions_dir
            .as_deref()
            .is_some_and(|dir| trust::canonical_path(cwd).starts_with(trust::canonical_path(dir)))
    }

    /// `launch` with a program to run.
    async fn runnable(&self, launch: &ResolvedLaunch) -> Result<ResolvedLaunch, DriverError> {
        let mut launch = launch.clone();
        if launch.program.as_os_str().is_empty() {
            let found = self.locator.locate(&launch.instance).await.ok_or_else(|| {
                failed("Codex changes its own trust settings, and no usable codex was found")
            })?;
            launch.program = found.program;
            launch.env_set.extend(found.env);
        }
        Ok(launch)
    }
}

#[async_trait]
impl TrustStore for CodexTrustStore {
    async fn own_answer(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
    ) -> Result<Option<TrustAnswer>, DriverError> {
        if !self.is_temporary_chat(cwd) {
            return Ok(None);
        }
        let launch = self.runnable(launch).await?;
        trust::restrict_undecided(&self.pool, &launch, cwd).await
    }

    async fn pending_card(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answered: &[TrustAnswer],
    ) -> Result<Option<Request>, DriverError> {
        let launch = self.runnable(launch).await?;
        // A chat's folder is restricted without asking; the user's own hooks
        // are still theirs to review.
        let hooks_when_restricted = self.is_temporary_chat(cwd);
        trust::pending_card(&self.pool, &launch, cwd, answered, hooks_when_restricted).await
    }

    async fn record(
        &self,
        launch: &ResolvedLaunch,
        cwd: &Path,
        answer: &TrustAnswer,
    ) -> Result<(), DriverError> {
        let launch = self.runnable(launch).await?;
        trust::record(&self.pool, &launch, cwd, answer).await
    }

    async fn list(&self, launch: &ResolvedLaunch) -> Result<Vec<TrustRecord>, DriverError> {
        let path = config_file(launch)?;
        match tokio::task::spawn_blocking(move || read_records(&path)).await {
            Ok(records) => records.map_err(|error| failed(error.to_string())),
            Err(join) => Err(failed(format!("reading Codex's trust settings failed: {join}"))),
        }
    }

    async fn revoke(
        &self,
        launch: &ResolvedLaunch,
        record: &TrustRecord,
    ) -> Result<(), DriverError> {
        // Codex saves nothing else: don't look for a binary to say so.
        if !matches!(
            record.subject,
            ApprovalSubject::WorkspaceTrust | ApprovalSubject::Hooks
        ) {
            return Err(DriverError::Unsupported { op: "revoke_trust" });
        }
        let launch = self.runnable(launch).await?;
        trust::revoke(&self.pool, &launch, record).await
    }
}

fn failed(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Other, message))
}

/// The instance's `config.toml`. In a shadow home it is a link to the base
/// home's, which reading follows.
fn config_file(launch: &ResolvedLaunch) -> Result<PathBuf, DriverError> {
    launch
        .home
        .get(CODEX_HOME_ENV)
        .cloned()
        .or_else(|| launch.env_set.get(CODEX_HOME_ENV).map(PathBuf::from))
        .map(|home| home.join(CONFIG_FILE))
        .ok_or_else(|| failed(format!("{} has no {CODEX_HOME_ENV}", launch.instance)))
}

#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("can't read {}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    /// Without the line itself, which toml's own `Display` quotes: the file
    /// may hold keys.
    #[error("{} line {line} is not valid TOML: {message}", .path.display())]
    Invalid {
        path: PathBuf,
        line: usize,
        message: String,
    },
}

/// The entries saved in `path`, with the values as stored; none when there is no such file.
fn read_records(path: &Path) -> Result<Vec<TrustRecord>, ReadError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(ReadError::Read {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    let config: Map<String, Value> = toml::from_str(&text).map_err(|error| ReadError::Invalid {
        path: path.to_path_buf(),
        line: line_of(&text, error.span().map_or(0, |span| span.start)),
        message: error.message().to_owned(),
    })?;
    let mut records = trust::trust_records(&config);
    for record in &mut records {
        // A hook's stored value is its hash, which the driver keeps as the
        // detail; its key (the path) already names it.
        if record.subject == ApprovalSubject::Hooks {
            if let Some(hash) = record.detail.take() {
                record.value = hash;
            }
        }
    }
    Ok(records)
}

/// The 1-based line `offset` is on.
fn line_of(text: &str, offset: usize) -> usize {
    text.bytes()
        .take(offset)
        .filter(|byte| *byte == b'\n')
        .count()
        + 1
}

/// A Codex that answers `config/value/write` in memory, for this module's
/// tests and the commands'.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Mutex;
    use std::time::SystemTime;

    use serde_json::json;

    use super::*;
    use crate::driver::process::LaunchSpec;
    use crate::drivers::codex::pool::{PoolConfig, ServerSpawner};
    use crate::drivers::codex::transport::testing::FakeServer;
    use crate::drivers::codex::transport::{CodexTransport, TransportConfig};

    pub(crate) const LOCATED: &str = "/fixture/bin/codex";

    /// Every start and every request after its handshake.
    #[derive(Default)]
    pub(crate) struct FakeCodex {
        specs: Mutex<Vec<LaunchSpec>>,
        frames: Arc<Mutex<Vec<Value>>>,
    }

    impl FakeCodex {
        /// A store over it, whose locator finds [`LOCATED`] when `installed`.
        pub(crate) fn store(self: &Arc<Self>, installed: bool) -> CodexTrustStore {
            CodexTrustStore::with_locator(
                CodexPool::with_spawner(PoolConfig::default(), self.clone()),
                Arc::new(FixedLocator { installed }),
            )
        }

        pub(crate) fn specs(&self) -> Vec<LaunchSpec> {
            self.specs.lock().unwrap().clone()
        }

        /// The params of each `config/value/write`; nothing else is called.
        pub(crate) fn writes(&self) -> Vec<Value> {
            self.frames
                .lock()
                .unwrap()
                .iter()
                .map(|frame| {
                    assert_eq!(frame["method"], "config/value/write");
                    frame["params"].clone()
                })
                .collect()
        }
    }

    impl ServerSpawner for FakeCodex {
        fn spawn(&self, spec: &LaunchSpec) -> io::Result<CodexTransport> {
            self.specs.lock().unwrap().push(spec.clone());
            let (transport, mut server) = FakeServer::pair(TransportConfig::default());
            let frames = self.frames.clone();
            tokio::spawn(async move {
                server.handshake().await;
                while let Some(frame) = server.recv_eof().await {
                    frames.lock().unwrap().push(frame.clone());
                    let result = json!({
                        "status": "ok",
                        "version": "v2",
                        "filePath": "/fixture/codex-home/config.toml",
                        "overriddenMetadata": null
                    });
                    server.send(json!({"id": frame["id"], "result": result})).await;
                }
                server.hang_up().await;
            });
            Ok(transport)
        }

        fn program_mtime(&self, _program: &Path) -> Option<SystemTime> {
            None
        }
    }

    struct FixedLocator {
        installed: bool,
    }

    #[async_trait]
    impl CodexLocator for FixedLocator {
        async fn locate(&self, _instance: &AgentInstanceId) -> Option<CodexProgram> {
            self.installed.then(|| CodexProgram {
                program: PathBuf::from(LOCATED),
                env: vec![("FIXTURE_SHIM".to_owned(), "1".to_owned())],
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use codeg_protocol::agent::CredentialBinding;
    use codeg_protocol::models::agent::AgentType;
    use serde_json::json;

    use super::testing::{FakeCodex, LOCATED};
    use super::*;

    const HOOK: &str = "/fixture/home/.codex/config.toml:stop:0:0";

    /// A launch as the settings page resolves it: a home and no program.
    fn launch(home: &Path) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            program: PathBuf::new(),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(CODEX_HOME_ENV.to_owned(), home.to_path_buf())]),
            credential_binding: CredentialBinding::new("codex:trust-store"),
            provider_binding: None,
        }
    }

    fn record(path: &str, subject: ApprovalSubject, value: &str) -> TrustRecord {
        TrustRecord {
            path: path.to_owned(),
            subject,
            value: value.to_owned(),
            detail: None,
        }
    }

    #[tokio::test]
    async fn the_config_files_entries_are_listed_without_starting_codex() {
        let home = tempfile::tempdir().unwrap();
        let config = format!(
            r#"
model = "gpt-test"

[projects."/fixture/a.b"]
trust_level = "trusted"

[projects."/fixture/restricted"]
trust_level = "untrusted"

[projects."/fixture/undecided"]

[hooks.state."{HOOK}"]
trusted_hash = "sha256:abc"

[hooks.state."/fixture/off:stop:0:0"]
enabled = false
"#
        );
        fs::write(home.path().join(CONFIG_FILE), &config).unwrap();
        let codex = Arc::new(FakeCodex::default());

        let mut records = codex.store(true).list(&launch(home.path())).await.unwrap();
        records.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            records,
            [
                record("/fixture/a.b", ApprovalSubject::WorkspaceTrust, "trusted"),
                record(HOOK, ApprovalSubject::Hooks, "sha256:abc"),
                record(
                    "/fixture/restricted",
                    ApprovalSubject::WorkspaceTrust,
                    "untrusted"
                ),
            ]
        );
        assert!(codex.specs().is_empty());
        let after = fs::read_to_string(home.path().join(CONFIG_FILE)).unwrap();
        assert_eq!(after, config, "read only");
    }

    #[tokio::test]
    async fn a_home_without_a_config_file_has_no_entries() {
        let home = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeCodex::default()).store(true);
        let records = store.list(&launch(home.path())).await.unwrap();
        assert!(records.is_empty());
    }

    #[tokio::test]
    async fn a_broken_config_file_is_named_without_quoting_it() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(CONFIG_FILE);
        fs::write(&path, "model = \"gpt-test\"\napi_key = sk-secret\n").unwrap();
        let store = Arc::new(FakeCodex::default()).store(true);
        let error = store.list(&launch(home.path())).await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("line 2"), "{message}");
        assert!(!message.contains("sk-secret"), "{message}");
    }

    #[tokio::test]
    async fn revoking_runs_the_installed_codex_and_clears_one_key() {
        let home = tempfile::tempdir().unwrap();
        let codex = Arc::new(FakeCodex::default());
        let store = codex.store(true);
        let launch = launch(home.path());

        let folder = record("/fixture/a.b", ApprovalSubject::WorkspaceTrust, "trusted");
        store.revoke(&launch, &folder).await.unwrap();
        let hook = record(HOOK, ApprovalSubject::Hooks, "sha256:abc");
        store.revoke(&launch, &hook).await.unwrap();

        assert_eq!(
            codex.writes(),
            [
                json!({
                    "keyPath": r#"projects."/fixture/a.b".trust_level"#,
                    "value": null,
                    "mergeStrategy": "replace"
                }),
                json!({
                    "keyPath": format!(r#"hooks.state."{HOOK}".trusted_hash"#),
                    "value": null,
                    "mergeStrategy": "replace"
                }),
            ]
        );
        let specs = codex.specs();
        assert_eq!(specs[0].program, Path::new(LOCATED));
        assert_eq!(specs[0].current_dir.as_deref(), Some(home.path()));
        let shim = ("FIXTURE_SHIM".to_owned(), "1".to_owned());
        assert!(specs[0].env.contains(&shim));
        // Codex writes the file, not Codeg.
        assert!(!home.path().join(CONFIG_FILE).exists());
    }

    #[tokio::test]
    async fn a_launch_with_a_program_runs_that_one() {
        let home = tempfile::tempdir().unwrap();
        let codex = Arc::new(FakeCodex::default());
        let mut launch = launch(home.path());
        launch.program = PathBuf::from("/fixture/other/codex");
        let folder = record("/fixture/a", ApprovalSubject::WorkspaceTrust, "trusted");
        // The locator finds nothing, and isn't asked.
        codex.store(false).revoke(&launch, &folder).await.unwrap();
        assert_eq!(codex.specs()[0].program, launch.program);
    }

    #[tokio::test]
    async fn revoking_fails_without_codex_or_for_another_subject() {
        let home = tempfile::tempdir().unwrap();
        let codex = Arc::new(FakeCodex::default());
        let store = codex.store(false);
        let launch = launch(home.path());

        let folder = record("/fixture/a", ApprovalSubject::WorkspaceTrust, "trusted");
        let missing = store.revoke(&launch, &folder).await.unwrap_err();
        assert!(matches!(missing, DriverError::Failed(_)), "{missing:?}");

        let server = record("docs", ApprovalSubject::McpServers, "enabled");
        let other = store.revoke(&launch, &server).await.unwrap_err();
        assert!(matches!(other, DriverError::Unsupported { .. }), "{other:?}");
        assert!(codex.specs().is_empty());
    }
}
