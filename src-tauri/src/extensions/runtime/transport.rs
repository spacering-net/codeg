//! The transport side of a process's life (extensions plan §4 "握手",
//! §11.4.1 `TransportLifecycle`): taking over a freshly spawned process's
//! pipes, the handshake, and winding a connection down.
//!
//! Owner after wave 0: R2. R1's coordinator is the only caller.
//!
//! The handshake and draining frames (`initialize`, `initialized`,
//! `shutdown`, `exit`) are written without a gate commit: a resident
//! extension handshakes before its activation is published, a migration run
//! is never published, and draining follows the revocation (see the module
//! docs of [`super::rpc`]).
//!
//! # The handshake (plan §4, deltas D82)
//!
//! 1. `initialize` (the interface language is looked up first);
//! 2. the extension's answer, parsed as `InitializeResult`;
//! 3. once no earlier connection of the activation is still delivering a
//!    notification (a restart), the caller's [`BeforeInitialized`] hook, if
//!    any (the coordinator publishes a resident extension's activation
//!    there, or seeds a restarted one's state), with no lock held;
//! 4. `initialized`, queued and **written** by the writer.
//!
//! One deadline, [`HANDSHAKE_TIMEOUT`] from the start of `attach`, covers all
//! four; past it the connection is closed and `attach` fails `timeout`. The
//! process exiting at any point ends the handshake too. Calls and
//! notifications the extension sends before step 4 is written are held and
//! handled afterwards in arrival order, so they meet the published
//! activation.
//!
//! The connection is registered only after step 4, and only if it is still
//! open then; from that moment a watcher removes it once it closes.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::api::ApiVersion;
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::ActivationRef;
use codeg_extension::platform_key::PlatformKey;
use codeg_extension::protocol::{
    InitializeExtension, InitializeParams, InitializeResult, HANDSHAKE_TIMEOUT, INITIALIZE,
};
use codeg_extension::runtime::{
    ActivationSpec, AttachedRuntime, BeforeInitialized, InboundDispatcher, ProcessAttachment,
    ProcessExit, RequestOptions, RunMode, RuntimeHandle, TransportLifecycle,
};
use codeg_extension::settings::SettingKey;
use codeg_extension::ExtError;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::process::LogSink;
use super::rpc::{deadline_after, DeliveryLane, RpcConnection, RpcDeps, RpcIo, RpcLimits};
use crate::extensions::HostServices;

/// How long draining waits for `exit` to be written and stdin closed before
/// closing the connection anyway (the process is ended right after).
const EXIT_FLUSH_LIMIT: Duration = Duration::from_secs(1);

/// What [`Transport`] needs.
pub struct TransportDeps {
    /// The host's revocation gate.
    pub gate: Arc<RevocationGate>,
    /// Where host API calls from extensions go (the gateway, through the
    /// host's late-bound relay).
    pub dispatcher: Arc<dyn InboundDispatcher>,
    /// The extensions' logs.
    pub logs: Arc<dyn LogSink>,
    /// Codeg's services (the interface language for `initialize.locale`).
    pub services: Arc<HostServices>,
    /// Connection limits.
    pub limits: RpcLimits,
}

type Connections = Mutex<HashMap<ActivationRef, Arc<RpcConnection>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes `connection` from `connections` if it is still the one attached
/// for its activation (a restarted process may have replaced it).
fn forget(connections: &Connections, connection: &Arc<RpcConnection>) {
    let mut map = lock(connections);
    let attached = map
        .get(connection.activation())
        .is_some_and(|current| Arc::ptr_eq(current, connection));
    if attached {
        map.remove(connection.activation());
    }
}

fn handshake_timeout(limit: Duration) -> ExtError {
    ExtError::timeout(format!(
        "the extension did not complete the handshake within {} s",
        limit.as_secs()
    ))
}

/// Closes `connection` when its process exits. Started before the
/// handshake, so an exit during it ends the handshake as well. Holds the
/// connection weakly and ends with it.
fn close_on_exit(connection: &Arc<RpcConnection>, exited: oneshot::Receiver<ProcessExit>) {
    let closed = connection.closed_token();
    let connection = Arc::downgrade(connection);
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = closed.cancelled() => {}
            exit = exited => {
                // `Err`: R1 lost track of the process; the end of its stdout
                // still closes the connection.
                if let (Ok(exit), Some(connection)) = (exit, connection.upgrade()) {
                    connection.close(&format!(
                        "the extension process ended ({})",
                        exit.description
                    ));
                }
            }
        }
    });
}

/// Every attached connection, by activation. One per host.
pub struct Transport {
    deps: TransportDeps,
    /// Shared with the per-connection watchers, which remove their
    /// connection once it closes.
    connections: Arc<Connections>,
    /// The notification delivery lane of each activation, shared by its
    /// connections (a process and its restarts) while any of them lives.
    lanes: Mutex<HashMap<ActivationRef, Weak<DeliveryLane>>>,
}

