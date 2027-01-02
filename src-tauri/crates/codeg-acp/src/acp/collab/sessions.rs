//! What the engine needs of the connections agents run on. `live` is the real
//! one; tests stand in for it.

use async_trait::async_trait;

use super::turns::EndedTurn;
use crate::acp::types::AcpEvent;
use crate::db::entities::collab_session as session;

/// How a conversation's agent stands, for a message to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// It is open nowhere.
    Closed,
    /// It can't take anything now, and will by itself or once somebody acts:
    /// it is being opened, moves to another source, waits for a limit to
    /// reset, or shows a card that holds up its turn.
    Held,
    /// A message begins a turn.
    Idle { connection_id: String },
    Running(Running),
}

/// A turn that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub connection_id: String,
    /// Which turn (`SessionState::turns_completed`).
    pub turn: u64,
    /// The delivery it began with; `None`: the user's, or the agent's own.
    pub delivery_id: Option<String>,
    /// The agent began it by itself.
    pub own: bool,
    pub takes: Takes,
}

/// How a message gets into a running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    /// Put into it.
    Steer,
    /// Picked up by the agent, with `check_user_feedback`.
    Pull,
    /// Not at all.
    Nothing,
}

/// A message on its way out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub conversation_id: i32,
    pub delivery_id: String,
    pub text: String,
    /// Work somebody asked for, which extensions may refuse: a task, a
    /// message. Not a report.
    pub asks: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// Nothing went out, and it may another time.
    NotNow,
    /// Nothing went out, nor will it.
    Refused(String),
    /// Nobody can tell whether it went out.
    Unknown(String),
}

/// What is left running behind an agent's reply, that it goes on with by
/// itself.
#[async_trait]
pub trait LeftRunning: Send {
    /// Wait until it is through. `None` when the connection went, or the wait
    /// was called off.
    async fn settled(&mut self) -> Option<Settled>;
}

/// What came of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settled {
    /// What the agent said meanwhile outside any turn. What it says in a turn
    /// of its own comes with that.
    pub said: Option<String>,
    /// Still running, and given up on.
    pub leftover: Vec<String>,
}

#[async_trait]
pub trait Sessions: Send + Sync + 'static {
    async fn look(&self, conversation_id: i32) -> Look;

    /// Open the agent of `row` with all it had, or anew when it has had
    /// nothing. An error is for good: in words.
    async fn open(&self, row: &session::Model) -> Result<(), String>;

    /// Begin a turn with `message`. What becomes of it comes back as
    /// `Collab::attempted`, `Collab::received` and the end of the turn.
    async fn send(&self, connection_id: &str, message: &Outgoing) -> Result<(), SendError>;

    /// Put `message` into the running turn `turn`, and no other. `Ok`: the
    /// agent has it.
    async fn steer(
        &self,
        connection_id: &str,
        turn: u64,
        message: &Outgoing,
    ) -> Result<(), SendError>;

    /// Whether the agent got to `delivery_id`, which was put into the turn it is
    /// in: it reads that with its next step. `None` when nobody can say.
    async fn has_read(&self, conversation_id: i32, delivery_id: &str) -> Option<bool>;

    /// Whether what the agent wrote down itself of `conversation_id` names
    /// `delivery_id`. No is no proof: it may not have got to it.
    async fn own_record_names(&self, conversation_id: i32, delivery_id: &str) -> bool;

    /// The agent's last words, off its history.
    async fn last_reply(&self, conversation_id: i32, deliveries: &[String]) -> Option<String>;

    /// Whether the turn that runs is one the user began, whatever holds it up.
    async fn in_users_turn(&self, conversation_id: i32) -> bool;

    /// Take the turns of `conversation_id` that ended since, the oldest first.
    async fn ended_turns(&self, conversation_id: i32) -> Vec<EndedTurn>;

    /// How what comes for `conversation_id` while it is in a turn gets into
    /// that; `Nothing` where it isn't open.
    async fn takes(&self, conversation_id: i32) -> Takes;

    /// Whether the agent has `tell_agent`: some take no tools of Codeg's.
    async fn reaches_others(&self, conversation_id: i32) -> bool;

    /// What still runs behind the turn that just ended.
    async fn left_running(&self, conversation_id: i32) -> Option<Box<dyn LeftRunning>>;

    /// Stop the turn of `conversation_id`, and leave it open. `work`: what its
    /// turns left running stops with it.
    async fn cancel(&self, conversation_id: i32, work: bool);

    /// Have the extensions look at `message` before the agent on
    /// `connection_id` picks it up by itself: its text as they leave it.
    async fn screened(
        &self,
        connection_id: &str,
        message: &Outgoing,
    ) -> Result<String, SendError>;

    /// Whether extensions look at what asks for work, and may change it.
    fn screens(&self) -> bool {
        false
    }

    /// Close `conversation_id`, whatever it is at.
    async fn close(&self, conversation_id: i32);

    /// `conversation_id` never got its task, and is deleted: close it, and take
    /// away what was made for it to work in.
    async fn discard(&self, conversation_id: i32);

    /// The connection it is open on.
    async fn connection_of(&self, conversation_id: i32) -> Option<String>;

    /// The conversations open here that are in a turn, each with when that
    /// began, where that is known.
    async fn in_a_turn(&self) -> Vec<(i32, Option<chrono::DateTime<chrono::Utc>>)>;

    /// Whether the turn that `conversation_id` was in at `since` still runs.
    async fn still_at(&self, conversation_id: i32, since: chrono::DateTime<chrono::Utc>) -> bool;

    /// When the agent last did anything, and what; `None` where it isn't open.
    async fn last_step(&self, conversation_id: i32) -> Option<LastStep>;

    /// Something about these conversations changed that lists show.
    async fn tell_lists(&self, conversation_ids: &[i32]);

    /// What is left for `conversation_id` to wait for
    /// ([`AcpEvent::AgentsAtWork`]).
    async fn tell_left(&self, conversation_id: i32, left: AcpEvent);

    /// Something moved in the tree of `root_id` at `at`.
    async fn note_moved(&self, root_id: i32, at: chrono::DateTime<chrono::Utc>);

    /// The tree of `root_id` changed.
    fn tell_tree(&self, root_id: i32);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastStep {
    pub what: Option<String>,
    pub at: chrono::DateTime<chrono::Utc>,
    /// A card waits for the user.
    pub waits_for_user: Option<String>,
}
