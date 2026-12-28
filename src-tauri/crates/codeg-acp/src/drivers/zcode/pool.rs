//! zcode driver: `pool`. The app-servers, which conversations share.
//!
//! - **One server for one launch.** `zcode app-server --stdio` serves any number
//!   of sessions in any folders, so conversations whose launch is the same
//!   (program, home, environment, source) are on one: a process takes some 400
//!   MiB, and its plugins' servers more. What a session has for itself goes with
//!   its commands: folder, model, mode, MCP servers. A source's key is in the
//!   launch, so another key is another server; the old one goes with its last
//!   lease.
//! - **Start.** The program of the ZCode app with what it is to run on
//!   ([`launch`](super::launch)). It says nothing by itself: it is up once it
//!   answers a call. One start at a time for a launch, so conversations that open
//!   together share it, too, and none before the last one's process is gone.
//! - **A lease** is one connection's hold on a server: a client of its own, with
//!   its own subscriptions, and only their frames. A session is one lease's
//!   ([`Hold::claim`]).
//! - **End.** The process runs for as long as its stdin is open, so it goes when
//!   Codeg does, however that ends. It ends with its last lease. What a session
//!   still runs is for its driver to end before it lets go
//!   ([`ZCodeApi::close_session`]); the process of a reserved lease is ended
//!   whatever runs.
//!
//! [`ServerPool`] is the seam: a test has `scripted::ScriptedPool`.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::ResolvedLaunch;
use codeg_protocol::cli_run::CLI_CALLER_ENV;
use semver::Version;
use tokio::sync::{mpsc, oneshot, OwnedMutexGuard};
use tokio::time::timeout;

use super::client::{LeaseId, Server};
use super::launch::{self, default_files_root, prepare, Files, Prepared};
use super::transport::{ApiError, Inbound, ZCodeApi};
use crate::acp::stderr_tail::StderrTail;
use crate::driver::process::{
    build_command, pump_stderr, spawn, ChildProcess, LaunchSpec, ShutdownPolicy,
};

/// How long a server has to answer its first call. It takes about a second, and
/// longer where every file of its is looked at by a virus scanner.
const START_LIMIT: Duration = Duration::from_secs(60);

/// How long its program may take to say its version.
const VERSION_LIMIT: Duration = Duration::from_secs(10);

/// How long is waited for how it ended, and for the rest of its stderr.
const REPORT_LIMIT: Duration = Duration::from_secs(2);

/// How it is ended: it goes by itself once its input is closed.
const SHUTDOWN: ShutdownPolicy =
    ShutdownPolicy::close_stdin_then_terminate(Duration::from_secs(5), Duration::from_secs(2));

/// How much of its stderr is in a report.
const REPORT_LINES: usize = 40;
const REPORT_BYTES: usize = 8 * 1024;

/// The first runtime that has everything Codeg asks for.
const OLDEST: Version = Version::new(0, 18, 4);

/// Has a server for every launch.
#[async_trait]
pub trait ServerPool: Send + Sync {
    /// A lease on the server of `launch`, for a conversation in `folder`: one
    /// that runs, or a new one. Returns once it answers.
    async fn lease(&self, launch: &ResolvedLaunch, folder: &Path) -> Result<Lease, StartError>;
}

/// One connection's hold on a server that answers.
pub struct Lease {
    /// For its folder.
    pub api: Arc<dyn ZCodeApi>,
    pub inbound: mpsc::UnboundedReceiver<Inbound>,
    pub hold: Arc<dyn Hold>,
    pub version: Option<String>,
    /// The ZCode home it has, for what is in there and what it doesn't say. A
    /// test has one only where that is what it is about.
    pub home: Option<PathBuf>,
    /// The config the user has for it, likewise.
    pub config: Option<PathBuf>,
    /// What the server writes to stderr, for the diagnostics: also for the other
    /// conversations it has.
    pub stderr: Arc<StderrTail>,
}

