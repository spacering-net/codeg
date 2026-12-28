//! zcode driver: `pool`. The app-servers, which conversations share.
//!
//! - **One server for one launch.** `zcode app-server --stdio` serves any number
//!   of sessions in any folders, so conversations whose launch is the same
//!   (program, home, environment, source) are on one: a process takes some 400
//!   MiB, and its plugins' servers more. What a session has for itself goes with
//!   its commands: folder, model, mode, MCP servers. A source's key is in the
//!   launch, so another key is another server; the old one goes with its last
//!   lease.
//! - **Start.** ZCode's own Node program, or the one [`acp::zcode`] finds, with
//!   what [`account`](super::account) puts in its environment. It says nothing
//!   by itself: it is up once it answers a call.
//! - **A lease** is one connection's hold on a server: a client of its own, with
//!   its own subscriptions, and only their frames.
//! - **End.** The process runs for as long as its stdin is open, so it goes when
//!   Codeg does, however that ends. It ends with its last lease. What a session
//!   still runs is for its driver to end before it lets go
//!   ([`ZCodeApi::close_session`]); the process of a reserved lease is ended
//!   whatever runs.
//!
//! [`ServerPool`] is the seam: a test has `scripted::ScriptedPool`.
//!
//! [`acp::zcode`]: crate::acp::zcode

use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::agent::ResolvedLaunch;
use tokio::sync::mpsc;

use super::transport::{Inbound, ZCodeApi};
use crate::acp::stderr_tail::StderrTail;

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
    /// What the server writes to stderr, for the diagnostics: also for the other
    /// conversations it has.
    pub stderr: Arc<StderrTail>,
}

/// The process behind a [`Lease`]. Dropping it lets go of it, too.
#[async_trait]
pub trait Hold: Send + Sync {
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
#[derive(Debug, Default)]
pub struct ProcessPool;

#[async_trait]
impl ServerPool for ProcessPool {
    async fn lease(&self, _launch: &ResolvedLaunch, _folder: &Path) -> Result<Lease, StartError> {
        Err(StartError::Spawn(super::not_yet("work").message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
