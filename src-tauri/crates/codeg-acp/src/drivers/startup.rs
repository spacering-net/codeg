//! Startup wiring of the native drivers (task W1), shared by both entry
//! points: the desktop app (`lib.rs`) and `codeg-server`. [`install`] runs
//! once, after the readiness and sign-in services exist and before
//! `readiness::start`, so the first readiness pass already has the sign-in
//! probes and the shared-folder checks.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};

use super::codex::auth::{CodexAccountLogin, CodexAuthProbe};
use super::codex::pool::CodexPool;
use super::runtime::{self, NativeClis};
use crate::acp::account_moves;
use crate::acp::antigravity_login::AntigravityLogin;
use crate::acp::manager::ConnectionManager;
use crate::acp::registry::{self, AgentDistribution};
use crate::agent_auth::hooks::{
    install_credentials_changed, install_executable_locator, install_readiness_refresh,
    CredentialsChanged, ExecutableLocator, ReadinessRefresh,
};
use crate::agent_auth::SignInService;
use crate::agents::catalog;
use crate::agents::manifest::ManifestStore;
use crate::agents::shadow_home;
use crate::commands::sources::{self, shadow_layout_of, shadow_pair, source_repair_sharing_core};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::readiness::{
    detected_path, install_shared_folders, register_auth_probe, ReadinessService, SharedFolders,
};
use crate::runtime_store::{Cli, RuntimeStore};
use crate::sources::own::FilesAuthProbe;
use crate::sources::stops::{self, LiveStops, Stops};
use crate::trust::{self, TrustStores};
use crate::web::event_bridge::EventEmitter;

/// How long after startup the versions nothing uses are removed: once the
/// sessions being restored have started.
const STORE_CLEANUP_DELAY: Duration = Duration::from_secs(60);

/// What [`install`] wires together.
pub struct Startup<'a> {
    pub db: &'a AppDatabase,
    pub data_dir: PathBuf,
    pub emitter: EventEmitter,
    /// The store `readiness` was built over (`runtime::open_store`).
    pub store: Arc<RuntimeStore>,
    pub manifest: &'a Arc<ManifestStore>,
    pub readiness: &'a Arc<ReadinessService>,
    pub sign_in: &'a SignInService,
    pub manager: ConnectionManager,
}

/// Wire the native drivers in. Call it once, inside the tokio runtime.
pub fn install(startup: Startup<'_>) {
    let Startup {
        db,
        data_dir,
        emitter,
        store,
        manifest,
        readiness,
        sign_in,
        manager,
    } = startup;

    // Which copy of each CLI a launch runs; before the drivers, so no launch
    // finds a kind hosted and its CLI not looked up.
    let clis = NativeClis::new(db, Arc::clone(&store), manifest);
    runtime::install(Arc::clone(&clis));
    tokio::spawn({
        let clis = Arc::clone(&clis);
        async move { clis.warm_up().await }
    });
    // Versions that stopped being active a week ago go here at the latest.
    tokio::spawn(async move {
        tokio::time::sleep(STORE_CLEANUP_DELAY).await;
        store.gc_in_background(Cli::ALL);
    });
    let pool = super::register_builtin();

    // Folder trust, over the same pool.
    trust::install(TrustStores::new(
        &data_dir,
        Arc::new(runtime::version_of),
        pool.clone(),
    ));

    // Who is signed in is told by the agent's files, unless something better is
    // registered for it below.
    for record in catalog::all() {
        register_auth_probe(record.kind, Arc::new(FilesAuthProbe));
    }
    // Sign-in, and who is signed in. Pi signs in from the terminal
    // (`pi auth login`): it has a probe and no in-app sign-in.
    sign_in.register(
        AgentType::Codex,
        Arc::new(CodexAccountLogin::new(pool.clone())),
    );
    register_auth_probe(
        AgentType::Codex,
        Arc::new(CodexAuthProbe::new(pool.clone())),
    );
    register_auth_probe(AgentType::Pi, super::pi::auth::auth_probe());
    sign_in.register(AgentType::ClaudeCode, super::claude::auth::account_login());
    sign_in.register(AgentType::Antigravity, Arc::new(AntigravityLogin));
    register_auth_probe(AgentType::ClaudeCode, super::claude::auth::auth_probe());

    manager.install_history(db.conn.clone(), data_dir.clone());
    // Moving conversations between accounts, and what happens to one whose
    // source stops working.
    account_moves::install(
        manager.clone_ref(),
        &db.conn,
        data_dir.clone(),
        emitter.clone(),
    );
    let live = LiveStops::new(
        manager.clone_ref(),
        AppDatabase {
            conn: db.conn.clone(),
        },
        data_dir.clone(),
        emitter.clone(),
    );
    stops::install(Stops::new(
        AppDatabase {
            conn: db.conn.clone(),
        },
        data_dir.clone(),
        emitter.clone(),
        Arc::new(live),
    ));
    // Removing a source: its sessions, and what the last run left of one.
    sources::install(db, manager.clone_ref(), sign_in.clone(), data_dir.clone());

    // Readiness and sign-in, over the live connections.
    let _ = READINESS.set(Arc::clone(readiness));
    install_readiness_refresh(Arc::new(Refresh(Arc::clone(readiness))));
    install_executable_locator(Arc::new(Locator(clis)));
    install_credentials_changed(Arc::new(LiveConnections { manager, pool }));
    install_shared_folders(Arc::new(CodexShadows {
        db: AppDatabase {
            conn: db.conn.clone(),
        },
        data_dir,
        emitter,
    }));
}