/// The process behind a [`Lease`]. Dropping it lets go of it, too.
#[async_trait]
pub trait Hold: Send + Sync {
    /// Have the conversation `session`, by ZCode's id for it, for this connection
    /// alone until it lets go. `false` when another one on the server has it: that
    /// would end as this one opens it.
    fn claim(&self, session: &str) -> bool;

    /// Take the server out of the pool, when nobody else is on it: from now on
    /// nobody gets onto it, and [`Self::release`] ends it. `false` when somebody
    /// is, and then nothing changed. Doesn't wait: it is
    /// [`stop_verdict`](crate::driver::AgentDriver::stop_verdict)'s to ask.
    fn reserve(&self) -> bool;

    /// Let go, and return once ZCode can say nothing more to this connection:
    /// its subscriptions are ended, or the process is gone, killed when it takes
    /// too long. Again, it does nothing.
    async fn release(&self);
}

/// Why there is no server.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartError {
    /// The program couldn't be found or run.
    #[error("ZCode can't be started: {0}")]
    Spawn(String),
    /// It ended before it answered.
    #[error("{}", .0.describe())]
    Exited(ExitReport),
    /// It runs and doesn't answer.
    #[error("ZCode's server did not answer in time")]
    TimedOut,
    /// It is one that Codeg can't use.
    #[error(
        "This ZCode is too old for Codeg (runtime {version}, at least {} is needed). Update the \
         ZCode app to 4.2.1 or later, and try again",
        OLDEST
    )]
    TooOld { version: String },
}

/// How the process ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExitReport {
    /// `None` when it couldn't be observed.
    pub status: Option<ExitStatus>,
    /// The end of its stderr, redacted.
    pub stderr: String,
}

impl ExitReport {
    /// One line for a failure: the status, and stderr's last line.
    pub fn describe(&self) -> String {
        let status = match self.status {
            Some(status) => format!("ZCode's server exited ({status})"),
            None => "ZCode's server exited".to_owned(),
        };
        let mut lines = self.stderr.lines().rev().map(str::trim);
        match lines.find(|line| !line.is_empty()) {
            Some(line) => format!("{status}: {line}"),
            None => status,
        }
    }
}

/// The app-servers of this process.
pub struct ProcessPool(Arc<Servers>);

impl Default for ProcessPool {
    fn default() -> Self {
        Self::with(ProcessStarter {
            files: default_files_root(),
        })
    }
}

impl ProcessPool {
    fn with(starter: impl Starter + 'static) -> Self {
        Self(Arc::new(Servers {
            starter: Box::new(starter),
            running: Mutex::default(),
            gates: Mutex::default(),
            next_lease: AtomicU64::new(1),
        }))
    }
}

#[async_trait]
impl ServerPool for ProcessPool {
    async fn lease(&self, launch: &ResolvedLaunch, folder: &Path) -> Result<Lease, StartError> {
        let key = Key::of(launch);
        let gate = self.0.gate(&key);
        let hold = {
            let _alone = gate.lock().await;
            match self.0.join(&key) {
                Some(hold) => hold,
                None => {
                    let started = self.0.starter.start(launch).await?;
                    self.0.add(key, Arc::clone(&gate), started)
                }
            }
        };
        let Running {
            server,
            version,
            stderr,
            ..
        } = &*hold.running;
        if let Err(error) = server.tell_account().await {
            // Its other models are there all the same.
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::pool",
                "[zcode] the account's plans can't be told: {error}"
            );
        }
        let Some((api, inbound)) = server.client(hold.lease, folder) else {
            return Err(StartError::Exited(server.exited().await));
        };
        Ok(Lease {
            api,
            inbound,
            version: version.clone(),
            home: Some(launch::home(launch)),
            config: Some(launch::cli_home(launch).join("config.json")),
            stderr: Arc::clone(stderr),
            hold,
        })
    }
}

/// What makes two launches the same server. The key of a source is in it, so it
/// has no `Debug`.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    program: PathBuf,
    args: Vec<String>,
    env_set: BTreeMap<String, String>,
    env_remove: Vec<String>,
    home: BTreeMap<String, PathBuf>,
}

