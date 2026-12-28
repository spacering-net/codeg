//! opencode driver: `server`. One `opencode serve --stdio --port 0` per
//! connection.
//!
//! - **Why one each.** OpenCode keeps MCP servers by folder, not by session,
//!   and `codeg-mcp` carries the token of one connection. A source's limit and
//!   its key are the process's environment, too.
//! - **Start.** The first line of stdout is `{"url": …}`: a loopback address
//!   with a port the system chose. Both streams are read on after it. Every
//!   request carries HTTP Basic `opencode:<OPENCODE_PASSWORD>`, a password made
//!   for this process, which OpenCode keeps from the tools it runs.
//! - **Lease.** The server runs for as long as its stdin is open, so it goes
//!   when Codeg does, however that ends.
//! - **Stop.** The driver interrupts the session and waits for its execution's
//!   end first: a session whose server goes in the middle of a run stays
//!   claimed, and the user's own OpenCode would go on with it when it starts
//!   next. Then stdin is closed; a server that doesn't go is killed.
//!
//! [`ServerStarter`] is the seam: [`ProcessStarter`] starts the real one, a test
//! has `scripted::ScriptedStarter`.

use std::process::ExitStatus;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::{BoxFuture, FutureExt, Shared};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::client::{Client, OpenCodeApi};
use super::events::{Feed, Following, Inbound, Reader, Stream};
use super::types::LocationRef;
use crate::acp::stderr_tail::StderrTail;
use crate::driver::process::{self, ChildProcess, LaunchSpec, LineHook, ShutdownPolicy};

/// Starts a connection's server.
#[async_trait]
pub trait ServerStarter: Send + Sync {
    /// Start one as `launch` says, whose folder is the one it answers for when
    /// a call names none; its arguments and its password are the starter's to
    /// add. Returns once it answers and its events are being read.
    async fn start(&self, launch: &LaunchSpec) -> Result<Started, StartError>;
}

/// A server that answers.
pub struct Started {
    pub api: Arc<dyn OpenCodeApi>,
    /// What it says from here on, [`Inbound::Exited`] last.
    pub inbound: mpsc::UnboundedReceiver<Inbound>,
    pub server: Arc<dyn ServerHandle>,
    pub version: String,
    /// What it writes to stderr, for the diagnostics.
    pub stderr: Arc<StderrTail>,
}

/// The process behind a connection.
#[async_trait]
pub trait ServerHandle: Send + Sync {
    /// Catch up on `session`, in the folder `at`, after the stream broke: from
    /// now on, or in a folder it has moved to. Its sub-agents' sessions are
    /// followed along with it.
    fn follow(&self, session: &str, at: &LocationRef);

    /// Stop following it: another session took its place.
    fn unfollow(&self, session: &str);

    /// Close the lease and return once the process is gone, killed when it
    /// takes too long.
    async fn stop(&self);

    /// Kill it now: it doesn't answer.
    fn kill(&self);
}

/// Why there is no server.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartError {
    /// The program couldn't be run.
    #[error("OpenCode can't be started: {0}")]
    Spawn(String),
    /// It ended, or said something else, before it said where it listens.
    #[error("{}", .0.describe())]
    Exited(ExitReport),
    /// It runs and doesn't answer.
    #[error("OpenCode's server did not answer in time")]
    TimedOut,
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
            Some(status) => format!("OpenCode's server exited ({status})"),
            None => "OpenCode's server exited".to_owned(),
        };
        let mut lines = self.stderr.lines().rev().map(str::trim);
        match lines.find(|line| !line.is_empty()) {
            Some(line) => format!("{status}: {line}"),
            None => status,
        }
    }
}

/// How long the program may take to say where it listens. A first start under a
/// virus scan, or one that upgrades a large database, can be slow.
const LISTENING: Duration = Duration::from_secs(30);
/// How long it may take to answer from then on.
const ANSWERING: Duration = Duration::from_secs(30);
/// How long it has to go by itself once its lease is closed.
const CLOSING: Duration = Duration::from_secs(5);
/// How long a program that said something else has to go by itself, and the end
/// of its stderr to be read after it went.
const GOING: Duration = Duration::from_secs(2);

/// How much of stderr's end goes into an [`ExitReport`].
const REPORT_LINES: usize = 50;
const REPORT_BYTES: usize = 8 * 1024;

