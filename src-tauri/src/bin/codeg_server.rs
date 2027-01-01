use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use codeg_lib::app_state::AppState;
use codeg_lib::extensions::runtime::process::{
    listen_for_exit_signals, shut_down_server, ExitCause, ExitTrigger,
};
use codeg_lib::web::event_bridge::{EventEmitter, WebEventBroadcaster};
use codeg_lib::web::{
    addresses_for_bind, advertise_host, find_static_dir_standalone, resolve_persisted_server_token,
    WebServerState,
};

/// Where the process is between startup and the hand-over to the shutdown
/// path (see `async_main`): [`STARTING`] until `async_main` reaches it
/// ([`SERVING`]), or [`EXITING`] once the standalone stdin watchdog ended the
/// process during startup. Each side moves it out of `STARTING` with one
/// compare-and-swap, so exactly one of them owns the exit.
static PHASE: AtomicU8 = AtomicU8::new(STARTING);
const STARTING: u8 = 0;
const SERVING: u8 = 1;
const EXITING: u8 = 2;

fn main() -> ExitCode {
    // Capture our own executable path before anything can rename it (an
    // in-place upgrade swaps the binary mid-run; `current_exe()` would then
    // resolve to a `" (deleted)"` path on Linux). Cheap, single-shot.
    codeg_lib::update::runtime::prime_self_exe();

    // Support --version flag
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    // `--supervise`: run as the process supervisor that owns the worker's
    // lifecycle (PID 1 in Docker). It spawns `codeg-server` without this
    // flag and relaunches it after an in-place upgrade. Never returns.
    if args.iter().any(|a| a == "--supervise") {
        // Where the worker's database is: a failed upgrade gives it back.
        pin_data_dir();
        // This mode never reaches init_server(); install a stderr-only
        // subscriber so the supervisor's diagnostics still reach Docker logs.
        let _log_guard = codeg_lib::logging::init::init_stderr_only();
        codeg_lib::supervise::run();
    }

    // When invoked as a git credential helper (by the script written via
    // `git_credential::create_credential_helper_script`), respond to git's
    // credential protocol on stdin and exit. Mirrors the desktop binary's
    // early-exit in `main.rs` so server deployments don't accidentally try
    // to start a second server instance per `git credential` invocation.
    if args.iter().any(|a| a == "--credential-helper") {
        // Subprocess mode, before init_server(): stderr-only subscriber so
        // helper diagnostics aren't dropped, while stdout stays the git
        // credential protocol channel.
        let _log_guard = codeg_lib::logging::init::init_stderr_only();
        codeg_lib::git_credential::run_credential_helper();
        return ExitCode::SUCCESS;
    }

    // A Windows self-update relaunch starts while the server it replaces is
    // still exiting — with the port, the data directory's lock and the
    // database still its own. Wait it out before touching any of them. The
    // marker goes either way so nothing this server starts inherits it; like
    // the `set_var`s below, before any thread exists.
    codeg_lib::update::runtime::wait_for_predecessor_exit(std::time::Duration::from_secs(30));
    std::env::remove_var(codeg_lib::update::runtime::ENV_REEXEC_PREDECESSOR_PID);

    // PATH initialisation MUST happen before the tokio runtime is created.
    // std::env::set_var is not thread-safe (unsafe in Rust edition 2024);
    // #[tokio::main] would spawn worker threads before we reach this point.
    codeg_lib::process::ensure_node_in_path();
    codeg_lib::process::ensure_user_npm_prefix_in_path();

    let resolved_data_dir = pin_data_dir();
    // This process's `codeg-cli` discovery file, for everything it starts: a
    // CLI run from one of its terminals or agents connects back to THIS
    // runtime, not to whichever else shares the data directory. Overrides a
    // value inherited from a runtime this one was started from.
    std::env::set_var(
        codeg_lib::cli_run::discovery::ENDPOINT_FILE_ENV,
        codeg_lib::cli_run::discovery::file_for(&resolved_data_dir, std::process::id()),
    );

    // The codeg-cli installed beside this server, for everything it starts
    // (`cli_run::shim`): the matching one, whatever else is on their PATH.
    if let Some(cli) = codeg_lib::update::runtime::self_exe()
        .parent()
        .map(|dir| dir.join(if cfg!(windows) { "codeg-cli.exe" } else { "codeg-cli" }))
        .filter(|p| p.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
    {
        std::env::set_var(codeg_lib::cli_run::shim::CLI_ENV, cli);
    }

    // Install the logging subscriber now that CODEG_DATA_DIR is pinned (the logs
    // dir resolves from it). Doing it here — before the first server diagnostic
    // below — captures even the CODEG_HOME warning and the FATAL upload-quota
    // abort. Hold the guard for the whole process so buffered file lines flush
    // on a graceful exit.
    let _log_guard = codeg_lib::logging::init::init_server();

    // What the agents' CLIs would read from the environment in a terminal of
    // this user. PATH stays the one this process was given.
    codeg_base::login_shell::init_keep_path(&codeg_acp::sources::own::shell_names());

    // `CODEG_HOME` overrides `CODEG_DATA_DIR` for uploads/pets inside
    // `paths::codeg_*_root` (legacy `~/.codeg/` layout). If both are set
    // and resolve to different roots, the database and uploads land on
    // different filesystems — a silent split. Warn loudly so the
    // operator notices before relying on a backup or volume mount that
    // only covers one of them.
    if let Some(home) = std::env::var_os("CODEG_HOME").filter(|s| !s.is_empty()) {
        let home_path = codeg_lib::git_credential::absolutize(std::path::Path::new(&home));
        if home_path != resolved_data_dir {
            tracing::warn!(
                "[paths][WARN] CODEG_HOME ({}) and CODEG_DATA_DIR ({}) point at different roots. \
                 Uploads/pets follow CODEG_HOME; the database follows CODEG_DATA_DIR. \
                 Unset one or align them to avoid split state.",
                home_path.display(),
                resolved_data_dir.display()
            );
        }
    }

    // Strict-mode quota validation runs before any I/O. Failing fast
    // here means a misconfigured strict deployment never reaches the
    // tokio runtime, never binds a port, and never persists config —
    // the operator sees the FATAL line and a clean exit code 2.
    codeg_lib::web::handlers::files::log_upload_quota_config_at_startup();
    if let Err(err) = codeg_lib::web::handlers::files::validate_upload_quota_config() {
        tracing::error!("[uploads][FATAL] {err}; aborting startup.");
        // Return (don't process::exit) so `_log_guard` drops on the way out and
        // flushes the non-blocking file appender before the process ends.
        return ExitCode::from(2);
    }

    // The opt-in proxy-JWT authentication is all-or-nothing: a half-set or
    // misspelled configuration aborts here rather than serving with an
    // authentication the operator did not mean (see `web::proxy_auth`).
    let proxy_auth_config = match codeg_lib::web::proxy_auth::ProxyAuthConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            tracing::error!("[AUTH][FATAL] {err}; aborting startup.");
            return ExitCode::from(2);
        }
    };

    // Before anything opens the database (see `runtime_lock`): every server
    // shares the data directory, and waits while a `codeg-cli --standalone`
    // server has it — which itself takes it alone, or leaves untouched.
    // First, whether anyone is there at all (used once the database is open).
    let alone_since = codeg_lib::runtime_lock::alone_since(&resolved_data_dir);
    let exclusive = std::env::var(codeg_lib::runtime_lock::EXCLUSIVE_ENV).is_ok_and(|v| v == "1");
    let runtime_lock = match codeg_lib::runtime_lock::hold_for_server(&resolved_data_dir) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            tracing::error!(
                "[SERVER] {} is in use by another codeg; a --standalone server needs it alone",
                resolved_data_dir.display()
            );
            return ExitCode::from(codeg_lib::runtime_lock::BUSY_EXIT_CODE);
        }
        Err(e) if exclusive => {
            tracing::error!(
                "[SERVER][FATAL] cannot take {} alone: {e}",
                resolved_data_dir.display()
            );
            return ExitCode::from(1);
        }
        Err(e) if codeg_lib::runtime_lock::locking_unsupported(&e) => {
            tracing::warn!(
                "[SERVER][WARN] {} cannot lock files ({e}); going on without, so a \
                 `codeg-cli --standalone` there would not see this server",
                resolved_data_dir.display()
            );
            None
        }
        Err(e) => {
            // Not run unlocked: a private server could be using the database.
            tracing::error!(
                "[SERVER][FATAL] cannot lock {} for this runtime: {e}",
                resolved_data_dir.display()
            );
            return ExitCode::from(1);
        }
    };
    // Which of the runtimes here this is (mirrors lib.rs setup).
    if let Err(e) = codeg_lib::runtimes::start(&resolved_data_dir) {
        tracing::warn!("[SERVER][WARN] this runtime has no lock of its own: {e}");
    }

    // Once the server is about to serve, every way it is asked to end fires
    // this one trigger, and `async_main` then takes the one shutdown path
    // (plan §5, deltas D54). Before that, an exit ends the process at once,
    // as it always did: startup may wait on the network or a lock far longer
    // than a container's stop grace.
    let exit = ExitTrigger::new();
    // A `codeg-cli --standalone` server ends with the codeg-cli that started
    // it: its stdin closes when that process is gone, a crash included.
    if std::env::var(codeg_lib::runtime_lock::EXIT_ON_STDIN_EOF_ENV).is_ok_and(|v| v == "1") {
        let trigger = exit.clone();
        let endpoint =
            codeg_lib::cli_run::discovery::file_for(&resolved_data_dir, std::process::id());
        std::thread::spawn(move || {
            use std::io::Read;
            let mut stdin = std::io::stdin();
            let mut sink = [0u8; 256];
            while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
            if PHASE
                .compare_exchange(STARTING, EXITING, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                trigger.trigger(ExitCause::StdinClosed);
                return;
            }
            // Still starting: nothing the shutdown path ends has started yet
            // (CLI access and the extensions start at the hand-over). The
            // files `exit` would leave behind go first.
            let _ = std::fs::remove_file(&endpoint);
            #[cfg(unix)]
            let _ = std::fs::remove_file(
                codeg_lib::acp::delegation::listener::default_socket_path(&std::env::temp_dir()),
            );
            std::process::exit(0);
        });
    }

    // From here on the database may change. A start that fails, a panic
    // included, puts it back if this version is on trial. It has the lock,
    // which is held until the process ends.
    let trial = codeg_lib::update::database::Trial::new(&resolved_data_dir, runtime_lock);
    // `main` returns the worker's exit code so `_log_guard` drops here — after
    // the runtime finishes — flushing any buffered file logs on a clean exit.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to build tokio runtime");
    let code = runtime.block_on(async_main(proxy_auth_config, exit, alone_since));
    // Ends what still uses the database, before the trial does.
    drop(runtime);
    if code == ExitCode::SUCCESS {
        trial.passed();
    }
    code
}

