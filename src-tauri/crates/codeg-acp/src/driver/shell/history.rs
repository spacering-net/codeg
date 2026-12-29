//! Where a hosted connection's transcript starts (task A2h).
//!
//! While a connection is live, clients read only its transcript, so it has to
//! hold the conversation's whole history: the segments before an account move
//! and the turns before this connection. The drivers don't replay it. The
//! host reads it from a [`HistorySource`] and puts it in place
//! (`Transcript::seed`):
//!
//! - as the connection starts, before its driver does: whatever that says lands
//!   on top of it. Not on a reconnect: the transcript is there already, with
//!   what only the live stream has;
//! - after a fork, whose items have ids of their own, before it is reported;
//! - when someone wrote the native file outside Codeg, or it couldn't be read
//!   before ([`ConnectionShell::reload_history`](super::ConnectionShell::reload_history)).
//!
//! What is published while the history is read may not be in it: that stays,
//! over the history's version.
//!
//! Seeding is not broadcast. It takes one `seq` no client ever gets, so the
//! next event shows every attached client a gap, and it loads the snapshot
//! again. A client that asks before the history a connection starts with is in
//! waits for it ([`HistoryArrival`]): it shows the conversation already, and
//! would show it empty.

use async_trait::async_trait;
use codeg_history::segments::Stretch;
use codeg_protocol::agent::ResolvedLaunch;
use tokio::sync::watch;

use crate::acp::session_state::Transcript;
use crate::app_error::AppCommandError;

/// Reads a conversation's whole history: every segment, its items and its
/// turns, with the ids the history view gives them.
/// `commands::history_transcript::ConversationHistory` is the one the
/// manager gives a host.
#[async_trait]
pub trait HistorySource: Send + Sync {
    /// The history as it is saved now; empty when nothing is. Files are read
    /// on a blocking thread.
    async fn read(&self, at: HistoryAt) -> Result<Transcript, AppCommandError>;

    /// What of its session is the segment's labelled `segment`, the one
    /// `conversation_id` is in now. All of it for a source that knows no moves.
    async fn current_stretch(
        &self,
        _conversation_id: Option<i32>,
        _segment: &str,
    ) -> Result<Stretch, AppCommandError> {
        Ok(Stretch::default())
    }
}

/// What a [`HistorySource`] is asked for.
#[derive(Debug, Clone)]
pub struct HistoryAt {
    /// The conversation the connection is on now. `None` while none is
    /// known to it: a chat's row is linked by its first prompt.
    pub conversation_id: Option<i32>,
    /// The current segment's native session. `None` as a new one opens: what
    /// the conversation has saved so far.
    pub session: Option<LiveSession>,
}

/// The native session a connection is on, and the launch it runs under: its
/// store is that launch's, whichever instance the conversation's row names
/// (a move opens the session under its target before it commits).
#[derive(Debug, Clone)]
pub struct LiveSession {
    pub session_id: String,
    pub launch: ResolvedLaunch,
}

/// The history a connection starts with, on its way into the transcript
/// ([`ConnectionShell::await_history`](super::ConnectionShell::await_history)).
/// Dropped, it doesn't come any more: the connection ended first.
#[derive(Debug)]
pub struct HistoryArrival(watch::Sender<bool>);

impl HistoryArrival {
    pub(super) fn new() -> (Self, watch::Receiver<bool>) {
        let (arrival, is_in) = watch::channel(false);
        (Self(arrival), is_in)
    }

    /// The transcript has all there is of it.
    pub(crate) fn arrived(self) {
        self.0.send_replace(true);
    }
}

/// Why [`ConnectionShell::reload_history`](super::ConnectionShell::reload_history)
/// left the transcript as it was.
#[derive(Debug, thiserror::Error)]
pub enum ReloadHistoryError {
    #[error("the connection isn't hosted natively")]
    NotHosted,
    /// Its [`HostLaunch`](super::HostLaunch) named no history source.
    #[error("the connection has no history to reload")]
    NoSource,
    /// A turn runs, or ran while the history was read.
    #[error("a turn is running; the history is reloaded between turns")]
    TurnInProgress,
    #[error("the conversation's history could not be read: {0}")]
    Unreadable(AppCommandError),
    /// No session to reload it for: the connection ended, or its session was
    /// released or replaced, before it was reloaded.
    #[error("the agent's session ended before its history was reloaded")]
    Ended,
}