impl Transport {
    /// A transport with nothing attached.
    pub fn new(deps: TransportDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            connections: Arc::new(Mutex::new(HashMap::new())),
            lanes: Mutex::new(HashMap::new()),
        })
    }

    /// The connection attached for `activation`, if any.
    pub fn connection(&self, activation: &ActivationRef) -> Option<Arc<RpcConnection>> {
        lock(&self.connections).get(activation).cloned()
    }

    /// Tells every attached process whose language is not the current one
    /// (`HostServices::cached_interface_locale`, read again for each process
    /// under its lock) the current one (`locale/changed`). Call after the
    /// cached language changed. A process still in its handshake is not
    /// attached yet: attach compares what its `initialize` said with the
    /// language current once it is in the table, so it is told as well.
    pub fn announce_locale(&self) {
        let attached: Vec<Arc<RpcConnection>> = lock(&self.connections).values().cloned().collect();
        for connection in attached {
            connection.tell_locale(|| self.deps.services.cached_interface_locale());
        }
    }

    /// Closes every connection at once (the end of the stop budget at
    /// shutdown); pending requests fail `unavailable`.
    pub fn close_all(&self, reason: &str) {
        let all: Vec<Arc<RpcConnection>> = lock(&self.connections)
            .drain()
            .map(|(_, connection)| connection)
            .collect();
        for connection in all {
            connection.close(reason);
        }
    }

    /// The delivery lane of `activation`: the one its live connections use,
    /// or a new one.
    fn lane(&self, activation: &ActivationRef) -> Arc<DeliveryLane> {
        let mut lanes = lock(&self.lanes);
        if let Some(lane) = lanes.get(activation).and_then(Weak::upgrade) {
            return lane;
        }
        lanes.retain(|_, lane| lane.strong_count() > 0);
        let lane = Arc::new(DeliveryLane::new(()));
        lanes.insert(activation.clone(), Arc::downgrade(&lane));
        lane
    }

    /// Removes `connection` from the table once it closes (unless a
    /// restarted process replaced it meanwhile). Started right after it was
    /// registered.
    fn forget_when_closed(&self, connection: &Arc<RpcConnection>) {
        let connection = Arc::clone(connection);
        let connections: Weak<Connections> = Arc::downgrade(&self.connections);
        tokio::spawn(async move {
            connection.closed().await;
            if let Some(connections) = connections.upgrade() {
                forget(&connections, &connection);
            }
        });
    }
}

/// The `initialize` params for `spec` running as `activation` (plan §4):
/// API version, Codeg's version (`env!("CARGO_PKG_VERSION")`), the extension
/// (id, instance, activation, name = the title in `locale`, version, data
/// directory), the granted capabilities, the settings (in
/// `RunMode::Migrate` only the non-secret values, with `setSecretKeys` and
/// `secretSettingKeys`), the interface language, the platform and the mode.
///
/// Errors: `unavailable` on a platform extensions do not support;
/// `internal` when `spec` is not `activation`'s instance. Never log the
/// result's settings (its `Debug` prints keys only).
pub fn initialize_params(
    spec: &ActivationSpec,
    activation: &ActivationRef,
    locale: &str,
) -> Result<InitializeParams, ExtError> {
    if spec.instance != activation.instance {
        return Err(ExtError::internal(format!(
            "the activation {activation} does not belong to extension {}",
            spec.instance
        )));
    }
    let platform = PlatformKey::current().ok_or_else(|| {
        ExtError::unavailable("extensions are not supported on the platform Codeg runs on")
    })?;
    let mut settings = spec.settings.values.clone();
    let (set_secret_keys, secret_setting_keys): (Vec<String>, Vec<SettingKey>) = match spec.mode {
        RunMode::Normal => (Vec::new(), Vec::new()),
        RunMode::Migrate => {
            // Every secret field of the new schema, set or not (CCR SDK-1),
            // in the schema's order.
            let secret_fields: Vec<SettingKey> = spec
                .manifest
                .settings_schema()
                .map(|schema| {
                    schema
                        .secret_fields()
                        .map(|field| field.key.clone())
                        .collect()
                })
                .unwrap_or_default();
            // `LaunchSettings` never holds secret values in migrate mode;
            // drop the keys once more so none can slip through.
            let keys: Vec<String> = spec.settings.set_secret_keys.iter().cloned().collect();
            for key in &keys {
                settings.remove(key);
            }
            for key in &secret_fields {
                settings.remove(key.as_str());
            }
            (keys, secret_fields)
        }
    };
    Ok(InitializeParams {
        api: ApiVersion::CURRENT,
        codeg_version: env!("CARGO_PKG_VERSION").to_owned(),
        extension: InitializeExtension {
            id: spec.instance.extension_id().clone(),
            instance: activation.instance.clone(),
            activation: activation.activation.clone(),
            name: spec.manifest.title.resolve(locale).to_owned(),
            version: spec.manifest.version.to_string(),
            data_dir: spec.data_dir.to_string_lossy().into_owned(),
        },
        // A `BTreeSet`: already in its canonical order.
        granted_capabilities: spec.granted.iter().copied().collect(),
        settings,
        set_secret_keys,
        secret_setting_keys,
        locale: locale.to_owned(),
        platform,
        mode: spec.mode,
    })
}

/// Runs the handshake on a fresh connection: `initialize` with `params`, the
/// extension's answer, `before_initialized`, and `initialized` until it has
/// been written. Fails `timeout` when all that does not complete within
/// `limit` (10 s, `codeg_extension::protocol::HANDSHAKE_TIMEOUT`), and with
/// the close reason when the connection closes meanwhile; any failure closes
/// the connection.
pub async fn handshake(
    connection: &RpcConnection,
    params: InitializeParams,
    limit: Duration,
    before_initialized: Option<BeforeInitialized>,
) -> Result<InitializeResult, ExtError> {
    within_handshake(
        connection,
        deadline_after(limit),
        limit,
        run_handshake(connection, params, before_initialized),
    )
    .await
}