/// A server that has said where it listens. It ends as this is dropped.
pub(crate) struct Listening {
    /// With its stdin, which is the lease.
    pub(crate) process: ChildProcess,
    pub(crate) url: String,
    pub(crate) password: String,
    /// Resolves once stderr has been read to its end.
    stderr_ended: oneshot::Receiver<String>,
}

/// Start `launch` as a server and wait until it says where it listens. What it
/// writes to stderr goes to `stderr`, without its password.
///
/// Must be called inside a Tokio runtime.
pub(crate) async fn listen(
    launch: &LaunchSpec,
    stderr: &Arc<StderrTail>,
) -> Result<Listening, StartError> {
    let password = uuid::Uuid::new_v4().simple().to_string();
    let mut launch = launch.clone();
    let serve = ["serve", "--stdio", "--port", "0"].map(str::to_owned);
    launch.args = serve.into_iter().chain(launch.args).collect();
    // The last one of a name counts.
    launch
        .env
        .push(("OPENCODE_PASSWORD".to_owned(), password.clone()));
    let policy = ShutdownPolicy::close_stdin_then_kill(CLOSING);
    let mut process =
        process::spawn(&launch, policy).map_err(|error| StartError::Spawn(error.to_string()))?;
    let (Some(stdout), Some(errors)) = (process.stdout.take(), process.stderr.take()) else {
        return Err(StartError::Spawn("it has no output".to_owned()));
    };

    let (tail, secret) = (Arc::clone(stderr), password.clone());
    let on_line: LineHook = Arc::new(move |line: &str| tail.push(&line.replace(&secret, "***")));
    let stderr_ended = process::pump_stderr(errors, Some(on_line));

    let mut lines = BufReader::new(stdout).lines();
    let said = match timeout(LISTENING, lines.next_line()).await {
        Ok(said) => said.ok().flatten(),
        Err(_) => {
            let _ = process.kill();
            return Err(StartError::TimedOut);
        }
    };
    let Some(url) = said.as_deref().and_then(address) else {
        if let Some(said) = said {
            // Whatever it is, it says why there is no server.
            stderr.push(&said.replace(&password, "***"));
        }
        // Mostly it goes by itself, with a status that tells more than a kill's.
        let status = timeout(GOING, process.exit_status()).await.ok().flatten();
        let _ = process.kill();
        let _ = timeout(GOING, stderr_ended).await;
        return Err(StartError::Exited(report(status, stderr)));
    };
    // Read on, so that it never has to wait for someone to.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    Ok(Listening {
        process,
        url,
        password,
        stderr_ended,
    })
}

/// The address in the first line of a server's output. Only a loopback one gets
/// the password.
fn address(line: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Ready {
        url: String,
    }
    let ready: Ready = serde_json::from_str(line.trim()).ok()?;
    let is_loopback = match url::Url::parse(&ready.url).ok()?.host()? {
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
        url::Host::Domain(name) => name == "localhost",
    };
    is_loopback.then_some(ready.url)
}

fn report(status: Option<ExitStatus>, stderr: &StderrTail) -> ExitReport {
    let end = stderr.tail_since(0, REPORT_LINES, REPORT_BYTES);
    ExitReport {
        status,
        stderr: end.lines.join("\n"),
    }
}

/// Starts real processes.
#[derive(Debug, Default)]
pub struct ProcessStarter;

#[async_trait]
impl ServerStarter for ProcessStarter {
    async fn start(&self, launch: &LaunchSpec) -> Result<Started, StartError> {
        let stderr = Arc::new(StderrTail::new());
        let Listening {
            process,
            url,
            password,
            stderr_ended,
        } = listen(launch, &stderr).await?;
        let client = Client::new(&url, &password)
            .map_err(|error| StartError::Spawn(error.to_string()))?;
        let client = Arc::new(client);

        let answers = async {
            let stream = Stream::open(&*client).await?;
            let info = client.info().await.map_err(|error| error.to_string())?;
            Ok::<_, String>((stream, info))
        };
        let (stream, info) = match timeout(ANSWERING, answers).await {
            Ok(Ok(answers)) => answers,
            silent => {
                if let Ok(Err(reason)) = silent {
                    tracing::warn!(
                        target: "codeg_lib::drivers::opencode::server",
                        "[opencode] the server doesn't answer: {reason}"
                    );
                }
                let gone = timeout(Duration::from_millis(200), process.exit_status()).await;
                let _ = process.kill();
                return Err(match gone {
                    Ok(status) => {
                        let _ = timeout(GOING, stderr_ended).await;
                        StartError::Exited(report(status, &stderr))
                    }
                    Err(_) => StartError::TimedOut,
                });
            }
        };

        let (tell, inbound) = mpsc::unbounded_channel();
        let following = Arc::new(Following::default());
        let ended = process.exit_status();
        let server = Arc::new(Server {
            ended: process.exit_status().boxed().shared(),
            process: Mutex::new(Some(process)),
            following: Arc::clone(&following),
        });
        let reader = Reader {
            feed: Arc::clone(&client) as Arc<dyn Feed>,
            api: Arc::clone(&client) as Arc<dyn OpenCodeApi>,
            following,
            inbound: tell,
        };
        let tail = Arc::clone(&stderr);
        let exited = async move {
            let status = ended.await;
            let _ = timeout(GOING, stderr_ended).await;
            report(status, &tail)
        };
        // Reading must not keep the process of a connection that is gone.
        let connection = Arc::downgrade(&server);
        let kill = move || {
            if let Some(server) = connection.upgrade() {
                server.kill();
            }
        };
        tokio::spawn(reader.run(stream, exited, kill));
        Ok(Started {
            api: client,
            inbound,
            server,
            version: info.version,
            stderr,
        })
    }
}

