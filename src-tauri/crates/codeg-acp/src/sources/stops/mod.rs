//! What happens to a conversation whose source stops working: a usage limit,
//! no balance left, a login or key that is refused, a service that is down.
//!
//! The turn's end is held back (`driver::turn`) while it is decided and
//! carried out: it goes on with another source, waits for the reset, asks, or
//! ends with its original failure, once. Everyone waiting on the turn (a
//! delegating parent, an assistant, the work board, an extension) sees one
//! turn that took longer.
//!
//! - **A stop is a row** (`conversation_stop_service`) from the moment it
//!   begins until the attempt that goes on gives output. The card, the phone,
//!   the wait and the push all read it, so a restart loses none of them.
//!   Whoever acts on one takes it first; only one of them can.
//! - **What decides** ([`acting`]): the source picked for the next message,
//!   else the policy of the kind (`SourcePolicy::when_out`). Work nobody
//!   watches never asks: it waits where a time is known, else it ends. What
//!   started a conversation may name its source (`PickReason::Fixed`): the
//!   policy never switches that one.
//! - **What is sent** ([`continuation`]): nothing the agent's history already
//!   holds is sent into it again, and what may have got lost is never sent
//!   without the user.
//! - **Waiting** goes by the clock: one loop looks at the rows, so a computer
//!   that slept, or a Codeg that was started again, goes on when it is time.
//!   One usage read decides between going on and another wait.
//! - **Without a turn** (a restart, an idle connection that was closed) the
//!   conversation is opened again and told to go on as a new turn; a run's or
//!   a board task's through its [`StopOwners`].
//!
//! The change of the source itself is `sources::switch`.

mod acting;
pub mod continuation;
mod delivery;
mod engine;
mod live;
mod owner;
mod reason;
mod row;
mod runtime;
mod view;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

use std::sync::{Arc, LazyLock, OnceLock};

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, ConversationStop, StopAction, StopAnswered, StopOwner, StopRef,
};
use sea_orm::DatabaseConnection;
use tokio::sync::broadcast;

pub(crate) use self::continuation::{after_restart, asks_to_go_on, last_text, own_text};
pub use self::continuation::{CONTINUATION_MESSAGE, RESET_MESSAGE};
pub(crate) use self::delivery::delivered;
pub use self::engine::Stops;
pub(crate) use self::engine::{GivesWay, MenuPick};
pub(crate) use self::live::LiveStops;

use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::db::service::conversation_stop_service;
use crate::db::AppDatabase;
use crate::driver::turn::TurnController;

static STOPS: OnceLock<Arc<Stops>> = OnceLock::new();
static ASKS: LazyLock<broadcast::Sender<i32>> = LazyLock::new(|| broadcast::channel(64).0);
static CHANGES: LazyLock<broadcast::Sender<i32>> = LazyLock::new(|| broadcast::channel(256).0);

/// Install the process's stops, at startup, before any connection opens and
/// before their owners. The first call wins.
pub fn install(stops: Arc<Stops>) {
    let _ = STOPS.set(stops);
}

pub(crate) fn installed() -> Option<Arc<Stops>> {
    STOPS.get().cloned()
}

fn stops() -> Result<Arc<Stops>, AppCommandError> {
    installed()
        .ok_or_else(|| AppCommandError::task_execution_failed("Codeg is still starting up"))
}

/// Who runs a stopped conversation's work after a restart. The board and the
/// automations install one each ([`install_owners`]).
#[async_trait]
pub trait StopOwners: Send + Sync {
    /// Whether `owner` is one of theirs.
    fn owns(&self, owner: &StopOwner) -> bool;

    /// Go on with the work this conversation belongs to: open it on `on`,
    /// where the conversation is already, and send `message` as a new turn
    /// (`PromptSource::going_on`). Called while no turn is open. `false`: the
    /// work is over.
    async fn go_on(
        &self,
        owner: &StopOwner,
        conversation_id: i32,
        on: &AgentInstanceId,
        message: &str,
    ) -> Result<bool, String>;

    /// The user writes into the conversation, on `connection_id`: the turn that
    /// begins there is the work's next one. Called before the message goes out,
    /// while the stop is still there.
    async fn user_writes(&self, owner: &StopOwner, conversation_id: i32, connection_id: &str);

    /// The stop ended without going on while no turn was open: settle the work
    /// with this failure. An open turn ends with it instead.
    async fn gave_up(&self, owner: &StopOwner, conversation_id: i32, failure: &str);
}

/// Install the owners of one kind of work, at startup before [`start`].
pub fn install_owners(owners: Arc<dyn StopOwners>) {
    if let Some(stops) = installed() {
        stops.add_owners(owners);
    }
}