/// Runs `steps` (a handshake) until `deadline`, or until the connection
/// closes; closes the connection when it fails.
async fn within_handshake<F>(
    connection: &RpcConnection,
    deadline: Instant,
    limit: Duration,
    steps: F,
) -> Result<InitializeResult, ExtError>
where
    F: Future<Output = Result<InitializeResult, ExtError>>,
{
    let outcome = tokio::select! {
        biased;
        _ = connection.closed() => Err(connection.closed_error()),
        outcome = tokio::time::timeout_at(deadline, steps) => {
            outcome.unwrap_or_else(|_elapsed| Err(handshake_timeout(limit)))
        }
    };
    if let Err(error) = &outcome {
        connection.close(&format!("the handshake failed: {}", error.message));
    }
    outcome
}

/// The handshake's steps, with no time limit of their own (the caller's
/// deadline covers them).
async fn run_handshake(
    connection: &RpcConnection,
    params: InitializeParams,
    before_initialized: Option<BeforeInitialized>,
) -> Result<InitializeResult, ExtError> {
    let params = serde_json::to_value(&params).map_err(|error| {
        ExtError::internal(format!(
            "the initialize params could not be serialized: {error}"
        ))
    })?;
    // The caller's deadline ends this first; the request's own limit only
    // keeps it from outliving the handshake.
    let answer = connection
        .request(
            INITIALIZE,
            params,
            RequestOptions::with_timeout(HANDSHAKE_TIMEOUT),
        )
        .await?;
    let result: InitializeResult = serde_json::from_value(answer).map_err(|error| {
        ExtError::invalid_request(format!(
            "the extension's answer to initialize is malformed: {error}"
        ))
    })?;
    // Before `initialized`: no call from the process has been let through.
    connection.set_hook_scoped_calls(result.hook_scoped_calls);
    // A restart: whatever the crashed process's connection was delivering
    // has finished (its worker stops at close; this waits out a delivery in
    // progress). The lane is released again before the hook.
    connection.earlier_deliveries_finished().await;
    // D82: the coordinator publishes here. No lock is held.
    if let Some(hook) = before_initialized {
        hook(&result)?;
    }
    connection.send_initialized()?;
    // Done once the writer has written it; until then the extension's calls
    // and notifications are held.
    connection.handshake_completed().await;
    Ok(result)
}

#[async_trait]
impl TransportLifecycle for Transport {
    async fn attach(
        &self,
        attachment: ProcessAttachment,
        spec: Arc<ActivationSpec>,
        before_initialized: Option<BeforeInitialized>,
    ) -> Result<AttachedRuntime, ExtError> {
        // One deadline from here until `initialized` is written.
        let deadline = deadline_after(HANDSHAKE_TIMEOUT);
        let ProcessAttachment {
            activation,
            pid: _,
            stdin,
            stdout,
            exited,
        } = attachment;
        // A restarted process replaces its activation's previous connection:
        // closed before the new one opens, so the previous notification
        // worker has stopped delivering before the new one starts (they
        // share the activation's delivery lane).
        if let Some(previous) = self.connection(&activation) {
            previous.close("replaced by a restarted extension process");
        }
        let connection = RpcConnection::open_in_lane(
            activation.clone(),
            spec.mode,
            RpcIo { stdin, stdout },
            RpcDeps {
                gate: Arc::clone(&self.deps.gate),
                dispatcher: Arc::clone(&self.deps.dispatcher),
                logs: Arc::clone(&self.deps.logs),
                limits: self.deps.limits,
            },
            self.lane(&activation),
        )?;
        // From now on a process exit closes the connection, which ends the
        // handshake or keeps it from being registered.
        close_on_exit(&connection, exited);

        let steps = async {
            let locale = self.deps.services.interface_locale().await;
            let params = initialize_params(&spec, &activation, &locale)?;
            connection.set_told_locale(&locale);
            run_handshake(&connection, params, before_initialized).await
        };
        let initialize_result =
            within_handshake(&connection, deadline, HANDSHAKE_TIMEOUT, steps).await?;

        // Registered only while still open: a process that exited after the
        // handshake shows as a closed connection here. Once registered, the
        // watcher removes it when it closes.
        let replaced = {
            let mut map = lock(&self.connections);
            if !connection.is_open() {
                drop(map);
                return Err(connection.closed_error());
            }
            map.insert(activation.clone(), Arc::clone(&connection))
        };
        if let Some(replaced) = replaced {
            if !Arc::ptr_eq(&replaced, &connection) {
                replaced.close("replaced by a restarted extension process");
            }
        }
        self.forget_when_closed(&connection);
        // A language change during the handshake was announced before this
        // connection was in the table; it reads the language now instead.
        connection.tell_locale(|| self.deps.services.cached_interface_locale());
        Ok(AttachedRuntime {
            handle: connection,
            initialize_result,
        })
    }

