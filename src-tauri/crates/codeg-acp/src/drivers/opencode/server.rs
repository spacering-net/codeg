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
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;

use super::client::OpenCodeApi;
use super::events::Inbound;
use super::types::LocationRef;
use crate::acp::stderr_tail::StderrTail;
use crate::driver::process::LaunchSpec;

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

/// Starts real processes.
#[derive(Debug, Default)]
pub struct ProcessStarter;

#[async_trait]
impl ServerStarter for ProcessStarter {
    async fn start(&self, launch: &LaunchSpec) -> Result<Started, StartError> {
        Err(StartError::Spawn(format!(
            "Codeg can't run {} as a server yet",
            launch.program.display()
        )))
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
}