impl Key {
    fn of(launch: &ResolvedLaunch) -> Self {
        let mut env_set = launch.env_set.clone();
        // Each conversation has another one, and none gets to the server.
        env_set.remove(CLI_CALLER_ENV);
        Self {
            program: launch.program.clone(),
            args: launch.args.clone(),
            env_set,
            env_remove: launch.env_remove.clone(),
            home: launch.home.clone(),
        }
    }
}

/// Held by whoever starts a server for a launch, or ends the last one.
type Gate = Arc<tokio::sync::Mutex<()>>;

struct Servers {
    starter: Box<dyn Starter>,
    /// Those a new lease may be on. How many leases one has changes under this
    /// lock alone.
    running: Mutex<HashMap<Key, Arc<Running>>>,
    gates: Mutex<HashMap<Key, Gate>>,
    next_lease: AtomicU64,
}

struct Running {
    gate: Gate,
    server: Arc<Server>,
    version: Option<String>,
    stderr: Arc<StderrTail>,
    leases: AtomicUsize,
    /// `None` once it is being ended.
    process: Mutex<Option<Box<dyn Process>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Servers {
    fn gate(&self, key: &Key) -> Gate {
        let mut gates = lock(&self.gates);
        gates.retain(|_, gate| Arc::strong_count(gate) > 1);
        Arc::clone(gates.entry(key.clone()).or_default())
    }

    /// A lease on the server for `key`, if one runs.
    fn join(self: &Arc<Self>, key: &Key) -> Option<Arc<ProcessHold>> {
        let running = lock(&self.running);
        let its = running.get(key).filter(|its| !its.server.is_gone())?;
        its.leases.fetch_add(1, Ordering::Relaxed);
        Some(self.hold(Arc::clone(its)))
    }

    /// The first lease on a new one. It takes the place of one that is gone.
    fn add(self: &Arc<Self>, key: Key, gate: Gate, started: Started) -> Arc<ProcessHold> {
        let its = Arc::new(Running {
            gate,
            server: started.server,
            version: started.version,
            stderr: started.stderr,
            leases: AtomicUsize::new(1),
            process: Mutex::new(Some(started.process)),
        });
        lock(&self.running).insert(key, Arc::clone(&its));
        self.hold(its)
    }

    fn hold(self: &Arc<Self>, running: Arc<Running>) -> Arc<ProcessHold> {
        Arc::new(ProcessHold {
            servers: Arc::clone(self),
            running,
            lease: self.next_lease.fetch_add(1, Ordering::Relaxed),
            is_over: AtomicBool::new(false),
        })
    }
}

/// What is left to do for a lease that was let go of.
enum Left {
    /// The server has others: end these subscriptions.
    Subscriptions(Vec<String>),
    /// It was the last one: end the process, if nobody does yet. No other one
    /// starts for its launch until that is done.
    Process {
        process: Option<Box<dyn Process>>,
        alone: Option<OwnedMutexGuard<()>>,
    },
}

struct ProcessHold {
    servers: Arc<Servers>,
    running: Arc<Running>,
    lease: LeaseId,
    is_over: AtomicBool,
}

impl ProcessHold {
    /// Nobody gets onto the server any more.
    fn take_out(&self, running: &mut HashMap<Key, Arc<Running>>) {
        running.retain(|_, other| !Arc::ptr_eq(other, &self.running));
    }

    /// Let go of the server; `None` when that was done.
    fn let_go(&self) -> Option<Left> {
        if self.is_over.swap(true, Ordering::Relaxed) {
            return None;
        }
        let followed = self.running.server.silence(self.lease);
        let mut running = lock(&self.servers.running);
        if self.running.leases.fetch_sub(1, Ordering::Relaxed) > 1 {
            return Some(Left::Subscriptions(followed));
        }
        self.take_out(&mut running);
        Some(Left::Process {
            process: lock(&self.running.process).take(),
            // Nobody waits for it who found this one gone before.
            alone: Arc::clone(&self.running.gate).try_lock_owned().ok(),
        })
    }
}

#[async_trait]
impl Hold for ProcessHold {
    fn claim(&self, session: &str) -> bool {
        self.running.server.claim(self.lease, session)
    }

