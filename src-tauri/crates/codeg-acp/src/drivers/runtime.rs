//! Which copy of its CLI a launch runs (task W1), for the kinds a native
//! driver hosts.
//!
//! One [`NativeClis`] per process, installed at startup ([`install`]) over the
//! runtime store readiness works with ([`open_store`]), so a launch runs what
//! the settings page shows: the instance's binary settings
//! (`agent_binary_settings`), then the detection order of
//! [`crate::runtime_store`]. A session running a copy Codeg installed marks
//! its version in use there, and the first start of a new one is reported
//! back, so a version that can't start is rolled back.
//!
//! With nothing installed (tests) [`installed`] is `None` and a launch keeps
//! the command the registry names.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use codeg_protocol::agent::{AgentInstanceId, ResolvedLaunch};

use crate::acp::error::AcpError;
use crate::agents::manifest::ManifestStore;
use crate::db::service::agent_instance_service;
use crate::db::AppDatabase;
use crate::driver::registry;
use crate::models::agent::AgentType;
use crate::readiness::{load_binary_settings, ManifestCompat};
use crate::runtime_store::{
    self, login_shell_path, Cli, CliOrigin, CliVerdict, DetectRequest, Detection, HostEnv,
    Resolved, RuntimeStore,
};

/// A copy of a CLI [`NativeClis::locate`] chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedCli {
    pub cli: Cli,
    pub program: PathBuf,
    /// Variables this copy needs (`codex.js`'s two).
    pub env: Vec<(String, String)>,
    pub version: String,
    /// Codeg's own copy.
    pub managed: bool,
}

impl From<&Resolved> for LocatedCli {
    fn from(resolved: &Resolved) -> Self {
        Self {
            cli: resolved.cli,
            program: resolved.program.clone(),
            env: resolved.env.clone(),
            version: resolved.version.clone(),
            managed: resolved.is_managed(),
        }
    }
}

/// The process's runtime store: readiness installs into it, launches read it.
/// One per process (it keeps the versions in use in memory).
pub fn open_store(data_dir: &Path) -> Arc<RuntimeStore> {
    let root = RuntimeStore::default_root().unwrap_or_else(|_| data_dir.join("agent-runtimes"));
    Arc::new(RuntimeStore::new(root))
}