    async fn drain(&self, activation: &ActivationRef, grace: Duration) -> Result<(), ExtError> {
        let Some(connection) = self.connection(activation) else {
            return Ok(());
        };
        if connection.begin_drain("the extension is stopping") {
            // Whatever the answer to `shutdown` (or none within `grace`),
            // `exit` follows.
            tokio::select! {
                _ = connection.shutdown_request(grace) => {}
                _ = connection.closed() => {}
            }
            let _ = connection.send_exit();
            connection.finish("the extension was stopped");
            let _ = tokio::time::timeout(EXIT_FLUSH_LIMIT, connection.closed()).await;
        } else {
            // Already draining (another drain winds it down) or closed.
            let limit = grace.saturating_add(EXIT_FLUSH_LIMIT);
            let _ = tokio::time::timeout(limit, connection.closed()).await;
        }
        connection.close("the extension was stopped");
        forget(&self.connections, &connection);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::time::Duration;

    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::api::ApiVersion;
    use codeg_extension::cli_wire::LogSource;
    use codeg_extension::gate::RevocationGate;
    use codeg_extension::ids::{ActivationRef, InstanceId};
    use codeg_extension::platform_key::PlatformKey;
    use codeg_extension::protocol::{
        InitializeResult, EXIT, INITIALIZE, INITIALIZED, LOCALE_CHANGED,
    };
    use codeg_extension::runtime::{
        ActivationSpec, AttachedRuntime, BeforeInitialized, ProcessAttachment, ProcessExit,
        RunMode, RuntimeHandle, TransportLifecycle,
    };
    use codeg_extension::testing::{
        activation, activation_spec, ext_id, minimal_manifest, FakeDispatcher,
    };
    use codeg_extension::{Capability, ExtError, ExtErrorCode};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
    use tokio::sync::oneshot;

    use super::{initialize_params, Transport, TransportDeps};
    use crate::app_state::AppState;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::extensions::runtime::process::LogSink;
    use crate::extensions::runtime::rpc::RpcLimits;

    struct NullLogs;

    impl LogSink for NullLogs {
        fn append(
            &self,
            _instance: &InstanceId,
            _level: LogLevel,
            _source: LogSource,
            _message: &str,
        ) {
        }
    }

    /// The extension's end of the pipes.
    struct FakeExtension {
        stdin: BufReader<DuplexStream>,
        stdout: DuplexStream,
    }

    impl FakeExtension {
        async fn next(&mut self) -> Value {
            let mut line = String::new();
            let read = self.stdin.read_line(&mut line).await.expect("read stdin");
            assert!(read > 0, "the host closed stdin");
            serde_json::from_str(&line).expect("a JSON line")
        }

        async fn at_eof(&mut self) -> bool {
            let mut line = String::new();
            matches!(self.stdin.read_line(&mut line).await, Ok(0))
        }

        async fn send(&mut self, message: Value) {
            let mut bytes = serde_json::to_vec(&message).expect("encode");
            bytes.push(b'\n');
            self.stdout.write_all(&bytes).await.expect("write stdout");
        }

        async fn answer(&mut self, id: &Value, result: Value) {
            self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                .await;
        }

        /// Answers `initialize` with `result` and reads `initialized`;
        /// returns the `initialize` request.
        async fn handshake(&mut self, result: Value) -> Value {
            let initialize = self.next().await;
            assert_eq!(initialize["method"], INITIALIZE);
            self.answer(&initialize["id"], result).await;
            let initialized = self.next().await;
            assert_eq!(initialized["method"], INITIALIZED);
            assert!(initialized.get("id").is_none());
            initialize
        }
    }

    /// A process as R1 hands it over, with the extension's end and the exit
    /// signal (keep the sender: dropping it means "lost track").
    fn process(
        activation: &ActivationRef,
        stdin_buffer: usize,
    ) -> (
        ProcessAttachment,
        FakeExtension,
        oneshot::Sender<ProcessExit>,
    ) {
        let (host_stdin, ext_stdin) = tokio::io::duplex(stdin_buffer);
        let (ext_stdout, host_stdout) = tokio::io::duplex(64 * 1024);
        let (exit_tx, exited) = oneshot::channel();
        (
            ProcessAttachment {
                activation: activation.clone(),
                pid: Some(4242),
                stdin: Box::new(host_stdin),
                stdout: Box::new(host_stdout),
                exited,
            },
            FakeExtension {
                stdin: BufReader::new(ext_stdin),
                stdout: ext_stdout,
            },
            exit_tx,
        )
    }

    struct Fixture {
        transport: Arc<Transport>,
        gate: Arc<RevocationGate>,
        dispatcher: Arc<FakeDispatcher>,
        state: AppState,
        _dir: tempfile::TempDir,
    }

    async fn fixture() -> Fixture {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new_for_test(db, dir.path().to_path_buf());
        let gate = Arc::new(RevocationGate::new());
        let dispatcher = FakeDispatcher::new();
        let transport = Transport::new(TransportDeps {
            gate: Arc::clone(&gate),
            dispatcher: dispatcher.clone(),
            logs: Arc::new(NullLogs),
            services: Arc::clone(state.extensions.services()),
            limits: RpcLimits::default(),
        });
        Fixture {
            transport,
            gate,
            dispatcher,
            state,
            _dir: dir,
        }
    }

    fn spec(mode: RunMode) -> Arc<ActivationSpec> {
        let mut spec = activation_spec("acme.board", minimal_manifest("acme.board"));
        spec.mode = mode;
        Arc::new(spec)
    }

    fn spawn_attach(
        transport: &Arc<Transport>,
        attachment: ProcessAttachment,
        spec: Arc<ActivationSpec>,
    ) -> tokio::task::JoinHandle<Result<AttachedRuntime, ExtError>> {
        spawn_attach_with(transport, attachment, spec, None)
    }

    fn spawn_attach_with(
        transport: &Arc<Transport>,
        attachment: ProcessAttachment,
        spec: Arc<ActivationSpec>,
        before_initialized: Option<BeforeInitialized>,
    ) -> tokio::task::JoinHandle<Result<AttachedRuntime, ExtError>> {
        let transport = Arc::clone(transport);
        tokio::spawn(async move {
            transport
                .attach(attachment, spec, before_initialized)
                .await
        })
    }

    /// Lets the other tasks run until `condition` holds (no sleeping).
    async fn until(mut condition: impl FnMut() -> bool) {
        for _ in 0..100_000 {
            if condition() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the condition never held");
    }

    /// Attaches a process for `activation` that completes the handshake.
    async fn attached(
        f: &Fixture,
        activation: &ActivationRef,
        stdin_buffer: usize,
    ) -> (AttachedRuntime, FakeExtension, oneshot::Sender<ProcessExit>) {
        let (attachment, mut ext, exit_tx) = process(activation, stdin_buffer);
        let task = spawn_attach(&f.transport, attachment, spec(RunMode::Normal));
        ext.handshake(json!({ "handlers": {} })).await;
        let attached = task.await.expect("join").expect("attached");
        (attached, ext, exit_tx)
    }

    #[tokio::test]
    async fn runtime_transport_attach_handshakes_and_registers_the_connection() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (attachment, mut ext, _exit) = process(&a1, 64 * 1024);
        let task = spawn_attach(&f.transport, attachment, spec(RunMode::Normal));

        let initialize = ext.next().await;
        assert_eq!(initialize["method"], INITIALIZE);
        assert_eq!(initialize["params"]["mode"], "normal");
        assert_eq!(initialize["params"]["locale"], "en");
        assert_eq!(initialize["params"]["extension"]["activation"], "a1");
        // Not answered yet: nothing is registered.
        assert!(f.transport.connection(&a1).is_none());
        ext.answer(
            &initialize["id"],
            json!({
                "handlers": { "commands": ["acme.board.refresh"] },
                "hookScopedCalls": true
            }),
        )
        .await;
        let initialized = ext.next().await;
        assert_eq!(initialized["method"], INITIALIZED);
        assert!(initialized.get("id").is_none());

        let attached = task.await.expect("join").expect("attached");
        assert_eq!(attached.handle.activation(), &a1);
        assert!(attached.handle.is_open());
        assert_eq!(
            attached.initialize_result.handlers.commands,
            vec!["acme.board.refresh".to_owned()]
        );
        assert!(attached.initialize_result.hook_scoped_calls);
        let connection = f.transport.connection(&a1).expect("registered");
        assert!(connection.is_open());
        // The handshake went out although the activation is not published.
        assert!(!f.gate.is_valid(&a1));
    }

    #[tokio::test]
    async fn runtime_transport_announce_locale_tells_each_process_once() {
        let f = fixture().await;
        let services = Arc::clone(f.state.extensions.services());
        let a1 = activation("acme.board", "a1");
        let (_attached, mut ext, _exit) = attached(&f, &a1, 64 * 1024).await;
        // Not published yet: `locale/changed` is not held back by the gate.
        assert!(!f.gate.is_valid(&a1));

        // What it was told already: nothing to send.
        f.transport.announce_locale();
        for shown in ["zh-CN", "zh-CN", "ja"] {
            services.set_shown_locale(shown);
            services.interface_locale().await;
            f.transport.announce_locale();
            f.transport.announce_locale();
        }
        let first = ext.next().await;
        assert_eq!(first["method"], LOCALE_CHANGED);
        assert!(first.get("id").is_none());
        assert_eq!(first["params"], json!({ "locale": "zh-CN" }));
        let second = ext.next().await;
        assert_eq!(second["method"], LOCALE_CHANGED);
        assert_eq!(second["params"], json!({ "locale": "ja" }));
    }

    #[tokio::test]
    async fn runtime_transport_a_language_change_during_the_handshake_is_sent_after_it() {
        let f = fixture().await;
        let services = Arc::clone(f.state.extensions.services());
        let a1 = activation("acme.board", "a1");
        let (attachment, mut ext, _exit) = process(&a1, 64 * 1024);
        let task = spawn_attach(&f.transport, attachment, spec(RunMode::Normal));
        let initialize = ext.next().await;
        assert_eq!(initialize["params"]["locale"], "en");

        // The interface says it shows Korean while the process is starting:
        // the announcement finds no attached process.
        assert!(services.set_shown_locale("ko"));
        assert_eq!(services.interface_locale().await, "ko");
        f.transport.announce_locale();

        ext.answer(&initialize["id"], json!({ "handlers": {} })).await;
        assert_eq!(ext.next().await["method"], INITIALIZED);
        task.await.expect("join").expect("attached");
        let changed = ext.next().await;
        assert_eq!(changed["method"], LOCALE_CHANGED);
        assert_eq!(changed["params"], json!({ "locale": "ko" }));
    }

    #[tokio::test]
    async fn runtime_transport_a_migration_run_is_never_told_a_language_change() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (attachment, mut ext, _exit) = process(&a1, 64 * 1024);
        let task = spawn_attach(&f.transport, attachment, spec(RunMode::Migrate));
        ext.handshake(json!({ "handlers": {} })).await;
        let attached = task.await.expect("join").expect("attached");
        let services = f.state.extensions.services();
        services.set_shown_locale("fr");
        services.interface_locale().await;
        f.transport.announce_locale();
        // What it reads next is what the host sends next, not the language.
        attached.handle.notify(EXIT, json!(null)).expect("exit");
        assert_eq!(ext.next().await["method"], EXIT);
    }

