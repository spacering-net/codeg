//! Conversations that go on by themselves after a restart, where the user turned
//! that on ([`crate::commands::after_restart`]): the ones the end of the run
//! before cut off in a turn, or in a sub-agent or workflow behind one
//! (`conversation.cut_off_at`). It is what a click on "Continue" does, on the
//! source the conversation is on and no other. Whatever speaks against it,
//! before or on the way, leaves the conversation with that offer.
//!
//! - **Which.** What belongs to a board task, an automation, an assistant or
//!   another conversation, and one whose source stopped it, has a way back of its
//!   own and isn't marked. Nor does one go on whose next message is to go
//!   somewhere else ([`Pass::stays`]).
//! - **Once.** The run notes that it goes on with the conversation and takes the
//!   mark off, and only then opens it. The message goes out under an id of its
//!   own (`ConnectionManager::send_going_on`). If Codeg crashes on that, the
//!   offer is all the next run makes ([`ThisRun::crashed_on`]).
//! - **Nobody else.** Before the message goes out, it is looked at whether
//!   another program has the session open ([`elsewhere`]), a person wrote in it
//!   since, the agent's own program went on with it, or the agent answers by
//!   itself what it lost.
//!
//! The conversations of one source go on one after the other, spaced like those
//! that stopped on it ([`super::stops`]).

#[cfg(unix)]
mod elsewhere;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentInstanceId, ItemBody, StopReason, TurnOrigin, UserMessageSource};
use sea_orm::DatabaseConnection;
use tokio::time::Instant;

use super::before::has_session;
use super::picker;
use super::start::take_or_open;
use super::stops::{self, Stops};
use crate::acp::account_moves::{opens_by_itself, source_of, AccountMoves};
use crate::acp::connection::session_host::{self, SessionHost};
use crate::acp::dialect::{dialect_for, HandshakeFlag};
use crate::acp::error::AcpError;
use crate::acp::manager::{ConnectionManager, LiveConnection};
use crate::acp::types::{ConnectionStatus, PromptInputBlock, PromptSendOutcome};
use crate::app_error::AppCommandError;
use crate::commands::after_restart::{get_continue_after_restart_core, ThisRun};
use crate::commands::conversation_ops::emit_conversation_upsert;
use crate::commands::history_transcript::conversation_items;
use crate::db::entities::conversation::{self, ConversationStatus};
use crate::db::error::DbError;
use crate::db::service::{conversation_service, conversation_source_service};
use crate::models::conversation::{BackgroundWork, CutOff};

/// One that was cut off longer ago isn't what the user has in mind any more.
const NOT_BEFORE: chrono::Duration = chrono::Duration::hours(24);

/// How much later than its turn began the message of that turn may be in the
/// agent's history. A turn that a crash cut off is marked with when it began.
const WRITTEN_WITHIN: chrono::Duration = chrono::Duration::minutes(1);

/// How long the agent has nothing to do, its session open, before it is taken to
/// begin nothing by itself.
const QUIET: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 5_000 });
/// How long what it begins by itself may take.
const OWN_TURNS: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 * 60 });
/// How often it is looked at meanwhile.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 100 });

/// Write down that this run began, for the next one, and read what the one before
/// it wrote. At startup, right after what that one left running was settled.
/// `alone_since`: since when no other runtime has the database
/// (`runtime_lock::alone_since`); without that nothing goes on by itself.
#[codeg_macros::boxed_async]
pub async fn begin(
    manager: &ConnectionManager,
    conn: &DatabaseConnection,
    alone_since: Option<DateTime<Utc>>,
) {
    let Some(started) = alone_since else {
        return;
    };
    match ThisRun::begin(conn, started).await {
        Ok(run) => manager.install_this_run(run),
        Err(error) => tracing::warn!(target: "codeg_lib::sources::after_restart", %error,
            "that Codeg started wasn't written down: no conversation goes on by itself"),
    }
}

/// Have the conversations go on that may. At startup, once the stops have started
/// ([`stops::start`]). Returns before any of them is open.
#[codeg_macros::boxed_async]
pub async fn start(manager: &ConnectionManager) {
    start_with(manager, stops::installed()).await;
}

pub(crate) async fn start_with(manager: &ConnectionManager, stops: Option<Arc<Stops>>) {
    let (Some(run), Some(moves)) = (manager.this_run(), manager.moves()) else {
        return;
    };
    let pass = Arc::new(Pass { run, moves, stops });
    if !pass.is_on().await {
        return;
    }
    for (on, conversations) in pass.by_source().await {
        tokio::spawn(Arc::clone(&pass).go_on_with_each(on, conversations));
    }
}