/// See the module docs.
pub struct NativeClis {
    db: AppDatabase,
    store: Arc<RuntimeStore>,
    compat: ManifestCompat,
    /// The copies located so far, by program: what a launch that names one
    /// needs besides its path.
    located: Mutex<HashMap<PathBuf, LocatedCli>>,
    /// Codeg's copies running now, by connection.
    running: Mutex<HashMap<String, (Cli, String)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl NativeClis {
    pub fn new(
        db: &AppDatabase,
        store: Arc<RuntimeStore>,
        manifest: &Arc<ManifestStore>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db: AppDatabase {
                conn: db.conn.clone(),
            },
            store,
            compat: ManifestCompat(Arc::clone(manifest)),
            located: Mutex::new(HashMap::new()),
            running: Mutex::new(HashMap::new()),
        })
    }

    /// Capture the login shell's PATH ahead of the first launch (it takes up
    /// to 5 s).
    pub async fn warm_up(&self) {
        login_shell_path().await;
    }

    /// The copy of `instance`'s CLI a launch runs now.
    ///
    /// The errors carry the codes the ACP path gives the same failures:
    /// `sdk_not_installed` and, below the version floor,
    /// `agent_runtime_outdated`.
    pub async fn locate(&self, instance: &AgentInstanceId) -> Result<LocatedCli, AcpError> {
        let kind = instance.kind();
        let Some(cli) = Cli::from_agent_type(kind) else {
            return Err(not_installed(kind));
        };
        let settings = load_binary_settings(&self.db.conn, instance).await;
        let Some(host) = HostEnv::from_process(login_shell_path().await) else {
            return Err(AcpError::PlatformNotSupported(format!(
                "{} has no build for this computer",
                name_of(kind)
            )));
        };
        let detection = runtime_store::detect_or_adopt(&DetectRequest {
            cli,
            source: settings.source,
            explicit_path: settings.explicit_path.as_deref(),
            host: &host,
            store: &self.store,
            compat: &self.compat,
            cwd: None,
        })
        .await;
        let Some(chosen) = detection.chosen.as_ref() else {
            return Err(nothing_usable(kind, &detection));
        };
        let located = LocatedCli::from(chosen);
        lock(&self.located).insert(located.program.clone(), located.clone());
        Ok(located)
    }

    /// The located copy `program` is.
    pub fn located(&self, program: &Path) -> Option<LocatedCli> {
        lock(&self.located).get(program).cloned()
    }

    /// Whether any copy of `kind`'s CLI located so far is still there.
    pub fn any_located(&self, kind: AgentType) -> bool {
        lock(&self.located)
            .values()
            .any(|located| located.cli.agent_type() == kind && located.program.is_file())
    }

    /// `connection_id` runs `program` until the answer is dropped: a copy
    /// Codeg installed is kept, and not replaced, meanwhile.
    pub fn running(self: &Arc<Self>, connection_id: &str, program: &Path) -> RunningCli {
        let located = self.located(program).filter(|located| located.managed);
        if let Some(located) = &located {
            self.mark(connection_id, Some((located.cli, located.version.clone())));
        }
        RunningCli {
            clis: Arc::clone(self),
            connection_id: connection_id.to_owned(),
            located,
        }
    }

    fn mark(&self, connection_id: &str, version: Option<(Cli, String)>) {
        let mut running = lock(&self.running);
        let cli = match version {
            Some((cli, version)) => {
                running.insert(connection_id.to_owned(), (cli, version));
                cli
            }
            None => match running.remove(connection_id) {
                Some((cli, _)) => cli,
                None => return,
            },
        };
        let mut versions: Vec<String> = running
            .values()
            .filter(|(of, _)| *of == cli)
            .map(|(_, version)| version.clone())
            .collect();
        versions.sort();
        versions.dedup();
        // Under `running`, so two connections can't publish their lists out
        // of order.
        self.store.set_in_use(cli, &versions);
    }
}

/// A connection's hold on the copy it runs ([`NativeClis::running`]).
pub struct RunningCli {
    clis: Arc<NativeClis>,
    connection_id: String,
    /// `None` for the user's own copy.
    located: Option<LocatedCli>,
}

impl RunningCli {
    /// A session came up on it.
    pub fn started(&self) {
        let Some(located) = &self.located else { return };
        if let Err(error) = self
            .clis
            .store
            .report_start_success(located.cli, &located.version)
        {
            tracing::warn!(target: "codeg_lib::drivers::runtime",
                cli = %located.cli, version = %located.version, %error,
                "the first start of Codeg's copy could not be recorded");
        }
    }

    /// Its process went away before a session came up.
    pub fn failed_to_start(&self) {
        let Some(located) = &self.located else { return };
        if let Err(error) = self
            .clis
            .store
            .report_start_failure(located.cli, &located.version)
        {
            tracing::warn!(target: "codeg_lib::drivers::runtime",
                cli = %located.cli, version = %located.version, %error,
                "the failed start of Codeg's copy could not be recorded");
        }
    }
}

impl Drop for RunningCli {
    fn drop(&mut self) {
        if self.located.is_some() {
            self.clis.mark(&self.connection_id, None);
        }
    }
}

fn name_of(kind: AgentType) -> String {
    crate::acp::registry::get_agent_meta(kind).name.to_owned()
}

fn not_installed(kind: AgentType) -> AcpError {
    // INVARIANT: the frontend matches "is not installed" (see
    // `commands::acp::verify_agent_installed`).
    AcpError::SdkNotInstalled(format!(
        "{} is not installed. Please install it in Agent Settings.",
        name_of(kind)
    ))
}