    #[tokio::test]
    async fn runtime_transport_initialize_params_match_the_spec() {
        let a1 = activation("acme.board", "a1");
        let mut spec = activation_spec("acme.board", minimal_manifest("acme.board"));
        spec.granted = BTreeSet::from([
            Capability::TasksRead,
            Capability::ConversationsRead,
            Capability::FoldersRead,
        ]);
        spec.settings
            .values
            .insert("refreshMinutes".to_owned(), json!(5));

        let params = initialize_params(&spec, &a1, "zh-CN").expect("params");
        assert_eq!(params.api, ApiVersion::CURRENT);
        assert_eq!(params.api.major, 1);
        assert_eq!(params.codeg_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(params.extension.id, ext_id("acme.board"));
        assert_eq!(params.extension.instance, a1.instance);
        assert_eq!(params.extension.activation, a1.activation);
        // The title has only `en`: the fallback.
        assert_eq!(params.extension.name, "acme.board");
        assert_eq!(params.extension.version, "1.0.0");
        assert_eq!(
            params.extension.data_dir,
            spec.data_dir.to_string_lossy().into_owned()
        );
        let granted: Vec<Capability> = spec.granted.iter().copied().collect();
        assert_eq!(params.granted_capabilities, granted);
        assert!(params
            .granted_capabilities
            .windows(2)
            .all(|pair| pair[0] <= pair[1]));
        assert_eq!(params.settings.get("refreshMinutes"), Some(&json!(5)));
        assert!(params.set_secret_keys.is_empty());
        assert_eq!(params.locale, "zh-CN");
        assert_eq!(Some(params.platform), PlatformKey::current());
        assert_eq!(params.mode, RunMode::Normal);

        let wire = serde_json::to_value(&params).expect("serialize");
        assert_eq!(wire["mode"], "normal");
        assert!(wire.get("codegVersion").is_some());
        assert!(wire.get("grantedCapabilities").is_some());
        assert!(wire.get("setSecretKeys").is_none());

        // A spec of another instance is refused.
        let other = activation("dev:acme.board", "a1");
        assert!(initialize_params(&spec, &other, "en").is_err());
    }

    #[tokio::test]
    async fn runtime_transport_migrate_mode_sends_no_secret_values() {
        let a1 = activation("acme.board", "m1");
        let mut spec = activation_spec("acme.board", minimal_manifest("acme.board"));
        spec.mode = RunMode::Migrate;
        spec.settings
            .values
            .insert("region".to_owned(), json!("eu"));
        // Should never be there in migrate mode; dropped all the same.
        spec.settings
            .values
            .insert("apiToken".to_owned(), json!("s3cr3t-value"));
        spec.settings.set_secret_keys.insert("apiToken".to_owned());

        let params = initialize_params(&spec, &a1, "en").expect("params");
        assert_eq!(params.mode, RunMode::Migrate);
        assert_eq!(params.settings.get("region"), Some(&json!("eu")));
        assert!(!params.settings.contains_key("apiToken"));
        assert_eq!(params.set_secret_keys, vec!["apiToken".to_owned()]);

        let wire = serde_json::to_string(&params).expect("serialize");
        assert!(!wire.contains("s3cr3t-value"));
        assert!(wire.contains("\"setSecretKeys\":[\"apiToken\"]"));
        assert!(wire.contains("\"mode\":\"migrate\""));
        assert!(!format!("{params:?}").contains("s3cr3t-value"));
    }

    #[tokio::test]
    async fn runtime_transport_migrate_mode_lists_every_secret_field() {
        let a1 = activation("acme.board", "m2");
        let value = json!({
            "format": 1,
            "id": "acme.board",
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": "acme.board" },
            "contributes": {
                "settings": {
                    "version": 2,
                    "fields": [
                        { "key": "region", "type": "string", "title": { "en": "Region" } },
                        {
                            "key": "apiToken",
                            "type": "string",
                            "title": { "en": "Token" },
                            "secret": true
                        },
                        {
                            "key": "webhook",
                            "type": "string",
                            "title": { "en": "Webhook" },
                            "secret": true
                        }
                    ]
                }
            }
        });
        let manifest: codeg_extension::manifest::Manifest =
            serde_json::from_value(value).expect("manifest");
        let mut spec = activation_spec("acme.board", Arc::new(manifest));
        spec.mode = RunMode::Migrate;
        spec.settings
            .values
            .insert("region".to_owned(), json!("eu"));
        spec.settings.set_secret_keys.insert("apiToken".to_owned());

        let params = initialize_params(&spec, &a1, "en").expect("params");
        assert_eq!(params.set_secret_keys, vec!["apiToken".to_owned()]);
        let secret_fields: Vec<&str> = params
            .secret_setting_keys
            .iter()
            .map(|key| key.as_str())
            .collect();
        // `webhook` has no value yet and is listed all the same.
        assert_eq!(secret_fields, ["apiToken", "webhook"]);
        let wire = serde_json::to_value(&params).expect("serialize");
        assert_eq!(wire["secretSettingKeys"], json!(["apiToken", "webhook"]));

        // Normal mode sends neither list.
        spec.mode = RunMode::Normal;
        let normal = initialize_params(&spec, &a1, "en").expect("params");
        assert!(normal.secret_setting_keys.is_empty());
        let wire = serde_json::to_value(&normal).expect("serialize");
        assert!(wire.get("secretSettingKeys").is_none());
    }

    #[tokio::test]
    async fn runtime_transport_handshake_times_out_after_ten_seconds() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (attachment, mut ext, _exit) = process(&a1, 64 * 1024);
        let started = tokio::time::Instant::now();
        let task = spawn_attach(&f.transport, attachment, spec(RunMode::Normal));

        let initialize = ext.next().await;
        assert_eq!(initialize["method"], INITIALIZE);
        // Paused only now: the language lookup above runs on the database's
        // own threads, and a paused clock would jump to the handshake
        // deadline while waiting for it. The deadline counts from the start
        // of `attach`.
        tokio::time::pause();
        // Never answered.
        let error = task.await.expect("join").expect_err("times out");
        assert!(error.is(ExtErrorCode::Timeout), "{error}");
        assert!(started.elapsed() >= Duration::from_secs(10));
        assert!(f.transport.connection(&a1).is_none());
        assert!(ext.at_eof().await, "stdin was closed");
    }