/// At startup, once the owners are installed: what was being acted on when
/// Codeg ended asks again, and the waits go on.
#[codeg_macros::boxed_async]
pub async fn start() {
    if let Some(stops) = installed() {
        stops.start().await;
    }
}

/// The user moved on: the conversation is archived or deleted, or the work it
/// belongs to ends. Its stop is over, and a turn held open for it ends with its
/// original failure before this returns. Never tells [`StopOwners`]: the caller
/// knows.
#[codeg_macros::boxed_async]
pub async fn moved_on(conversation_id: i32) {
    if let Some(stops) = installed() {
        stops.moved_on(conversation_id).await;
    }
}

/// A new or an edited message of the user's is about to go out: a turn held open
/// for the conversation's stop ends with its original failure before this
/// returns. The stop is over once the message went ([`GivesWay::went`]): one that
/// is refused takes no wait and no card along. `None`: there is none, or none any
/// more.
pub(crate) async fn give_way(conversation_id: i32) -> Option<GivesWay> {
    installed()?.give_way(conversation_id).await
}

/// The conversations that begin to ask, by id, as they do: for the push to the
/// phone.
pub fn asks() -> broadcast::Receiver<i32> {
    ASKS.subscribe()
}

fn ask(conversation_id: i32) {
    // Nobody may be listening.
    let _ = ASKS.send(conversation_id);
}

/// The conversations whose stop began, changed or is over, by id, as that
/// happens: for who tells of a turn that waits. What it is now says its row
/// (`conversation_stop_service::get`).
pub fn changes() -> broadcast::Receiver<i32> {
    CHANGES.subscribe()
}

fn change(conversation_id: i32) {
    let _ = CHANGES.send(conversation_id);
}

/// Whether the work that runs in `conversation_id` goes on though its turn on
/// `connection_id` failed, as the event `seq` told: the conversation waits for
/// its source, and the turn only went with its connection or gave way to the
/// user's message; or that message has begun the next turn by now.
#[codeg_macros::boxed_async]
pub async fn goes_on_after(
    manager: &ConnectionManager,
    db: &DatabaseConnection,
    conversation_id: Option<i32>,
    connection_id: &str,
    seq: u64,
) -> bool {
    // In this order: the stop is over only once the message went.
    if let Some(id) = conversation_id {
        if conversation_stop_service::rests(db, id).await.unwrap_or(false) {
            return true;
        }
    }
    let Some(state) = manager.get_state(connection_id).await else {
        return false;
    };
    let state = state.read().await;
    state.turn_in_flight || state.last_prompt_end.as_ref().is_some_and(|end| end.seq > seq)
}

/// The conversation's stop with what it can go on with, for its card.
#[codeg_macros::boxed_async]
pub async fn view(conversation_id: i32) -> Result<Option<ConversationStop>, AppCommandError> {
    match installed() {
        Some(stops) => stops.view(conversation_id).await,
        None => Ok(None),
    }
}

/// Every stop, without offers, for lists and badges.
#[codeg_macros::boxed_async]
pub async fn list(db: &AppDatabase) -> Result<Vec<ConversationStop>, AppCommandError> {
    Ok(view::list(&db.conn).await?)
}

/// Answer the stop `attempt_id` of `conversation_id`, and the `others` the user
/// ticked, the same way. The asked one comes first; it is done, or has begun to
/// wait for background work, when this returns. The others follow one after the
/// other, and say on their own cards what went wrong.
#[codeg_macros::boxed_async]
pub async fn answer(
    conversation_id: i32,
    attempt_id: String,
    action: StopAction,
    remember: bool,
    others: Vec<StopRef>,
) -> Result<Vec<StopAnswered>, AppCommandError> {
    let asked = StopRef {
        conversation_id,
        attempt_id,
    };
    stops()?.answer(asked, action, remember, others).await
}

/// The user picked `to` in the conversation's menu: while it is stopped that is
/// the answer to its card, carried out the same way.
pub(crate) async fn picked(
    conversation_id: i32,
    to: &AgentInstanceId,
    model: Option<String>,
    stop_background_work: bool,
    keep_all: bool,
) -> Result<MenuPick, AppCommandError> {
    let Some(stops) = installed() else {
        return Ok(MenuPick::NoStop);
    };
    stops
        .picked(conversation_id, to, model, stop_background_work, keep_all)
        .await
}

/// Have the ends of the turns of `turns`, the controller of the connection
/// `connection_id`, looked at. Call on the app's tokio runtime, where the tasks
/// then run (not on the connection's own thread, which they may outlive), once
/// per connection.
pub(crate) fn attach(connection_id: &str, turns: &Arc<TurnController>) {
    if let Some(stops) = installed() {
        stops.attach(connection_id, turns);
    }
}