/// Why no copy can run, from the first candidate that could have: one too old
/// or known not to work, else one that is there and didn't say its version.
fn nothing_usable(kind: AgentType, detection: &Detection) -> AcpError {
    let name = name_of(kind);
    for candidate in &detection.candidates {
        let version = candidate.version.as_deref().unwrap_or("this version");
        match candidate.verdict {
            CliVerdict::TooOld if candidate.origin == CliOrigin::Managed => {
                let floor = detection.cli.floor_version().unwrap_or_default();
                return AcpError::AgentRuntimeOutdated(format!(
                    "Codeg's copy of {name}, {version}, is too old for this version of Codeg, \
                     which needs {floor} or newer. Install it again in Agent Settings."
                ));
            }
            CliVerdict::TooOld => {
                let floor = detection.cli.floor_version().unwrap_or_default();
                let update = detection
                    .update_command()
                    .map(|command| format!(" Update it with {command}, or"))
                    .unwrap_or_else(|| " Update it, or".to_owned());
                return AcpError::AgentRuntimeOutdated(format!(
                    "{name} {version} at {} is too old for this version of Codeg, which needs \
                     {floor} or newer.{update} use Codeg's copy in Agent Settings.",
                    candidate.path
                ));
            }
            CliVerdict::Broken if candidate.origin == CliOrigin::Managed => {
                return AcpError::protocol(format!(
                    "Codeg's copy of {name}, {version}, is known not to work with Codeg. Install \
                     it again in Agent Settings to get another version."
                ));
            }
            CliVerdict::Broken => {
                return AcpError::protocol(format!(
                    "{name} {version} at {} is known not to work with Codeg. Update it, or use \
                     Codeg's copy in Agent Settings.",
                    candidate.path
                ));
            }
            _ => {}
        }
    }
    let silent = detection.candidates.iter().find(|candidate| {
        matches!(
            candidate.verdict,
            CliVerdict::NotExecutable | CliVerdict::UnreadableVersion
        ) && Path::new(&candidate.path).is_file()
    });
    match silent {
        Some(candidate) => AcpError::protocol(format!(
            "{name} at {} can't be used: {}. Try again, or use Codeg's copy in Agent Settings.",
            candidate.path,
            candidate.detail.as_deref().unwrap_or("it can't be run")
        )),
        None => not_installed(kind),
    }
}

static INSTALLED: OnceLock<Arc<NativeClis>> = OnceLock::new();

/// Use `clis` for the whole process; startup calls it once. `false` when one
/// is in use already: that one stays.
pub fn install(clis: Arc<NativeClis>) -> bool {
    INSTALLED.set(clis).is_ok()
}

/// The process's [`NativeClis`]; `None` until startup installed it.
pub fn installed() -> Option<&'static Arc<NativeClis>> {
    INSTALLED.get()
}

/// [`installed`], when a native driver hosts `kind` and Codeg looks after its CLI:
/// what decides that a launch of `kind` runs a located CLI and not the registry's
/// command. ZCode's is part of an app, and its driver finds it (`acp::zcode`).
pub fn for_kind(kind: AgentType) -> Option<&'static Arc<NativeClis>> {
    let is_located = registry::hosts_natively(kind) && Cli::from_agent_type(kind).is_some();
    is_located.then(installed).flatten()
}

/// What the user set for `kind`'s launches, for those who have no database at
/// hand. Nothing until startup installed it.
pub async fn saved_env(kind: AgentType) -> BTreeMap<String, String> {
    let Some(clis) = installed() else {
        return BTreeMap::new();
    };
    let own = AgentInstanceId::default_for(kind);
    agent_instance_service::env_of(&clis.db.conn, &own).await.unwrap_or_default()
}