    #[tokio::test]
    async fn runtime_transport_drain_sends_shutdown_then_exit_within_grace() {
        let f = fixture().await;

        // The process answers `shutdown`.
        let a1 = activation("acme.board", "a1");
        f.gate
            .publish(a1.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        // A small stdin pipe, so frames can be held up in the queue.
        let (runtime, mut ext, _exit) = attached(&f, &a1, 64).await;
        runtime
            .handle
            .notify("event/deliver", json!({ "payload": "x".repeat(512) }))
            .expect("event");
        let queued = runtime
            .handle
            .reserve_call("panel/request", json!({}))
            .expect("queued");
        let transport = Arc::clone(&f.transport);
        let target = a1.clone();
        let drain =
            tokio::spawn(async move { transport.drain(&target, Duration::from_secs(2)).await });
        // The queued request fails before anything more is read.
        let error = queued.await.expect_err("drained");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");

        let event = ext.next().await;
        assert_eq!(event["method"], "event/deliver");
        let shutdown = ext.next().await;
        assert_eq!(shutdown["method"], "shutdown");
        assert!(shutdown["id"].is_i64());
        ext.answer(&shutdown["id"], Value::Null).await;
        let exit = ext.next().await;
        assert_eq!(exit["method"], "exit");
        assert!(exit.get("id").is_none());
        assert!(ext.at_eof().await, "stdin closed after exit");
        drain.await.expect("join").expect("drained");
        assert!(f.transport.connection(&a1).is_none());
        assert!(!runtime.handle.is_open());

        // The process ignores `shutdown`: `exit` follows after the grace.
        let a2 = activation("acme.board", "a2");
        let (runtime, mut ext, _exit) = attached(&f, &a2, 64 * 1024).await;
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let transport = Arc::clone(&f.transport);
        let target = a2.clone();
        let drain =
            tokio::spawn(async move { transport.drain(&target, Duration::from_secs(2)).await });
        let shutdown = ext.next().await;
        assert_eq!(shutdown["method"], "shutdown");
        let exit = ext.next().await;
        assert_eq!(exit["method"], "exit");
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert!(ext.at_eof().await);
        drain.await.expect("join").expect("drained");
        assert!(!runtime.handle.is_open());
    }

    #[tokio::test]
    async fn runtime_transport_drain_without_connection_is_a_no_op() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        f.transport
            .drain(&a1, Duration::from_secs(2))
            .await
            .expect("nothing to drain");
        assert!(f.transport.connection(&a1).is_none());
    }