    fn reserve(&self) -> bool {
        let mut running = lock(&self.servers.running);
        let is_only = self.running.leases.load(Ordering::Relaxed) == 1;
        if !is_only || self.is_over.load(Ordering::Relaxed) {
            return false;
        }
        self.take_out(&mut running);
        true
    }

    async fn release(&self) {
        match self.let_go() {
            Some(Left::Subscriptions(ids)) => self.running.server.unsubscribe(ids).await,
            Some(Left::Process { process, alone }) => {
                if let Some(process) = process {
                    process.end().await;
                }
                drop(alone);
            }
            None => {}
        }
    }
}

impl Drop for ProcessHold {
    fn drop(&mut self) {
        // A process that is dropped ends, too.
        let Some(Left::Subscriptions(ids)) = self.let_go() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let server = Arc::clone(&self.running.server);
            runtime.spawn(async move { server.unsubscribe(ids).await });
        }
    }
}

/// Starts servers. A test has one whose servers are none of ZCode's.
#[async_trait]
trait Starter: Send + Sync {
    /// Returns once the server answers.
    async fn start(&self, launch: &ResolvedLaunch) -> Result<Started, StartError>;
}

struct Started {
    server: Arc<Server>,
    process: Box<dyn Process>,
    version: Option<String>,
    stderr: Arc<StderrTail>,
}

/// The process of a server. It is ended when this is dropped, too, without
/// anybody waiting for it.
#[async_trait]
trait Process: Send {
    /// End it, and return once it is gone.
    async fn end(self: Box<Self>);
}

struct ProcessStarter {
    /// Where the files of launches are.
    files: PathBuf,
}

#[async_trait]
impl Starter for ProcessStarter {
    async fn start(&self, launch: &ResolvedLaunch) -> Result<Started, StartError> {
        let prepared = prepare(launch, &self.files).await;
        let Prepared {
            spec,
            version,
            account,
            files,
            ..
        } = prepared.map_err(StartError::Spawn)?;
        let spawned = spawn(&spec, SHUTDOWN);
        let mut process = spawned.map_err(|error| StartError::Spawn(error.to_string()))?;
        let streams = (process.stdin.take(), process.stdout.take(), process.stderr.take());
        let (Some(stdin), Some(stdout), Some(errors)) = streams else {
            return Err(StartError::Spawn("it has no input or output".to_owned()));
        };
        let stderr = Arc::new(StderrTail::new());
        let tail = Arc::clone(&stderr);
        let errors = pump_stderr(errors, Some(Arc::new(move |line: &str| tail.push(line))));
        let exit = report(process.exit_status(), errors, Arc::clone(&stderr));
        let server = Server::start(stdin, stdout, account, exit);
        let process = Child {
            server: Arc::clone(&server),
            process: Some(process),
            _files: files,
        };

        let answers = timeout(START_LIMIT, is_up(&server));
        let (answered, version) = tokio::join!(answers, version_of(&version));
        answered.unwrap_or(Err(StartError::TimedOut))?;
        if let Some(version) = version.as_ref().filter(|version| **version < OLDEST) {
            return Err(StartError::TooOld {
                version: version.to_string(),
            });
        }
        Ok(Started {
            server,
            process: Box::new(process),
            version: version.map(|version| version.to_string()),
            stderr,
        })
    }
}

/// Wait until `server` answers, whatever it says.
async fn is_up(server: &Server) -> Result<(), StartError> {
    let answer = server.greet().await;
    if server.is_gone() || matches!(answer, Err(ApiError::NotSent(_))) {
        return Err(StartError::Exited(server.exited().await));
    }
    Ok(())
}

/// What the program says when it is run as `spec`; `None` when it says nothing
/// that is a version.
async fn version_of(spec: &LaunchSpec) -> Option<Version> {
    let mut command = build_command(spec).ok()?;
    command.kill_on_drop(true);
    let output = timeout(VERSION_LIMIT, command.output()).await.ok()?.ok()?;
    let said = String::from_utf8_lossy(&output.stdout);
    let mut words = said.split_whitespace();
    words.find_map(|word| Version::parse(word.trim_start_matches('v')).ok())
}