async fn async_main(
    proxy_auth_config: Option<codeg_lib::web::proxy_auth::ProxyAuthConfig>,
    exit: ExitTrigger,
    alone_since: Option<chrono::DateTime<chrono::Utc>>,
) -> ExitCode {
    // The personal agent's hooks into the ACP layer and the board.
    // Process-wide and stateless until the agent's host is built, so first,
    // before anything could call through them.
    codeg_lib::personal_agent::bridge::install_hooks();

    // Sweep stale ACP binary cache trash (rename-aside fallback artifacts).
    // Detached OS thread: cannot block startup, panics are caught and dropped,
    // errors are silenced, no subprocesses spawned.
    std::thread::spawn(|| {
        let _ = std::panic::catch_unwind(|| {
            codeg_lib::acp::binary_cache::migrate_legacy_root();
            codeg_lib::sweep_acp_binary_trash();
            codeg_lib::sweep_acp_scratch_dirs();
        });
    });

    let port: u16 = std::env::var("CODEG_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3080);
    let host = std::env::var("CODEG_HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    // CODEG_DATA_DIR was already resolved and absolutized in `main()` so
    // all path resolvers across the process see the same root. Read it
    // back rather than re-deriving the default.
    let data_dir =
        PathBuf::from(std::env::var("CODEG_DATA_DIR").expect("CODEG_DATA_DIR set by main()"));
    let static_dir_env = std::env::var("CODEG_STATIC_DIR").ok();

    let static_dir = find_static_dir_standalone(static_dir_env.as_deref());
    let app_version = env!("CARGO_PKG_VERSION");

    // Staged-upgrade marker lifecycle. The marker is a proof token: it stays on
    // disk for the whole trial window so a second self-update is refused while
    // this freshly-swapped version is still unproven (re-swapping would clobber
    // the only good `.bak` and make a trial-failure rollback restore the
    // unproven version).
    if codeg_lib::update::runtime::is_supervised() {
        // Supervised trial: if this launch is the trial of a freshly-swapped
        // version (marker present), keep the marker until we have stayed up
        // past the trial window — at which point the upgrade is proven and the
        // marker is cleared so future updates are allowed again. The supervisor
        // only peeks at the marker to set probation; clearing is the worker's
        // job. If this version can't survive the window the supervisor rolls it
        // back first (which clears the marker), so this task never fires.
        if codeg_lib::update::install::upgrade_staged() {
            let trial = codeg_lib::update::runtime::upgrade_trial_secs();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(trial)).await;
                let _ = codeg_lib::update::install::take_upgrade_staged();
            });
        }
    } else {
        // Standalone (non-supervised) self-update re-execs this binary in place,
        // with no supervisor and thus no trial/rollback. Clear the marker on
        // startup so a re-exec'd upgrade doesn't leave it behind and block every
        // future update with "already staged".
        let _ = codeg_lib::update::install::take_upgrade_staged();
    }

    tracing::info!("[SERVER] codeg-server v{}", app_version);
    tracing::info!("[SERVER] Data directory: {}", data_dir.display());
    tracing::info!("[SERVER] Static directory: {}", static_dir.display());

    // Initialize database
    let db = codeg_lib::db::init_database(&data_dir, app_version)
        .await
        .expect("Failed to initialize database");
    codeg_lib::native_cutover::run(&db.conn).await;
    codeg_lib::source_conversion::run(&db.conn, &data_dir).await;
    // Where each account keeps its history (mirrors lib.rs setup).
    codeg_lib::commands::conversations::install_history_source(Arc::new(
        codeg_lib::commands::history_transcript::StoredSegments::new(data_dir.clone()),
    ));

    // Logging phase 2: override the default level from the persisted
    // `logging.level` now that the DB is open. Phase 3 (wiring the emitter)
    // happens once AppState exists, below.
    codeg_lib::logging::init::apply_persisted_level(&db.conn).await;

    // Resolve the access token *after* the DB is up so a generated token can be
    // persisted and reused across restarts (a self-update restart must not
    // rotate it). An empty/whitespace CODEG_TOKEN is treated as unset.
    let mut token_generated = false;
    let token = resolve_persisted_server_token(
        &db.conn,
        std::env::var("CODEG_TOKEN").ok(),
        &mut token_generated,
    )
    .await;
    if token_generated {
        // Operator-facing startup notice on stderr ONLY: the access token is a
        // bearer credential and must never enter the durable log files or the
        // in-app log viewer. `eprintln!` bypasses the tracing sinks (file +
        // ring buffer); only the local terminal / Docker stderr sees it.
        eprintln!(
            "[SERVER] No CODEG_TOKEN set; generated an access token (persisted): {token}"
        );
        eprintln!("[SERVER] Pin your own by setting the CODEG_TOKEN environment variable.");
    }

    // Restore and apply saved system proxy settings before any network operation.
    // reqwest clients (including the LazyLock in check_app_update) cache the proxy
    // config at build time, so this must run before the first one is constructed.
    codeg_lib::init_proxy_from_db(&db.conn).await;
    // The usage-limit switches hold from the first session on.
    codeg_lib::usage_limits::service::init(&db.conn).await;

    // "Experimental: Extensions", read once (mirrors lib.rs setup): the
    // extension host built below follows this switch, and only
    // `set_experimental_feature` moves it from here on.
    let extensions_switch =
        codeg_lib::commands::experimental::ExtensionsSwitch::load(&db.conn).await;

    // Create shared broadcaster + internal ACP event bus.
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let event_bus_metrics = Arc::new(codeg_lib::acp::EventBusMetrics::default());
    let acp_event_bus = Arc::new(codeg_lib::acp::InternalEventBus::new(
        event_bus_metrics.clone(),
    ));
    let emitter = EventEmitter::web_only(broadcaster.clone(), acp_event_bus.clone());

    // Build AppState
    let pet_state_handle = codeg_lib::pet_state_mapper::new_pet_state_handle();
    let connection_manager = codeg_lib::app_state::default_connection_manager();
    let cli_runs = codeg_lib::cli_run::service::CliRunService::new(
        &db,
        &connection_manager,
        emitter.clone(),
        acp_event_bus.clone(),
        data_dir.clone(),
        codeg_lib::cli_run::wire::RuntimeKind::Server,
    );
    let cli_access = codeg_lib::cli_run::listener::CliAccess::new(cli_runs.clone(), data_dir.clone());
    // The extension system (mirrors lib.rs setup), dormant while the switch is
    // off: built before anything that could launch an agent or answer a
    // command, its bridges into the lower crates installed first, its loopback
    // routes handed to the listener before it starts; started further down.
    let terminal_manager = codeg_lib::app_state::default_terminal_manager();
    let chat_channel_manager = codeg_lib::app_state::default_chat_channel_manager();
    let extensions = codeg_lib::extensions::ExtensionHost::new(
        codeg_lib::extensions::HostServices::new(
            &db,
            emitter.clone(),
            acp_event_bus.clone(),
            &connection_manager,
            &chat_channel_manager,
            &terminal_manager,
            data_dir.clone(),
        ),
        extensions_switch.clone(),
    );
    // IM channel sessions are under the channel's own permission policy
    // (plan deltas D11).
    extensions.install_process_bridges(Some(chat_channel_manager.explicit_permission_policy()));
    cli_access.attach_extensions(extensions.clone());
    codeg_lib::personal_agent::host::pin_data_dir(data_dir.clone());
    let codeg_lib::app_state::CollabStack {
        collab,
        assistants,
        tokens: delegation_tokens,
        socket_path: delegation_socket_path,
        feedback: feedback_config,
        question: question_config,
        session_info: session_info_config,
        chat_authoring: chat_authoring_config,
        browser_tools: browser_tools_config,
        computer_tools: computer_tools_config,
    } = codeg_lib::app_state::build_collab_stack(
        &connection_manager,
        db.conn.clone(),
        data_dir.clone(),
        emitter.clone(),
    );
    // Agent sign-in flows (task B8).
    let sign_in = Arc::new(codeg_lib::agent_auth::SignInService::new(
        codeg_lib::db::AppDatabase {
            conn: db.conn.clone(),
        },
        data_dir.clone(),
        terminal_manager.clone_ref(),
        emitter.clone(),
    ));
    // Agent readiness (mirrors lib.rs setup): the compatibility manifest is
    // read from its cache once and fetched again in the background; the
    // first readiness pass runs in the background too.
    let compat_manifest = codeg_lib::readiness::load_compat_manifest(&data_dir);
    let runtime_store = codeg_lib::drivers::runtime::open_store(&data_dir);
    let readiness = codeg_lib::readiness::ReadinessService::production(
        &db,
        &data_dir,
        emitter.clone(),
        terminal_manager.clone_ref(),
        &compat_manifest,
        runtime_store.clone(),
    );
    // The agents with a native driver run on it (mirrors lib.rs).
    codeg_lib::drivers::startup::install(codeg_lib::drivers::startup::Startup {
        db: &db,
        data_dir: data_dir.clone(),
        emitter: emitter.clone(),
        store: runtime_store,
        manifest: &compat_manifest,
        readiness: &readiness,
        sign_in: &sign_in,
        manager: connection_manager.clone_ref(),
    });
    codeg_lib::readiness::start(&readiness, &compat_manifest, || {
        codeg_lib::update::version::manifest_client().unwrap_or_default()
    });
    let state = Arc::new(AppState {
        voice: codeg_lib::voice::VoiceService::new(db.conn.clone(), emitter.clone()),
        db,
        connection_manager,
        terminal_manager,
        event_broadcaster: broadcaster,
        acp_event_bus: acp_event_bus.clone(),
        emitter,
        data_dir,
        web_server_state: WebServerState::new(),
        chat_channel_manager,
        workspace_transfer: Arc::new(
            codeg_lib::workspace_transfer::WorkspaceTransferManager::new_from_env(),
        ),
        pet_state: pet_state_handle.clone(),
        collab: collab.clone(),
        delegation_tokens: delegation_tokens.clone(),
        delegation_socket_path: delegation_socket_path.clone(),
        feedback_config: feedback_config.clone(),
        question_config: question_config.clone(),
        session_info_config: session_info_config.clone(),
        chat_authoring_config: chat_authoring_config.clone(),
        browser_tools_config: browser_tools_config.clone(),
        computer_tools_config: computer_tools_config.clone(),
        computer_service: std::sync::OnceLock::new(),
        system_op_lock: codeg_lib::app_state::default_system_op_lock(),
        update_state: codeg_lib::app_state::default_update_state(),
        cli_runs,
        cli_access,
        extensions_switch: extensions_switch.clone(),
        extensions,
        direct_pairing: codeg_lib::web::direct_pairing::DirectPairing::global().clone(),
        relay_runtime: std::sync::OnceLock::new(),
        sign_in,
        readiness,
        compat_manifest,
    });

    // Broadcast every turn's end, so each client sees the conversation turn
    // unread (mirrors lib.rs setup).
    codeg_lib::commands::conversations::install_turn_end_broadcast(
        state.emitter.clone(),
        state.db.conn.clone(),
    );
    // A switch to another agent that a crash cut off, before the turns it cut
    // off (mirrors lib.rs setup).
    codeg_lib::moves::recover_agent_switches(&state.db.conn, alone_since).await;
    // What a crash left running, isn't (mirrors lib.rs setup).
    codeg_lib::commands::conversations::repair_left_running(
        &state.emitter,
        &state.db.conn,
        alone_since,
    )
    .await;
    // What the run before says of it is read next (mirrors lib.rs setup).
    codeg_acp::sources::after_restart::begin(
        &state.connection_manager,
        &state.db.conn,
        alone_since,
    )
    .await;
    state
        .connection_manager
        .install_chat_channel(state.chat_channel_manager.clone_ref());

    // Logging phase 3: wire the emitter so the Logs viewer's live tail
    // (`logs://appended`) reaches WS clients.
    codeg_lib::logging::attach_event_emitter(state.emitter.clone());
    // An upgrade by a version older than voice input leaves its engine out.
    codeg_lib::update::speech::restore_in_background(
        state.data_dir.clone(),
        state.system_op_lock.clone(),
    );

    // Apply the persisted collaboration settings before the listener starts
    // accepting, so even the first companion request sees them.
    codeg_lib::commands::delegation::apply_persisted_config(&state.db.conn, &collab)
        .await;
    // Same for the live-feedback enable flag, so the first companion launch
    // sees the operator's configured behavior.
    codeg_lib::commands::feedback::apply_persisted_feedback_config(
        &state.db.conn,
        &feedback_config,
    )
    .await;
    // Same for the ask-user-question enable flag.
    codeg_lib::commands::question::apply_persisted_question_config(
        &state.db.conn,
        &question_config,
    )
    .await;
    // Same for the get-session-info enable flag.
    codeg_lib::commands::session_info::apply_persisted_session_info_config(
        &state.db.conn,
        &session_info_config,
    )
    .await;
    // Same for the chat-authoring flags, so the first companion launch knows
    // whether to advertise `create_automation` / `create_work_task`.
    codeg_lib::commands::chat_authoring::apply_persisted_chat_authoring_config(
        &state.db.conn,
        &chat_authoring_config,
    )
    .await;
    // And the browser-tools switch, so the popover reports it truthfully.
    // Server mode never advertises the group (there are no native tabs here),
    // but the flag is one setting shared by both runtimes.
    codeg_lib::commands::browser_tools::apply_persisted_browser_tools_config(
        &state.db.conn,
        &state.browser_tools_config,
    )
    .await;
    // And the computer-use switches: the popover reports them, and — where
    // the person running this server lets it share the screen it runs on —
    // the computer service below starts from them.
    codeg_lib::commands::computer_tools::apply_persisted_computer_tools_config(
        &state.db.conn,
        &state.computer_tools_config,
    )
    .await;
    // The generative-UI skill's central copy, and the move from 0.35.0's
    // `json-render`: before the server takes a request, so the move can never
    // undo a change made on the settings page.
    codeg_lib::commands::generative_ui::install_generative_ui_skill(&state.db.conn).await;
    // Computer use: only where whoever runs this server says so, by
    // CODEG_COMPUTER_USE — the server's web clients then share this
    // machine's windows with agents, and Stop them, from the panel. Nothing
    // else here can: a web client holds the token, not the machine.
    if computer_use_requested() {
        let service = codeg_lib::commands::computer::ComputerService::start(
            codeg_lib::commands::computer::ComputerHost::Server {
                broadcaster: state.event_broadcaster.clone(),
                emitter: state.emitter.clone(),
            },
            state.computer_tools_config.clone(),
        );
        let _ = state.computer_service.set(service);
        eprintln!(
            "[SERVER] Computer use is offered (CODEG_COMPUTER_USE): this server's web clients \
             may share this machine's windows with agents."
        );
        if !has_desktop_session() {
            tracing::warn!(
                "[SERVER] CODEG_COMPUTER_USE is set, but this process does not look like it \
                 runs in a desktop session; computer use will report what stops it"
            );
        }
    }
    // A server an earlier install.ps1 put in %LOCALAPPDATA%\codeg shares that
    // folder with the desktop app once it is installed there too: each
    // install replaces the other's codeg-mcp.exe, codeg-computer-helper.exe
    // and web\. install.ps1 moves the server out.
    #[cfg(windows)]
    if std::env::current_exe().is_ok_and(|exe| beside_the_desktop_app(&exe)) {
        eprintln!(
            "[SERVER] This codeg-server is in the codeg desktop app's folder, where each \
             replaces the other's codeg-mcp.exe, codeg-computer-helper.exe and web\\. Re-run \
             install.ps1 to move it to %LOCALAPPDATA%\\codeg-server."
        );
    }
    // Before accepting connections: keep ACP model terminal fallbacks aligned
    // with the same default-shell preference the built-in terminal uses, and
    // seed the command-color opt-in that every launch env is built from.
    let terminal_shell_config = state.connection_manager.terminal_shell_config();
    codeg_lib::commands::system_settings::apply_persisted_terminal_settings(
        &state.db.conn,
        &terminal_shell_config,
    )
    .await;

    // Spawn the delegation listener so companion processes can round-trip
    // through the broker. Path is PID-scoped, so the listener owns it for
    // the lifetime of the process.
    {
        let listener = codeg_lib::acp::delegation::listener::DelegationListener::new(
            collab,
            assistants,
            delegation_tokens,
            Arc::new(codeg_lib::acp::manager::ConnectionManagerParentLookup {
                manager: Arc::new(state.connection_manager.clone_ref()),
            }),
            Arc::new(codeg_lib::acp::manager::ConnectionManagerFeedbackLookup {
                manager: Arc::new(state.connection_manager.clone_ref()),
            }),
            Arc::new(codeg_lib::acp::manager::ConnectionManagerQuestionLookup {
                manager: Arc::new(state.connection_manager.clone_ref()),
            }),
            Arc::new(codeg_lib::commands::session_info::DbSessionInfoLookup::new(
                Arc::new(codeg_lib::db::AppDatabase {
                    conn: state.db.conn.clone(),
                }),
            )),
            Arc::new(codeg_lib::work_task::EngineWorkTaskTools),
            Arc::new(codeg_lib::commands::chat_authoring::DbChatAuthoring::new(
                Arc::new(codeg_lib::db::AppDatabase {
                    conn: state.db.conn.clone(),
                }),
                state.emitter.clone(),
                chat_authoring_config.clone(),
            )),
            // No native webviews in this process: what a web user sees in a
            // "browser tab" is an iframe their own browser renders, which
            // nothing here can reach.
            Arc::new(codeg_lib::acp::browser_tools::NoBrowserTabs),
            // The screen this server runs on, where it is let share it
            // (`CODEG_COMPUTER_USE`); none otherwise.
            match state.computer_service.get() {
                Some(service) => Arc::new(codeg_lib::commands::computer::McpComputerTools::new(
                    service.clone(),
                ))
                    as Arc<dyn codeg_lib::acp::computer_tools::ComputerToolAccess>,
                None => Arc::new(codeg_lib::acp::computer_tools::NoComputerDesktop),
            },
            Arc::new(codeg_lib::acp::result_tool::ConnectionManagerResultLookup {
                manager: Arc::new(state.connection_manager.clone_ref()),
            }),
        );
        // Bind through the service handle rather than a bare `listener.run`
        // spawn: it keeps the bind error and the accept-loop handle around, so
        // the workspace status indicator can report why the broker socket is
        // down and rebind it without restarting the server.
        let service = codeg_lib::acp::delegation::service::DelegationService::new(
            listener,
            delegation_socket_path.clone(),
        );
        codeg_lib::acp::delegation::service::install(service.clone());
        tokio::spawn(async move {
            if let Err(e) = service.start().await {
                tracing::error!("[delegation] listener failed to start: {e}");
            }
        });
    }

    // The skills engine's startup work in the central store
    // (`~/.codeg/skills/`): finish what a crash left half-moved, move older
    // backups aside, extract the bundled Experts and Science skills, reconcile
    // the link record — each step under the skills lock, shared with a desktop
    // app of the same user. Runs in the background; failures are logged but
    // non-fatal.
    tokio::spawn(codeg_lib::skills::startup::run(state.emitter.clone()));

    // Start chat channel background tasks (event subscriber, command dispatcher, scheduler, auto-connect)
    state
        .chat_channel_manager
        .start_background(
            state.event_broadcaster.clone(),
            state.acp_event_bus.clone(),
            state.db.conn.clone(),
            state.data_dir.clone(),
            state.connection_manager.clone_ref(),
            state.emitter.clone(),
        )
        .await;

    // Spawn the LifecycleSubscriber for cross-connection DB writes.
    tokio::spawn(codeg_lib::lifecycle_subscriber_task(
        state.db.conn.clone(),
        state.connection_manager.clone_ref(),
        state.acp_event_bus.clone(),
    ));

    // Spawn the desktop pet state mapper so server-mode browsers viewing
    // /pet receive `pet://state` and `pet://oneshot` over the WebSocket
    // bridge, just like the Tauri webview does in desktop mode. ACP events
    // come through the typed bus; folder/app side-channels stay on the
    // JSON broadcaster.
    tokio::spawn(codeg_lib::pet_state_mapper::pet_state_subscriber_task(
        state.acp_event_bus.clone(),
        state.event_broadcaster.clone(),
        state.emitter.clone(),
        pet_state_handle,
    ));

    // The inbox's aggregator: every client's phone UI hears `inbox://changed`.
    tokio::spawn(codeg_lib::inbox_sessions::inbox_subscriber_task(
        state.acp_event_bus.clone(),
        state.event_broadcaster.clone(),
        state.emitter.clone(),
        state.connection_manager.clone_ref(),
        state.db.conn.clone(),
    ));

    // Spawn the idle sweep so connections abandoned without an explicit
    // disconnect (e.g. browser tab closed, panic survivors) are reaped.
    // Override the 60-second default via `CODEG_ACP_IDLE_TIMEOUT_SECS`
    // (set to `0` to disable).
    if let Some(idle_timeout) = codeg_lib::idle_timeout_from_env() {
        tokio::spawn(codeg_lib::idle_sweep_task(
            state.connection_manager.clone_ref(),
            idle_timeout,
            std::time::Duration::from_secs(codeg_lib::SWEEP_INTERVAL_SECS),
        ));
    }

    // Reclaim scratch directories lost track of mid-session. Deliberately NOT
    // gated on `idle_timeout_from_env` like the sweep above: setting
    // `CODEG_ACP_IDLE_TIMEOUT_SECS=0` disables idle disconnects, not disk
    // reclamation.
    tokio::spawn(codeg_lib::scratch_sweep_task());

    // Office watch preview servers: reap dead children + ref0 stragglers.
    if let Some(idle_timeout) = codeg_lib::office_watch::idle_timeout_from_env() {
        tokio::spawn(codeg_lib::office_watch::office_watch_idle_sweep_task(
            idle_timeout,
            std::time::Duration::from_secs(codeg_lib::office_watch::SWEEP_INTERVAL_SECS),
        ));
    }

    // Automation engine (mirrors lib.rs setup): manual + scheduled fires,
    // event-bus completion, reconcile, boot recovery. One per process.
    let automations = codeg_lib::automation::build_engine(
        codeg_lib::db::AppDatabase {
            conn: state.db.conn.clone(),
        },
        state.connection_manager.clone_ref(),
        state.emitter.clone(),
        state.acp_event_bus.clone(),
        state.data_dir.clone(),
    );
    if let Some(engine) = &automations {
        codeg_acp::sources::stops::install_owners(engine.clone());
        tokio::spawn(codeg_lib::automation::run_automation_engine(engine.clone()));
    }

    // Headless `codeg-cli` runs (mirrors lib.rs setup): the policy backstop
    // here; the loopback listener and its discovery file once the server has
    // its own socket (below), so a server that fails to start publishes none.
    state.cli_runs.spawn_background();

    // The search over conversations (mirrors lib.rs setup).
    tokio::spawn(codeg_lib::conversation_search::run(
        codeg_lib::conversation_search::Indexer {
            db: codeg_lib::db::AppDatabase {
                conn: state.db.conn.clone(),
            },
            manager: state.connection_manager.clone_ref(),
            emitter: state.emitter.clone(),
            bus: state.acp_event_bus.clone(),
            data_dir: state.data_dir.clone(),
        },
    ));

    // Work-task engine (mirrors lib.rs setup): manual pipeline, event-bus
    // settlement, merging git-truth recovery. One per process.
    let tasks = codeg_lib::work_task::build_task_engine(
        codeg_lib::db::AppDatabase {
            conn: state.db.conn.clone(),
        },
        state.connection_manager.clone_ref(),
        state.emitter.clone(),
        state.acp_event_bus.clone(),
        state.data_dir.clone(),
    );
    let mut assistants = None;
    if let Some(engine) = &tasks {
        codeg_acp::sources::stops::install_owners(engine.clone());
        tokio::spawn(codeg_lib::work_task::run_task_engine(engine.clone()));
        // The personal agent (mirrors lib.rs setup): next to the task engine
        // whose tasks it dispatches.
        if let Some(host) = codeg_lib::personal_agent::host::build(
            codeg_lib::db::AppDatabase {
                conn: state.db.conn.clone(),
            },
            state.connection_manager.clone_ref(),
            state.emitter.clone(),
            state.acp_event_bus.clone(),
            state.data_dir.clone(),
        ) {
            assistants = Some(host.clone());
            tokio::spawn(codeg_lib::personal_agent::host::run(host));
        }
        // Repository-panel auto-processing (mirrors lib.rs setup): only where
        // the task engine runs, since it mints tasks unattended.
        if let Some(processor) = codeg_lib::forge::auto::build(
            codeg_lib::db::AppDatabase {
                conn: state.db.conn.clone(),
            },
            state.emitter.clone(),
        ) {
            tokio::spawn(codeg_lib::forge::auto::run(processor));
        }
    }

    // Conversations that wait for their connection go on (mirrors lib.rs
    // setup), once the work a restart interrupted is settled; then those the
    // restart cut off, if the user wants that.
    let connections = state.connection_manager.clone_ref();
    let runs_tasks = tasks.is_some();
    tokio::spawn(async move {
        if let Some(engine) = automations {
            engine.booted().await;
        }
        if runs_tasks {
            let within = std::time::Duration::from_secs(60);
            codeg_lib::work_task::wait_boot_reconciled(within).await;
        }
        if let Some(host) = assistants {
            host.booted().await;
        }
        // The runs of `codeg-cli` are over: none of their agents goes on.
        if let Some(collab) = connections.collab() {
            collab.end_cli_runs().await;
        }
        codeg_acp::sources::stops::start().await;
        codeg_acp::sources::after_restart::start(&connections).await;
        // And the agents that agents started, for as long as this runs.
        if let Some(collab) = connections.collab().cloned() {
            codeg_lib::acp::collab::live::run(collab).await;
        }
    });

    // Config-sync uploader (mirrors lib.rs setup): sleeps a minute, then
    // compares the configuration's hash every interval and uploads only when
    // it changed. Does nothing at all until a WebDAV endpoint is configured.
    {
        let db_for_sync = state.db.conn.clone();
        let emitter = std::sync::Arc::new(state.emitter.clone());
        tokio::spawn(async move {
            codeg_lib::commands::config_sync::auto_sync::run_auto_sync_loop(
                db_for_sync,
                emitter,
                codeg_lib::commands::config_sync::APP_VERSION.to_string(),
            )
            .await;
        });
    }

    // The Codex model list refresher (mirrors lib.rs setup).
    if let Some(scheduler) = codeg_lib::acp::codex_catalog_refresh::build(
        state.emitter.clone(),
        codeg_lib::db::AppDatabase {
            conn: state.db.conn.clone(),
        },
        state.data_dir.clone(),
    ) {
        tokio::spawn(codeg_lib::acp::codex_catalog_refresh::run(scheduler));
    }

    // The Harness update check (mirrors lib.rs setup): daily, in the
    // background, only tells (but switches off a plugin's autorun parts SRN
    // no longer vouches for); under CODEG_HARNESS=off it asks SRN nothing
    // and only runs the self-installed extensions' checks.
    if let Some(checker) =
        codeg_lib::harness::updates::build(&state.data_dir, state.emitter.clone(), &state.db)
    {
        tokio::spawn(codeg_lib::harness::updates::run(checker));
    }

    // Label worktree folders registered before aliases were seeded at creation
    // with the branch they have checked out (mirrors lib.rs setup). Background;
    // changed folders are broadcast, so a browser that already fetched its
    // folder list still picks them up.
    {
        let db = codeg_lib::db::AppDatabase {
            conn: state.db.conn.clone(),
        };
        let emitter = state.emitter.clone();
        tokio::spawn(async move {
            let n =
                codeg_lib::commands::folders::backfill_worktree_folder_aliases(&emitter, &db).await;
            if n > 0 {
                tracing::info!("[folders] labeled {n} worktree folder(s) by branch");
            }
        });
    }

    // Sweep abandoned upload staging files from any prior run before
    // serving the first request. The quota log/validate ran earlier in
    // `main` so strict-mode misconfigurations abort before we touch
    // disk; no second log line here.
    codeg_lib::web::handlers::files::purge_upload_staging().await;

    // The port-independent half of the web API, for the relay runtime: the
    // same state and static pages this listener serves, the upload checks
    // already done above.
    codeg_lib::web::runtime::install_shared_web_runtime(Arc::new(
        codeg_lib::web::runtime::SharedWebRuntime {
            state: state.clone(),
            static_dir: static_dir.clone(),
        },
    ));

    // Codeg Web's SRN sign-in: its settings (CODEG_PUBLIC_URL,
    // CODEG_SRN_CLIENT_ID, CODEG_SRN_CLIENT_SECRET_FILE) checked and logged
    // once, its key in the data directory, its hourly cleanup. Anything
    // missing or invalid only turns SRN sign-in off; instance access does
    // not depend on it.
    codeg_lib::srn::web::start_for_server(&state.db.conn, &state.data_dir);

    // The SpaceRing account of this server: its token read and checked
    // online in the background, its changes on the web event stream.
    codeg_lib::srn::instance::start_server(state.emitter.clone());

    // Relay access: connects to the relays when it is switched on. After the
    // shared web runtime (the router tunnels feed) and the SpaceRing account
    // (whose changes it follows).
    codeg_lib::relay::start(
        state.db.conn.clone(),
        state.emitter.clone(),
        state.event_broadcaster.clone(),
    );

    // Build router
    let proxy_auth = match proxy_auth_config {
        None => None,
        Some(config) => match codeg_lib::web::proxy_auth::ProxyJwtAuth::new(config) {
            Ok(auth) => {
                let config = auth.config();
                tracing::info!(
                    "[AUTH] proxy-jwt on: header {}, issuer {}, audience {}, keys from {}",
                    config.header,
                    config.issuer,
                    config.audience,
                    config.jwks_url
                );
                auth.prime().await;
                Some(Arc::new(auth))
            }
            Err(err) => {
                tracing::error!("[AUTH][FATAL] proxy-jwt key client: {err}; aborting startup.");
                return ExitCode::from(1);
            }
        },
    };

    let shutdown_signal = state.web_server_state.shutdown_signal();
    let router = codeg_lib::web::router::build_router_with_proxy_auth(
        state.clone(),
        token.clone(),
        proxy_auth,
        static_dir,
        shutdown_signal,
    );

    // Bind
    let addr = format!("{}:{}", host, port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!("[SERVER] Failed to bind {}: {}", addr, e);
            return ExitCode::from(1);
        }
    };

    if let Err(e) = codeg_lib::web::socket_inherit::mark_listener_non_inheritable(&listener) {
        tracing::warn!(
            "[SERVER][WARN] failed to mark listener non-inheritable: {}",
            e
        );
    }

    // The hand-over: from here on SIGTERM / SIGINT (Windows: Ctrl+C, console
    // close, logoff, shutdown) and a closed standalone stdin fire the trigger
    // instead of ending the process on the spot, and the serve loop below
    // takes it (one that comes before the loop is kept by the trigger). The
    // listeners are in place when this returns; once the trigger fired,
    // another signal kills the extension processes and MCP servers and ends
    // the process at once.
    let extensions = Arc::clone(&state.extensions);
    let _signals = listen_for_exit_signals(exit.clone(), move || {
        extensions.kill_now();
    });
    if PHASE
        .compare_exchange(STARTING, SERVING, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        // The stdin watchdog is ending the process; start nothing more.
        std::future::pending::<()>().await;
    }

    // Command-line access, unless the setting is off. Every return after this
    // point stops it again (the serve error path and the end of `main`).
    state.cli_access.start_if_enabled(&state.db.conn).await;

    // Extensions start (a pending backup restore was applied before the
    // database opened): replay the cleanup log, play back stop intents,
    // activate what is enabled — nothing while the switch is off. Never fatal.
    // Every return after this point shuts them down again.
    {
        let host = state.extensions.clone();
        tokio::spawn(async move {
            if let Err(error) = host.start().await {
                tracing::warn!("[extensions] startup: {error}");
            }
        });
    }

    let local_addr = listener.local_addr().ok();
    let actual_port = local_addr.map(|a| a.port()).unwrap_or(port);
    // `CODEG_HOST` may be `localhost` or a bracketed IPv6 (`[::1]`); advertise
    // the concrete IP the socket bound to, not the raw config string.
    let advertised_host = advertise_host(local_addr, &host);

    // Publish runtime state so the settings page (served by us) shows
    // the truth — running on `actual_port` with this token — instead of
    // the placeholder "stopped" that triggers the stale-port banner.
    state
        .web_server_state
        .mark_externally_running(advertised_host.clone(), actual_port, token.clone());
    let addresses = addresses_for_bind(&advertised_host, actual_port);

    // Token on stderr ONLY (bearer credential — keep it out of the log files
    // and the in-app viewer); the bind addresses are safe to log normally.
    eprintln!("[SERVER] Token: {}", token);
    // Port bridge for dev servers on this host (web-mode built-in browser):
    // bound where our own socket is, on the ports after ours unless
    // CODEG_BRIDGE_PORTS says otherwise — or nothing of its own at all when
    // CODEG_BRIDGE_HOST_PATTERN names the targets by hostname on this port.
    let bridge =
        codeg_lib::web::browser_bridge::BridgeConfig::from_env(&advertised_host, actual_port);
    match &bridge {
        Some(config) => tracing::info!(
            "[SERVER] Port bridge for dev servers: {}",
            codeg_lib::web::describe_bridge(config)
        ),
        None => tracing::info!(
            "[SERVER] Port bridge for dev servers: {}",
            codeg_lib::web::BRIDGE_OFF
        ),
    }
    codeg_lib::web::browser_bridge::configure(bridge);

    tracing::info!("[SERVER] Listening on:");
    for addr in &addresses {
        tracing::info!("  {}", addr);
    }

    // Serve until the server fails or anything asks it to stop: a signal, the
    // standalone parent going away. Not `with_graceful_shutdown`: an open
    // WebSocket would keep it waiting.
    let failed = tokio::select! {
        // The peer address reaches the handlers (`ConnectInfo`): direct
        // pairing shows it and limits failed attempts by it.
        served = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        ) => match served {
            Ok(()) => false,
            Err(e) => {
                tracing::error!("[SERVER] Server error: {}", e);
                true
            }
        },
        cause = exit.fired() => {
            tracing::info!("[SERVER] stopping ({cause:?})");
            false
        }
    };
    exit.trigger(ExitCause::Requested);
    finish_server(&state).await;
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// The server's one shutdown path once its [`ExitTrigger`] fired (plan §5,
/// deltas D54).
async fn finish_server(state: &Arc<AppState>) {
    // Relay tunnels told and closed and the relays left, while the state
    // their requests run on still stands.
    codeg_lib::relay::shut_down();
    // Open WebSocket handlers end with the server.
    state.web_server_state.shutdown_signal().trigger();
    // No CLI may find this process once it is going, so nothing starts new
    // agents or terminals behind the shutdown below (this also removes the
    // discovery file).
    state.cli_access.stop().await;
    // No new extension starts, extensions get 5 s (then are killed), and
    // side by side every agent connection and every terminal goes (CCR
    // R1-2: takes the shared state).
    shut_down_server(state).await;
    // The discovery file once more (gone already when `cli_access` had
    // published it) and the broker socket: nothing else removes them.
    let _ = std::fs::remove_file(codeg_lib::cli_run::discovery::file_for(
        &state.data_dir,
        std::process::id(),
    ));
    #[cfg(unix)]
    let _ = std::fs::remove_file(codeg_lib::acp::delegation::listener::default_socket_path(
        &std::env::temp_dir(),
    ));
    // Release any live office watch preview servers (kill_on_drop is the
    // backstop, but this frees their ports promptly).
    codeg_lib::office_watch::stop_all_office_watches();
    state.voice.shut_down();
}