    #[tokio::test]
    async fn runtime_transport_reattach_after_crash_replaces_the_connection() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (first, mut first_ext, first_exit) = attached(&f, &a1, 64 * 1024).await;
        assert!(first.handle.is_open());

        // The restarted process of the same activation.
        let (second, _second_ext, _second_exit) = attached(&f, &a1, 64 * 1024).await;
        assert!(!first.handle.is_open(), "the old connection is closed");
        assert!(first_ext.at_eof().await);
        assert!(second.handle.is_open());
        let error = first
            .handle
            .reserve_call("panel/request", json!({}))
            .expect_err("old connection");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");

        // The old process's exit does not unregister the new connection.
        let _ = first_exit.send(ProcessExit {
            code: None,
            description: "signal: 9".to_owned(),
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let current = f.transport.connection(&a1).expect("still registered");
        assert!(current.is_open());
        assert!(std::ptr::eq(
            Arc::as_ptr(&current) as *const (),
            Arc::as_ptr(&second.handle) as *const ()
        ));
    }

    #[tokio::test]
    async fn runtime_transport_process_exit_closes_and_unregisters() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (runtime, _ext, exit_tx) = attached(&f, &a1, 64 * 1024).await;
        let connection = f.transport.connection(&a1).expect("registered");
        exit_tx
            .send(ProcessExit {
                code: Some(1),
                description: "exit status: 1".to_owned(),
            })
            .expect("watched");
        connection.closed().await;
        assert!(!runtime.handle.is_open());
        drop(connection);
        for _ in 0..1000 {
            if f.transport.connection(&a1).is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(f.transport.connection(&a1).is_none());
    }

    #[tokio::test]
    async fn runtime_transport_attach_publishes_before_initialized_and_holds_early_calls() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        // A 16-byte stdin pipe: `initialized` cannot be written until the
        // extension reads it.
        let (attachment, mut ext, _exit) = process(&a1, 16);
        let gate = Arc::clone(&f.gate);
        let target = a1.clone();
        let hook: BeforeInitialized = Box::new(move |result: &InitializeResult| {
            assert_eq!(result.handlers.commands, vec!["acme.board.refresh".to_owned()]);
            gate.publish(target, || Ok::<(), ExtError>(()))
                .map_err(|_| ExtError::unavailable("could not publish"))
        });
        let task = spawn_attach_with(&f.transport, attachment, spec(RunMode::Normal), Some(hook));

        let initialize = ext.next().await;
        assert_eq!(initialize["method"], INITIALIZE);
        // The extension pushes a status bar update right after answering.
        ext.answer(
            &initialize["id"],
            json!({ "handlers": { "commands": ["acme.board.refresh"] } }),
        )
        .await;
        ext.send(json!({ "jsonrpc": "2.0", "method": "ui/statusBar", "params": { "text": "3" } }))
            .await;
        until(|| f.gate.is_valid(&a1)).await;
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        // Published, but `initialized` is not written yet: attach is still
        // running, nothing is registered and the update is held.
        assert!(!task.is_finished(), "attach waits until initialized is written");
        assert!(f.transport.connection(&a1).is_none());
        assert!(f.dispatcher.notifications().is_empty());

        let initialized = ext.next().await;
        assert_eq!(initialized["method"], INITIALIZED);
        let attached = task.await.expect("join").expect("attached");
        assert!(attached.handle.is_open());
        assert!(f.transport.connection(&a1).is_some());
        until(|| f.dispatcher.notifications().len() == 1).await;
        let notifications = f.dispatcher.notifications();
        let update = &notifications[0];
        assert_eq!(update.method, "ui/statusBar");
        assert_eq!(update.context.activation, a1);
    }