/// How a process ended, whose output has.
async fn report(
    status: impl Future<Output = Option<ExitStatus>>,
    errors: oneshot::Receiver<String>,
    stderr: Arc<StderrTail>,
) -> ExitReport {
    let status = timeout(REPORT_LIMIT, status).await.ok().flatten();
    // Until all of it is in `stderr`.
    let _ = timeout(REPORT_LIMIT, errors).await;
    let last = stderr.tail_since(0, REPORT_LINES, REPORT_BYTES);
    ExitReport {
        status,
        stderr: last.lines.join("\n"),
    }
}

/// The process of [`ProcessStarter`]'s, and what goes with it.
struct Child {
    server: Arc<Server>,
    process: Option<ChildProcess>,
    _files: Files,
}

#[async_trait]
impl Process for Child {
    async fn end(mut self: Box<Self>) {
        self.server.close_input();
        if let Some(process) = self.process.take() {
            process.shutdown().await;
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // `process` ends when it is dropped, and first waits for this.
        self.server.close_input();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::drivers::zcode::account::Account;
    use crate::drivers::zcode::client::tests::Peer;
    use crate::drivers::zcode::tests::launch;

    #[test]
    fn an_exit_is_told_with_the_last_thing_the_server_wrote() {
        let mut report = ExitReport::default();
        assert_eq!(report.describe(), "ZCode's server exited");
        report.stderr = "starting\nno provider configuration\n\n".to_owned();
        assert_eq!(
            StartError::Exited(report).to_string(),
            "ZCode's server exited: no provider configuration"
        );
    }

    /// The servers a pool has started, which answer everything.
    #[derive(Clone, Default)]
    struct Fakes {
        started: Arc<Mutex<Vec<Arc<Fake>>>>,
    }

    #[derive(Default)]
    struct Fake {
        /// What it was asked.
        calls: Mutex<Vec<Value>>,
        /// Held by a test that keeps the process from ending.
        stays: tokio::sync::Mutex<()>,
        ended: AtomicBool,
        crash: tokio::sync::Notify,
    }

    impl Fakes {
        fn count(&self) -> usize {
            lock(&self.started).len()
        }

        fn last(&self) -> Arc<Fake> {
            Arc::clone(lock(&self.started).last().unwrap())
        }
    }

    impl Fake {
        fn asked_for(&self, method: &str) -> usize {
            let calls = lock(&self.calls);
            calls.iter().filter(|call| call["method"] == method).count()
        }

        fn has_ended(&self) -> bool {
            self.ended.load(Ordering::Relaxed)
        }

        async fn run(self: Arc<Self>, mut zcode: Peer) {
            loop {
                let call = tokio::select! {
                    call = zcode.next() => call,
                    () = self.crash.notified() => None,
                };
                let Some(call) = call else { return };
                let id = format!("sub-{}", call["params"]["connectionId"]);
                lock(&self.calls).push(call.clone());
                zcode.answers(&call, json!({ "ack": { "subscriptionId": id } })).await;
            }
        }
    }

    struct FakeProcess(Arc<Fake>);

    #[async_trait]
    impl Process for FakeProcess {
        async fn end(self: Box<Self>) {
            let _gone = self.0.stays.lock().await;
        }
    }

    impl Drop for FakeProcess {
        fn drop(&mut self) {
            self.0.ended.store(true, Ordering::Relaxed);
        }
    }

    #[async_trait]
    impl Starter for Fakes {
        async fn start(&self, launch: &ResolvedLaunch) -> Result<Started, StartError> {
            // Whoever else wants one gets here, too.
            tokio::task::yield_now().await;
            if launch.program == Path::new("broken") {
                return Err(StartError::Spawn("it is broken".to_owned()));
            }
            let (server, zcode) = Peer::new(Account::limited(None), ExitReport::default());
            let fake = Arc::new(Fake::default());
            tokio::spawn(Arc::clone(&fake).run(zcode));
            lock(&self.started).push(Arc::clone(&fake));
            is_up(&server).await?;
            Ok(Started {
                server,
                process: Box::new(FakeProcess(fake)),
                version: Some("0.18.4".to_owned()),
                stderr: Arc::new(StderrTail::new()),
            })
        }
    }

    fn setup() -> (ProcessPool, Fakes) {
        let fakes = Fakes::default();
        (ProcessPool::with(fakes.clone()), fakes)
    }

    async fn lease(pool: &ProcessPool, launch: &ResolvedLaunch) -> Lease {
        let lease = pool.lease(launch, Path::new("/work")).await;
        lease.unwrap_or_else(|error| panic!("{error}"))
    }

    fn with(name: &str, value: &str) -> ResolvedLaunch {
        let mut launch = launch();
        launch.env_set.insert(name.to_owned(), value.to_owned());
        launch
    }

    #[tokio::test]
    async fn the_same_launch_is_one_server_until_its_last_lease() {
        let (pool, fakes) = setup();
        let one = with(CLI_CALLER_ENV, "conversation-1");
        let two = with(CLI_CALLER_ENV, "conversation-2");
        // Both at once.
        let (first, second) = tokio::join!(lease(&pool, &one), lease(&pool, &two));
        assert_eq!(fakes.count(), 1);
        let zcode = fakes.last();
        first.api.follow("s1", None).await.unwrap();

        first.hold.release().await;
        first.hold.release().await;
        assert_eq!(zcode.asked_for("v4/conversation/unsubscribe"), 1);
        assert!(!zcode.has_ended());
        second.api.follow("s2", None).await.unwrap();
        second.hold.release().await;
        assert!(zcode.has_ended());

        let third = lease(&pool, &one).await;
        assert_eq!(fakes.count(), 2);
        assert_eq!(third.version.as_deref(), Some("0.18.4"));
    }

    #[tokio::test]
    async fn another_key_is_another_server() {
        let (pool, fakes) = setup();
        let _one = lease(&pool, &with("CODEG_ZCODE_KEY", "a")).await;
        let _two = lease(&pool, &with("CODEG_ZCODE_KEY", "b")).await;
        assert_eq!(fakes.count(), 2);
    }

    #[tokio::test]
    async fn a_reserved_server_is_nobody_else_s() {
        let (pool, fakes) = setup();
        let first = lease(&pool, &launch()).await;
        let second = lease(&pool, &launch()).await;
        assert!(!first.hold.reserve());
        second.hold.release().await;
        assert!(!second.hold.reserve(), "it has let go");
        assert!(first.hold.reserve());

        let zcode = fakes.last();
        let third = lease(&pool, &launch()).await;
        assert_eq!(fakes.count(), 2);
        first.hold.release().await;
        assert!(zcode.has_ended());
        assert!(!fakes.last().has_ended());
        drop(third);
        assert!(fakes.last().has_ended());
    }

    #[tokio::test]
    async fn a_new_server_waits_until_the_last_one_is_gone() {
        let (pool, fakes) = setup();
        let launch = launch();
        let first = lease(&pool, &launch).await;
        let zcode = fakes.last();
        let stays = zcode.stays.lock().await;
        let ends = async {
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert_eq!(fakes.count(), 1);
            drop(stays);
        };
        let ((), _next, ()) = tokio::join!(first.hold.release(), lease(&pool, &launch), ends);
        assert!(zcode.has_ended());
        assert_eq!(fakes.count(), 2);
    }

    #[tokio::test]
    async fn a_dropped_lease_lets_go() {
        let (pool, fakes) = setup();
        let first = lease(&pool, &launch()).await;
        let second = lease(&pool, &launch()).await;
        first.api.follow("s1", None).await.unwrap();
        drop(first);
        let zcode = fakes.last();
        while zcode.asked_for("v4/conversation/unsubscribe") == 0 {
            tokio::task::yield_now().await;
        }
        drop(second);
        assert!(zcode.has_ended());
    }

    #[tokio::test]
    async fn a_server_that_died_is_replaced() {
        let (pool, fakes) = setup();
        let mut first = lease(&pool, &launch()).await;
        let mut second = lease(&pool, &launch()).await;
        let zcode = fakes.last();
        zcode.crash.notify_one();
        let gone = Some(Inbound::Exited(ExitReport::default()));
        assert_eq!(first.inbound.recv().await, gone);
        assert_eq!(second.inbound.recv().await, gone);
        first.hold.release().await;

        let third = lease(&pool, &launch()).await;
        assert_eq!(fakes.count(), 2);
        // The last lease on the old one takes nothing from the new one.
        second.hold.release().await;
        assert!(zcode.has_ended() && !fakes.last().has_ended());
        let _fourth = lease(&pool, &launch()).await;
        assert_eq!(fakes.count(), 2);
        drop(third);
    }

    #[tokio::test]
    async fn a_start_that_fails_leaves_nothing_behind() {
        let (pool, fakes) = setup();
        let mut broken = launch();
        broken.program = PathBuf::from("broken");
        let error = pool.lease(&broken, Path::new("/work")).await.err().unwrap();
        assert_eq!(error.to_string(), "ZCode can't be started: it is broken");
        assert!(lock(&pool.0.running).is_empty());
        lease(&pool, &launch()).await.hold.release().await;
        assert_eq!(lock(&pool.0.gates).len(), 1);
        assert_eq!(fakes.count(), 1);
    }

    /// A program that is none of ZCode's: a script which says `version`, and as a
    /// server answers its first call and then does `then`.
    #[cfg(unix)]
    fn script(dir: &Path, version: &str, then: &str) -> ResolvedLaunch {
        use std::os::unix::fs::PermissionsExt;

        let program = dir.join("zcode");
        let text = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo {version}; exit 0; fi\n\
             read -r call\n\
             {then}\n"
        );
        std::fs::write(&program, text).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&program, mode).unwrap();
        let mut launch = with("HOME", &dir.join("home").display().to_string());
        std::fs::create_dir(dir.join("home")).unwrap();
        launch.program = program;
        launch
    }