/// Whether whoever runs this server lets it share the screen it runs on with
/// agents: `CODEG_COMPUTER_USE` set to 1, true, yes or on.
fn computer_use_requested() -> bool {
    computer_use_requested_by(std::env::var("CODEG_COMPUTER_USE").ok().as_deref())
}

/// [`computer_use_requested`], for the variable's value.
fn computer_use_requested_by(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Whether this process looks like it runs where there is a screen: on
/// Linux, a display it can reach; elsewhere it is not told apart here (the
/// helper finds out, and says).
fn has_desktop_session() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    } else {
        true
    }
}

/// Whether `exe` sits beside the desktop app's `codeg.exe`.
#[cfg(any(windows, test))]
fn beside_the_desktop_app(exe: &std::path::Path) -> bool {
    exe.parent()
        .is_some_and(|dir| dir.join("codeg.exe").is_file())
}

/// Resolve `CODEG_DATA_DIR` and pin it for this process and everything it
/// starts. Before any thread exists: `std::env::set_var` is not thread-safe.
///
/// - Absolute: child processes (notably the credential helper git starts from
///   inside the user's repo) find `tokens.json` through it, and a relative
///   path would resolve against their own working directory.
/// - The default filled in: every resolver downstream
///   (`paths::codeg_uploads_root`, `paths::codeg_pets_root`, the credential
///   helper) lands on the root the database is in. Unset, uploads would go to
///   `~/.codeg/uploads` and the database to `dirs::data_dir()/codeg`, which
///   splits single-volume backups, container mounts and `file://` addresses
///   in old conversations.
fn pin_data_dir() -> PathBuf {
    let data_dir = std::env::var("CODEG_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_data_dir());
    let data_dir = codeg_lib::git_credential::absolutize(&data_dir);
    std::env::set_var("CODEG_DATA_DIR", &data_dir);
    data_dir
}

fn default_data_dir() -> PathBuf {
    dirs::data_dir()
        .map(|d| d.join("codeg"))
        .unwrap_or_else(|| PathBuf::from(".codeg-data"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the desktop app's own executable beside the server counts.
    #[test]
    fn a_server_beside_the_desktop_app_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("codeg-server.exe");
        std::fs::write(&exe, b"").unwrap();
        assert!(!beside_the_desktop_app(&exe));
        std::fs::write(dir.path().join("codeg-mcp.exe"), b"").unwrap();
        std::fs::create_dir(dir.path().join("codeg")).unwrap();
        assert!(!beside_the_desktop_app(&exe));
        std::fs::write(dir.path().join("codeg.exe"), b"").unwrap();
        assert!(beside_the_desktop_app(&exe));
    }

    /// Computer use is offered only when the variable says so in words —
    /// anything else, unset included, is no.
    #[test]
    fn computer_use_is_offered_only_when_asked_for() {
        for yes in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(computer_use_requested_by(Some(yes)), "{yes}");
        }
        for no in ["", "0", "false", "off", "no", "2", "enabled"] {
            assert!(!computer_use_requested_by(Some(no)), "{no}");
        }
        assert!(!computer_use_requested_by(None));
    }
}