    #[tokio::test]
    async fn runtime_transport_refused_publication_fails_attach_without_initialized() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (attachment, mut ext, _exit) = process(&a1, 64 * 1024);
        let hook: BeforeInitialized = Box::new(|_: &InitializeResult| {
            Err(ExtError::unavailable("the switch token was revoked"))
        });
        let task = spawn_attach_with(&f.transport, attachment, spec(RunMode::Normal), Some(hook));

        let initialize = ext.next().await;
        ext.answer(&initialize["id"], json!({ "handlers": {} })).await;
        let error = task.await.expect("join").expect_err("refused");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        assert!(error.message.contains("switch token"), "{error}");
        // Closed without `initialized`.
        assert!(ext.at_eof().await, "nothing more was written");
        assert!(f.transport.connection(&a1).is_none());
    }

    #[tokio::test]
    async fn runtime_transport_exit_during_the_handshake_fails_attach() {
        let f = fixture().await;
        let a1 = activation("acme.board", "a1");
        let (attachment, mut ext, exit_tx) = process(&a1, 64 * 1024);
        let task = spawn_attach(&f.transport, attachment, spec(RunMode::Normal));

        let initialize = ext.next().await;
        assert_eq!(initialize["method"], INITIALIZE);
        exit_tx
            .send(ProcessExit {
                code: Some(1),
                description: "exit status: 1".to_owned(),
            })
            .expect("watched");
        let error = task.await.expect("join").expect_err("exited");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        assert!(error.message.contains("exit status: 1"), "{error}");
        assert!(f.transport.connection(&a1).is_none());
    }

    #[tokio::test]
    async fn runtime_host_services_interface_locale_maps_manual_language_to_bcp47() {
        use crate::commands::system_settings_store::SYSTEM_LANGUAGE_SETTINGS_KEY;
        use crate::db::service::app_metadata_service::upsert_value;

        let f = fixture().await;
        let services = Arc::clone(f.state.extensions.services());
        // Nothing stored: "follow the system", which the backend answers `en`.
        assert_eq!(services.interface_locale().await, "en");

        let cases = [
            (r#"{"mode":"manual","language":"zh_cn"}"#, "zh-CN"),
            (r#"{"mode":"manual","language":"zh_tw"}"#, "zh-TW"),
            (r#"{"mode":"manual","language":"pt"}"#, "pt"),
            (r#"{"mode":"manual","language":"ar"}"#, "ar"),
            (r#"{"mode":"manual","language":"ru"}"#, "ru"),
            (r#"{"mode":"system","language":"ja"}"#, "en"),
            ("not json", "en"),
        ];
        for (stored, expected) in cases {
            upsert_value(&services.db.conn, SYSTEM_LANGUAGE_SETTINGS_KEY, stored)
                .await
                .expect("store");
            let locale = services.interface_locale().await;
            assert_eq!(locale, expected, "{stored}");
            assert!(
                codeg_extension::text::APP_LOCALES
                    .iter()
                    .any(|known| codeg_extension::text::locale_eq(known, &locale)),
                "{locale}"
            );
        }
    }

    #[tokio::test]
    async fn runtime_host_services_follow_the_system_uses_the_shown_language() {
        use crate::commands::system_settings_store::SYSTEM_LANGUAGE_SETTINGS_KEY;
        use crate::db::service::app_metadata_service::upsert_value;

        let f = fixture().await;
        let services = Arc::clone(f.state.extensions.services());
        // A language Codeg does not ship is not taken.
        assert!(!services.set_shown_locale("xx"));
        assert!(!services.set_shown_locale("zh_cn"));
        assert_eq!(services.interface_locale().await, "en");

        assert!(services.set_shown_locale("zh-TW"));
        assert!(!services.set_shown_locale("zh-TW"), "the same again");
        assert_eq!(services.interface_locale().await, "zh-TW");
        assert_eq!(services.cached_interface_locale(), "zh-TW");
        upsert_value(
            &services.db.conn,
            SYSTEM_LANGUAGE_SETTINGS_KEY,
            r#"{"mode":"system","language":"ja"}"#,
        )
        .await
        .expect("store");
        assert_eq!(services.interface_locale().await, "zh-TW");
        // A language picked in the settings wins over the shown one.
        upsert_value(
            &services.db.conn,
            SYSTEM_LANGUAGE_SETTINGS_KEY,
            r#"{"mode":"manual","language":"de"}"#,
        )
        .await
        .expect("store");
        assert_eq!(services.interface_locale().await, "de");
    }
}