/// The process of a connection. It ends as this is dropped.
struct Server {
    /// `None` once it is being stopped.
    process: Mutex<Option<ChildProcess>>,
    ended: Shared<BoxFuture<'static, Option<ExitStatus>>>,
    following: Arc<Following>,
}

impl Server {
    fn process(&self) -> MutexGuard<'_, Option<ChildProcess>> {
        self.process.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl ServerHandle for Server {
    fn follow(&self, session: &str, at: &LocationRef) {
        self.following.follow(session, at);
    }

    fn unfollow(&self, session: &str) {
        self.following.unfollow(session);
    }

    async fn stop(&self) {
        let process = self.process().take();
        if let Some(process) = process {
            process.shutdown().await;
        } else {
            self.ended.clone().await;
        }
    }

    fn kill(&self) {
        if let Some(process) = self.process().as_ref() {
            if let Err(error) = process.kill() {
                tracing::warn!(
                    target: "codeg_lib::drivers::opencode::server",
                    "[opencode] the server can't be killed: {error}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exit_is_told_with_the_last_thing_the_server_wrote() {
        let mut report = ExitReport::default();
        assert_eq!(report.describe(), "OpenCode's server exited");
        report.stderr = "starting\ndatabase is locked\n\n".to_owned();
        assert_eq!(
            StartError::Exited(report).to_string(),
            "OpenCode's server exited: database is locked"
        );
    }

    #[test]
    fn only_an_address_on_this_computer_is_taken() {
        let ready = "{\"url\":\"http://127.0.0.1:4096\"}";
        assert_eq!(address(ready).as_deref(), Some("http://127.0.0.1:4096"));
        assert!(address("{\"url\":\"http://[::1]:4096\"}").is_some());
        for line in [
            "",
            "server listening on http://127.0.0.1:4096",
            "{\"url\":\"http://192.0.2.7:4096\"}",
            "{\"url\":\"http://localhost.example.com:4096\"}",
        ] {
            assert_eq!(address(line), None, "{line}");
        }
    }

    /// Programs that stand in for OpenCode.
    #[cfg(unix)]
    mod processes {
        use std::path::Path;

        use base64::Engine as _;
        use serde_json::json;

        use super::*;
        use crate::drivers::opencode::client::stub::{Act, Stub};
        use crate::drivers::opencode::client::SERVER_USER;

        /// A launch of the shell script `body`, in `dir`. It finds its password
        /// written to `password` there.
        fn launch(dir: &Path, body: &str) -> LaunchSpec {
            let program = dir.join("opencode");
            let script = format!(
                "#!/bin/sh\nprintf '%s' \"$OPENCODE_PASSWORD\" > password\n\
                 printf '%s' \"$*\" > args\n{body}\n"
            );
            crate::process::write_test_script(&program, &script);
            LaunchSpec {
                env: vec![("OPENCODE_PASSWORD".to_owned(), "the user's own".to_owned())],
                current_dir: Some(dir.to_path_buf()),
                ..LaunchSpec::new(program)
            }
        }

        fn read(dir: &Path, file: &str) -> String {
            std::fs::read_to_string(dir.join(file)).unwrap_or_default()
        }

        /// A program that says it listens at `base`, and goes when its lease
        /// is closed.
        fn serving(dir: &Path, base: &str) -> LaunchSpec {
            let body = format!(
                "echo '{{\"url\":\"{base}\"}}'\necho \"key $OPENCODE_PASSWORD\" >&2\n\
                 cat > /dev/null\nprintf closed > lease"
            );
            launch(dir, &body)
        }

        async fn started(dir: &Path) -> (Stub, Started) {
            let (stub, base) = Stub::start().await;
            let hello = json!({ "id": "evt_1", "type": "server.connected", "data": {} });
            let first = json!({ "id": "evt_2", "type": "model.updated", "data": {} });
            stub.then(Act::Stream(format!("data: {hello}\n\ndata: {first}\n\n")));
            stub.then(Act::Say(200, json!({ "version": "2.6.7", "pid": 7 })));
            let started = ProcessStarter.start(&serving(dir, &base)).await;
            match started {
                Ok(started) => (stub, started),
                Err(error) => panic!("{error}"),
            }
        }

        async fn exit(started: &mut Started) -> ExitReport {
            loop {
                let next = timeout(Duration::from_secs(10), started.inbound.recv()).await;
                match next.expect("it ends in time").expect("the exit comes last") {
                    Inbound::Exited(report) => return report,
                    Inbound::Event(_) | Inbound::Lost { .. } => {}
                    Inbound::CaughtUp(standing) => panic!("{standing:?}"),
                }
            }
        }

        #[tokio::test]
        async fn a_server_is_read_from_its_start_and_goes_when_its_lease_is_closed() {
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut started) = started(dir.path()).await;
            assert_eq!(started.version, "2.6.7");
            assert_eq!(read(dir.path(), "args"), "serve --stdio --port 0");
            let password = read(dir.path(), "password");
            assert!(password.len() >= 32, "one of its own: {password}");
            let asked = stub.asked();
            assert_eq!(asked[0].line, "GET /api/event");
            let credentials = base64::engine::general_purpose::STANDARD
                .encode(format!("{SERVER_USER}:{password}"));
            assert_eq!(asked[1].authorization, format!("Basic {credentials}"));
            let Some(Inbound::Event(event)) = started.inbound.recv().await else {
                panic!("the first event is read");
            };
            assert_eq!(event.body.kind(), "model.updated");

            started.server.stop().await;
            assert_eq!(read(dir.path(), "lease"), "closed", "it was not killed");
            let report = exit(&mut started).await;
            assert!(report.status.is_some_and(|status| status.success()));
            assert_eq!(report.stderr, "key ***");
            started.server.stop().await;
        }

        #[tokio::test]
        async fn a_connection_that_is_dropped_leaves_no_server_behind() {
            let dir = tempfile::tempdir().unwrap();
            let (_stub, started) = started(dir.path()).await;
            drop(started);
            for _ in 0..100 {
                if read(dir.path(), "lease") == "closed" {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("it still runs");
        }

        #[tokio::test]
        async fn a_killed_server_has_gone_too() {
            let dir = tempfile::tempdir().unwrap();
            let (_stub, mut started) = started(dir.path()).await;
            started.server.kill();
            let report = exit(&mut started).await;
            assert!(report.status.is_some_and(|status| !status.success()));
            assert_eq!(read(dir.path(), "lease"), "");
        }

        #[tokio::test]
        async fn a_server_that_dies_while_it_starts_says_why_without_its_password() {
            let dir = tempfile::tempdir().unwrap();
            let body = "echo \"database is locked, $OPENCODE_PASSWORD\" >&2\nexit 3";
            let died = ProcessStarter.start(&launch(dir.path(), body)).await;
            let Err(StartError::Exited(report)) = died else {
                panic!("it did not start");
            };
            assert_eq!(report.status.and_then(|status| status.code()), Some(3));
            assert_eq!(report.stderr, "database is locked, ***");
        }

        #[tokio::test]
        async fn a_program_that_says_something_else_is_no_server() {
            let dir = tempfile::tempdir().unwrap();
            let body = "echo 'opencode 1.2.3'\ncat > /dev/null";
            let other = ProcessStarter.start(&launch(dir.path(), body)).await;
            let Err(error @ StartError::Exited(_)) = other else {
                panic!("it is no server");
            };
            assert_eq!(error.to_string(), "OpenCode's server exited: opencode 1.2.3");

            let missing = LaunchSpec::new(dir.path().join("missing"));
            let error = ProcessStarter.start(&missing).await.err();
            assert!(matches!(error, Some(StartError::Spawn(_))), "{error:?}");
        }
    }
}