static READINESS: OnceLock<Arc<ReadinessService>> = OnceLock::new();

/// A session of `instance` failed to authenticate: readiness shows it signed
/// out until a probe or the user says otherwise.
pub fn report_auth_failure(instance: &AgentInstanceId) {
    if let Some(readiness) = READINESS.get() {
        readiness.report_auth_failure(instance);
    }
}

/// Readiness, re-probed after a sign-in.
struct Refresh(Arc<ReadinessService>);

#[async_trait]
impl ReadinessRefresh for Refresh {
    async fn refresh(&self, instance: &AgentInstanceId, anew: bool) {
        if !anew {
            self.0.look_again(instance).await;
            return;
        }
        if let Err(error) = self.0.refresh_instance(instance).await {
            tracing::warn!(target: "codeg_lib::drivers::startup",
                %instance, %error, "readiness could not be refreshed after a sign-in");
        }
    }
}

/// The CLI a sign-in runs is the one a launch would: the located copy of a
/// native driver's kind, and for the others what the ACP launch finds. That one
/// need not be on `PATH`: Codeg's own download (Antigravity, Cursor) never is.
struct Locator(Arc<NativeClis>);

#[async_trait]
impl ExecutableLocator for Locator {
    async fn locate(&self, instance: &AgentInstanceId) -> Option<PathBuf> {
        let kind = instance.kind();
        if runtime::for_kind(kind).is_none() {
            return acp_program(kind).await;
        }
        self.0
            .locate(instance)
            .await
            .ok()
            .map(|located| located.program)
    }
}

/// Where the ACP launch of a built-in `kind` finds its CLI.
async fn acp_program(kind: AgentType) -> Option<PathBuf> {
    catalog::record(kind)?;
    let distribution = registry::get_agent_meta(kind).distribution;
    // `uvx` runs the agent; it isn't the agent's CLI.
    if matches!(distribution, AgentDistribution::Uvx { .. }) {
        return None;
    }
    detected_path(kind, &distribution, &runtime::saved_env(kind).await).await
}

/// The live connections, restarted on a new credential once idle.
struct LiveConnections {
    manager: ConnectionManager,
    pool: CodexPool,
}

impl CredentialsChanged for LiveConnections {
    fn on_credentials_changed(&self, binding: &CredentialBinding) {
        self.manager.credentials_changed(binding, &self.pool);
    }
}

/// The accounts whose Codex home is a shadow of another's
/// (`agents::shadow_home`).
struct CodexShadows {
    db: AppDatabase,
    data_dir: PathBuf,
    emitter: EventEmitter,
}

#[async_trait]
impl SharedFolders for CodexShadows {
    async fn has_conflict(&self, instance: &AgentInstanceId) -> bool {
        let Some(layout) = shadow_layout_of(instance.kind()) else {
            return false;
        };
        let (shadow, base) = match shadow_pair(&self.db, &self.data_dir, instance).await {
            Ok(Some((shadow, base, _))) => (shadow, base),
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::drivers::startup",
                    %instance, error = %error.message, "the shared folder can't be resolved");
                return false;
            }
        };
        // What a launch would refuse to start over is a conflict.
        tokio::task::spawn_blocking(move || {
            shadow_home::conflicts(&shadow, &base, layout)
                .map_or(true, |conflicts| !conflicts.is_empty())
        })
        .await
        .unwrap_or(false)
    }

    async fn repair(&self, instance: &AgentInstanceId) -> Result<(), String> {
        source_repair_sharing_core(&self.db, &self.emitter, &self.data_dir, instance.clone())
            .await
            .map_err(|error| error.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::binary_cache;

    /// Codeg's own download is on nobody's `PATH`: signing in by the command's
    /// name found nothing, or Antigravity's IDE.
    #[tokio::test]
    async fn a_sign_in_runs_the_copy_that_codeg_downloaded() {
        let home = tempfile::tempdir().unwrap();
        let vars = ["CODEG_HOME", "HOME"].map(|name| (name, Some(home.path())));
        temp_env::async_with_vars(vars, async {
            let kind = AgentType::Antigravity;
            let key = binary_cache::agent_cache_key(kind);
            // Newer than one in this computer's own cache, which is read, too.
            let dir = binary_cache::binary_dir(&key, "9999.0.0").unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            let program = dir.join(binary_cache::executable_file_name("antigravity"));
            // What a program of this system begins with.
            let header: &[u8] = if cfg!(target_os = "macos") {
                &[0xCF, 0xFA, 0xED, 0xFE]
            } else if cfg!(windows) {
                b"MZ\0\0"
            } else {
                b"\x7FELF"
            };
            std::fs::write(&program, header).unwrap();
            assert_eq!(acp_program(kind).await, Some(program));
        })
        .await;
    }
}