struct Pass {
    run: Arc<ThisRun>,
    moves: Arc<AccountMoves>,
    stops: Option<Arc<Stops>>,
}

/// A conversation about to go on, its mark off.
struct Taken {
    /// As it was with the mark.
    row: conversation::Model,
    on: AgentInstanceId,
    cut_off: CutOff,
}

/// What came of one that was to go on.
enum Came {
    Sent,
    /// It went on without the message: there is nothing left to continue.
    WentOn,
    /// Somebody sent it another message first.
    Overtaken,
}

impl Pass {
    fn conn(&self) -> &DatabaseConnection {
        &self.moves.db.conn
    }

    /// Whether the user has it turned on, now.
    async fn is_on(&self) -> bool {
        let on = get_continue_after_restart_core(self.conn()).await;
        on.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::sources::after_restart", %error,
                "whether conversations go on by themselves can't be read: they don't");
            false
        })
    }

    // ── Which ───────────────────────────────────────────────────────────

    /// The conversations that may go on, by the source each is on, the one that
    /// was active last first.
    async fn by_source(&self) -> Vec<(AgentInstanceId, Vec<i32>)> {
        let mut by_source: Vec<(AgentInstanceId, Vec<i32>)> = Vec::new();
        for row in self.cut_off(None).await {
            let Some(on) = self.goes_on(&row).await else {
                continue;
            };
            match by_source.iter_mut().find(|(source, _)| *source == on) {
                Some((_, conversations)) => conversations.push(row.id),
                None => by_source.push((on, vec![row.id])),
            }
        }
        by_source
    }

    /// The conversations that were cut off with the run before, or `only` this
    /// one if it was.
    async fn cut_off(&self, only: Option<i32>) -> Vec<conversation::Model> {
        let Some(began) = self.run.before_since() else {
            return Vec::new();
        };
        let since = began.max(Utc::now() - NOT_BEFORE);
        let cut_off = conversation_service::cut_off_since(self.conn(), since, only).await;
        cut_off.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::sources::after_restart", %error,
                "which conversations were cut off can't be read: none goes on by itself");
            Vec::new()
        })
    }

    /// The source a conversation that was cut off goes on with by itself; `None`:
    /// whether it goes on is the user's to say.
    async fn goes_on(&self, row: &conversation::Model) -> Option<AgentInstanceId> {
        let lost = BackgroundWork::parse(row.background_work.as_deref());
        // A command alone that is gone says nothing of whether it is still wanted.
        let left_off = in_its_turn(row, &lost) || lost.iter().any(BackgroundWork::is_awaited);
        let is_settled = matches!(
            row.status,
            ConversationStatus::InProgress | ConversationStatus::Completed
        );
        if !left_off || is_settled || !has_session(row) || self.run.crashed_on(row) {
            return None;
        }
        let on = source_of(row).ok()?;
        let opens_none = HandshakeFlag::OpensNoSessionAgain;
        if dialect_for(on.kind()).handshake_flag(opens_none, on.kind(), None) {
            return None;
        }
        let stays = self.stays(row, &on).await;
        let stays = stays.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::sources::after_restart",
                conversation_id = row.id, %error,
                "whether a conversation can go on where it is wasn't told: it only offers to");
            false
        });
        stays.then_some(on)
    }

    /// Whether the conversation goes on with `on`, the source it is on, as far as
    /// anybody has said, and can.
    async fn stays(
        &self,
        row: &conversation::Model,
        on: &AgentInstanceId,
    ) -> Result<bool, AppCommandError> {
        let noted = conversation_source_service::get(self.conn(), row.id).await?;
        let is_picked = noted.is_some_and(|noted| noted.next_instance.is_some());
        let pending = conversation_source_service::pending_move(self.conn(), row.id).await?;
        if is_picked || pending.is_some() || self.moves.is_changing(row.id) {
            return Ok(false);
        }
        let AccountMoves { db, data_dir, .. } = &*self.moves;
        let gone = picker::gone(db, data_dir, on, Some(row.folder_id)).await?;
        Ok(gone.is_none())
    }

    // ── Going on ────────────────────────────────────────────────────────

    async fn go_on_with_each(self: Arc<Self>, on: AgentInstanceId, conversations: Vec<i32>) {
        for id in conversations {
            if let Some(stops) = &self.stops {
                stops.take_turn_on(&on).await;
            }
            if !self.is_on().await {
                return;
            }
            match self.take(id, &on).await {
                // What it waits for holds up no other.
                Ok(Some(taken)) => {
                    tokio::spawn(Arc::clone(&self).go_on_with(taken));
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(target: "codeg_lib::sources::after_restart",
                    conversation_id = id, %error,
                    "a conversation doesn't go on by itself"),
            }
        }
    }

    /// Take the conversation's mark off, so that nobody else goes on with it.
    /// `None`: somebody did, or it is the user's to say by now.
    async fn take(&self, id: i32, on: &AgentInstanceId) -> Result<Option<Taken>, DbError> {
        let row = self.cut_off(Some(id)).await.pop();
        let Some((at, row)) = row.and_then(|row| Some((row.cut_off_at?, row))) else {
            return Ok(None);
        };
        if self.goes_on(&row).await.as_ref() != Some(on) {
            return Ok(None);
        }
        let mark = CutOff {
            at,
            lost: BackgroundWork::parse(row.background_work.as_deref()),
        };
        if !self.run.goes_on_with(id, &mark, row.turn_ended_at).await? {
            return Ok(None);
        }
        let Some(cut_off) = conversation_service::take_cut_off(self.conn(), id).await? else {
            self.run.left(id).await?;
            return Ok(None);
        };
        // Without the mark it would say that what was lost runs.
        conversation_service::set_background_work(self.conn(), id, &[]).await?;
        self.tell(id).await;
        Ok(Some(Taken {
            row,
            on: on.clone(),
            cut_off,
        }))
    }

    async fn go_on_with(self: Arc<Self>, taken: Taken) {
        let id = taken.row.id;
        let settled = match self.send(&taken).await {
            Ok(Came::Sent) => {
                tracing::info!(target: "codeg_lib::sources::after_restart",
                    conversation_id = id, on = %taken.on,
                    "a conversation goes on by itself after the restart");
                return;
            }
            Ok(Came::WentOn) => self.let_go(&taken).await,
            Ok(Came::Overtaken) => Ok(()),
            Err(why) => {
                tracing::info!(target: "codeg_lib::sources::after_restart",
                    conversation_id = id, on = %taken.on, %why,
                    "a conversation doesn't go on by itself after the restart, it offers to");
                self.give_back(&taken).await.map(drop)
            }
        };
        // The mark first: a run that ends in between gives it back for this one.
        let settled = match settled {
            Ok(()) => self.run.left(id).await,
            Err(error) => Err(error),
        };
        if let Err(error) = settled {
            tracing::warn!(target: "codeg_lib::sources::after_restart",
                conversation_id = id, %error,
                "a conversation offers to continue again only after the next start");
        }
        self.tell(id).await;
    }

    /// Open the conversation, or take the connection it is open on, and send it
    /// the message, unless something speaks against it.
    async fn send(&self, taken: &Taken) -> Result<Came, String> {
        let Taken { row, on, cut_off } = taken;
        #[cfg(unix)]
        if let Some(session) = &row.external_id {
            if elsewhere::is_open(session).await.map_err(|error| error.to_string())? {
                return Err("another program has its session open".to_owned());
            }
        }
        if self.is_written_in(taken).await {
            return Err("somebody has written in its session since".to_owned());
        }
        let AccountMoves {
            manager,
            db,
            data_dir,
            emitter,
            ..
        } = &*self.moves;
        let connection_id =
            take_or_open(manager, db, data_dir, row.id, on, emitter.clone()).await?;
        let live = manager.live_connection(&connection_id).await;
        let Some((live, host)) = live.zip(session_host::of(&connection_id)) else {
            return Err("its connection ended".to_owned());
        };
        if !opens_by_itself(&host).await {
            return Err("its session doesn't open by itself".to_owned());
        }
        if !is_quiet(&live, &host).await {
            return Err("its agent is busy with something of its own".to_owned());
        }
        let session = live.state.read().await.external_id.clone();
        if host.launch().instance != *on || session != row.external_id {
            return Err("it is open somewhere else than it was".to_owned());
        }
        let last = host.shell().turn_status().last_terminal;
        if let Some(last) = last {
            let ended_well = last.origin == TurnOrigin::Agent
                && last.outcome.stop_reason == StopReason::EndTurn
                && last.outcome.failure.is_none();
            if !ended_well {
                return Err("a turn in it was ended early".to_owned());
            }
            // The agent has answered that by itself.
            if !in_its_turn(row, &cut_off.lost) {
                return Ok(Came::WentOn);
            }
        }
        if !self.is_on().await {
            return Err("it was turned off".to_owned());
        }
        // While it was opened and waited for, the user may have picked something
        // else, or somebody gone on with it.
        if !self.stays(row, on).await.map_err(|error| error.to_string())? {
            return Err("it is to go on somewhere else".to_owned());
        }
        let went_on = host.shell().went_on_since(cut_off.at).await;
        if went_on.map_err(|error| error.to_string())? {
            return Ok(Came::WentOn);
        }
        // The message takes the mark, as a click's does: whichever is first.
        if !self.give_back(taken).await.map_err(|error| error.to_string())? {
            return Ok(Came::Overtaken);
        }
        let id = format!("after-restart-{}-{}", row.id, cut_off.at.timestamp_millis());
        let text = stops::after_restart(in_its_turn(row, &cut_off.lost), &cut_off.lost);
        let message = vec![PromptInputBlock::Text { text }];
        let sent = manager
            .send_going_on(db, id, connection_id, message, row.folder_id, row.id)
            .await;
        match sent.and_then(PromptSendOutcome::into_result) {
            Ok(_) => Ok(Came::Sent),
            Err(AcpError::AlreadyContinued) => Ok(Came::Overtaken),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Whether a person has written in the session since it was cut off, as in a
    /// terminal while Codeg was away.
    async fn is_written_in(&self, taken: &Taken) -> bool {
        let Taken { row, cut_off, .. } = taken;
        let items = conversation_items(&self.moves.db, &self.moves.data_dir, row.id).await;
        let a_persons = items.iter().filter(|item| {
            matches!(
                &item.body,
                ItemBody::UserMessage { source, .. } if !matches!(
                    source,
                    UserMessageSource::Steer | UserMessageSource::Agent | UserMessageSource::Peer
                )
            )
        });
        let mut since = a_persons
            .filter_map(|item| item.at)
            .filter(|at| *at > cut_off.at)
            .peekable();
        // The message of that very turn may be written later than its mark.
        if in_its_turn(row, &cut_off.lost) && !self.run.after_a_quit() {
            since.next_if(|at| *at <= cut_off.at + WRITTEN_WITHIN);
        }
        since.next().is_some()
    }

    /// Put the mark back. `false`: a message has gone out since, and there is
    /// nothing to offer any more.
    async fn give_back(&self, taken: &Taken) -> Result<bool, DbError> {
        let Taken { row, cut_off, .. } = taken;
        conversation_service::return_cut_off(self.conn(), row.id, cut_off, row.turn_ended_at).await
    }

    /// The conversation went on by itself: nothing is cut off or lost any more.
    async fn let_go(&self, taken: &Taken) -> Result<(), DbError> {
        let (conn, id) = (self.conn(), taken.row.id);
        if self.give_back(taken).await? {
            let (from, to) = (ConversationStatus::Cancelled, ConversationStatus::PendingReview);
            conversation_service::update_status_if(conn, id, from, to).await?;
            conversation_service::drop_cut_off(conn, id).await?;
        }
        Ok(())
    }

    async fn tell(&self, id: i32) {
        emit_conversation_upsert(&self.moves.emitter, self.conn(), id).await;
    }
}

/// Whether the conversation was cut off in its turn, not only in work behind one:
/// `lost`. As the offer words it (`cut-off-turn.tsx`).
fn in_its_turn(row: &conversation::Model, lost: &[BackgroundWork]) -> bool {
    lost.is_empty() || (row.status == ConversationStatus::Cancelled && !row.turn_failed)
}

/// Wait until the agent has had nothing to do for a while: its session open
/// again, it may begin by itself with what it hears it lost. `false`: it goes on
/// for too long.
async fn is_quiet(live: &LiveConnection, host: &SessionHost) -> bool {
    let quiet = async {
        let mut since = Instant::now();
        while since.elapsed() < QUIET {
            tokio::time::sleep(LOOK).await;
            let state = live.state.read().await;
            let is_busy = host.turn_in_flight(&state)
                || state.agent_initiated_turn
                || state.status == ConnectionStatus::Prompting;
            if is_busy {
                since = Instant::now();
            }
        }
    };
    tokio::time::timeout(OWN_TURNS, quiet).await.is_ok()
}