/// The version of the CLI `launch` runs, when it was located here
/// (`trust::claude::CliVersionLookup`).
pub fn version_of(launch: &ResolvedLaunch) -> Option<semver::Version> {
    let located = installed()?.located(&launch.program)?;
    semver::Version::parse(&located.version).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::manifest::PINNED_KEYS;
    use crate::db::test_helpers::fresh_in_memory_db;

    async fn clis(root: &Path) -> Arc<NativeClis> {
        let db = fresh_in_memory_db().await;
        let manifest = ManifestStore::load(root.join("manifest.json"), PINNED_KEYS);
        NativeClis::new(
            &db,
            Arc::new(RuntimeStore::new(root.join("agent-runtimes"))),
            &manifest,
        )
    }

    fn copy(program: &str, version: &str, managed: bool) -> LocatedCli {
        LocatedCli {
            cli: Cli::Codex,
            program: PathBuf::from(program),
            env: Vec::new(),
            version: version.to_owned(),
            managed,
        }
    }

    #[tokio::test]
    async fn a_version_is_in_use_while_any_connection_runs_it() {
        let dir = tempfile::tempdir().unwrap();
        let clis = clis(dir.path()).await;
        for located in [
            copy("/store/codex-1", "1.0.0", true),
            copy("/store/codex-2", "2.0.0", true),
            copy("/usr/bin/codex", "3.0.0", false),
        ] {
            lock(&clis.located).insert(located.program.clone(), located);
        }

        let first = clis.running("a", Path::new("/store/codex-1"));
        let second = clis.running("b", Path::new("/store/codex-1"));
        let newer = clis.running("c", Path::new("/store/codex-2"));
        let mine = clis.running("d", Path::new("/usr/bin/codex"));
        assert!(clis.store.is_in_use(Cli::Codex, "1.0.0"));
        assert!(clis.store.is_in_use(Cli::Codex, "2.0.0"));
        assert!(
            !clis.store.is_in_use(Cli::Codex, "3.0.0"),
            "the user's own copy is not Codeg's to keep"
        );

        drop(first);
        assert!(clis.store.is_in_use(Cli::Codex, "1.0.0"), "b still runs it");
        drop(second);
        assert!(!clis.store.is_in_use(Cli::Codex, "1.0.0"));
        assert!(clis.store.is_in_use(Cli::Codex, "2.0.0"));
        drop(newer);
        drop(mine);
        assert!(!clis.store.is_in_use(Cli::Codex, "2.0.0"));
    }

    #[test]
    fn a_missing_cli_reads_as_the_acp_path_says_it() {
        let error = not_installed(AgentType::Codex);
        assert_eq!(error.code(), Some("sdk_not_installed"));
        assert!(error.to_string().contains("is not installed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_that_is_there_and_says_no_version_is_not_called_missing() {
        use crate::runtime_store::{CatalogCompat, Platform, SourceSetting};

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("pi");
        let fails = "#!/bin/sh\necho 'no room left' >&2\nexit 1\n";
        crate::process::write_test_script(&program, fails);
        let host = HostEnv {
            platform: Platform::current().unwrap(),
            home: Some(dir.path().to_path_buf()),
            path: vec![dir.path().to_path_buf()],
            login_shell_path: Vec::new(),
            vars: BTreeMap::new(),
            homebrew_bins: Vec::new(),
            app_dirs: Vec::new(),
            version_manager_dirs: Vec::new(),
        };
        let detection = runtime_store::detect(&DetectRequest {
            cli: Cli::Pi,
            source: SourceSetting::Auto,
            explicit_path: None,
            host: &host,
            store: &RuntimeStore::new(dir.path().join("agent-runtimes")),
            compat: &CatalogCompat,
            cwd: None,
        })
        .await;
        let error = nothing_usable(AgentType::Pi, &detection).to_string();
        assert!(!error.contains("is not installed"), "{error}");
        assert!(error.contains(&*program.to_string_lossy()), "{error}");
        assert!(error.contains("no room left"), "{error}");
    }
}