    #[cfg(unix)]
    async fn started(version: &str, then: &str) -> (tempfile::TempDir, Result<Lease, StartError>) {
        let dir = tempfile::tempdir().unwrap();
        let launch = script(dir.path(), version, then);
        let files = dir.path().join("launches");
        let pool = ProcessPool::with(ProcessStarter { files });
        let lease = pool.lease(&launch, dir.path()).await;
        (dir, lease)
    }

    #[cfg(unix)]
    const ANSWER: &str = "echo '{\"id\":1,\"result\":{}}'";

    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_runs_until_its_lease_ends() {
        let then = format!("{ANSWER}\nwhile read -r call; do :; done");
        let (dir, lease) = started("0.19.0", &then).await;
        let mut lease = lease.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(lease.version.as_deref(), Some("0.19.0"));
        let files = || std::fs::read_dir(dir.path().join("launches")).unwrap().count();
        assert_eq!(files(), 1);
        lease.hold.release().await;
        assert_eq!(files(), 0);
        assert_eq!(lease.inbound.recv().await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_that_dies_says_what_it_wrote_last() {
        let then = "echo 'bad token=sk-0123456789abcdef in config' >&2; exit 3";
        let (dir, lease) = started("0.18.4", then).await;
        let error = lease.err().unwrap();
        let StartError::Exited(report) = &error else {
            panic!("{error:?}");
        };
        assert_eq!(report.status.and_then(|status| status.code()), Some(3));
        assert!(error.to_string().contains("in config"), "{error}");
        assert!(!format!("{error:?}").contains("0123456789"), "{error:?}");
        assert_eq!(std::fs::read_dir(dir.path().join("launches")).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_that_is_too_old_is_told_to_be_updated() {
        let then = format!("{ANSWER}\nwhile read -r call; do :; done");
        let (_dir, lease) = started("0.17.12", &then).await;
        let error = lease.err().unwrap();
        assert_eq!(
            error,
            StartError::TooOld {
                version: "0.17.12".to_owned()
            }
        );
        assert!(error.to_string().contains("Update the ZCode app"), "{error}");
    }
}
