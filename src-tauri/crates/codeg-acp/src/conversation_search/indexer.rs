//! What reads the conversations into the store.
//!
//! Every process reads those whose turn ended in it. The one that holds the
//! [`ScanLock`] also looks for all that are due — the ones there were before
//! the search, and what this process can't hear: the turns of another one, an
//! import, a restored backup, an event the bus dropped. One read twice, by
//! two processes, keeps the same.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast::{error::RecvError, Receiver};
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;

use super::lock::ScanLock;
use super::messages::messages;
use super::queue::Queue;
use super::turn_ends::TurnEnds;
use super::Indexer;
use crate::acp::connection::hosted;
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{ConnectionStatus, EventEnvelope};
use crate::commands::history_transcript::saved_transcript;
use crate::db::error::DbError;
use crate::db::service::conversation_search_service::{self as store, Said};
use crate::db::AppDatabase;
use crate::logging::throttle::{LagLogThrottle, LAG_LOG_WINDOW};
use crate::web::event_bridge::{emit_event, EventEmitter, CONVERSATION_SEARCH_STATUS_EVENT};

/// So many conversations read in one go are worth merging the full-text index
/// after.
const MERGE_AFTER: usize = 200;

/// All that are due are asked for at once: one that can't be read stays due,
/// and would come first again.
const ALL_DUE: u64 = u32::MAX as u64;

/// Look for what is due now.
static WAKE: Notify = Notify::const_new();

pub(super) fn wake() {
    WAKE.notify_one();
}

/// How long things wait; a test has less time.
#[derive(Debug, Clone, Copy)]
struct Pace {
    /// From a turn's end to its reading ([`TurnEnds`]), and from the start to
    /// the first look for what is due: the app opens first.
    quiet: Duration,
    /// Between two looks for what is due, and two tries for the lock.
    scan: Duration,
    /// Between two words on how far it is.
    tell: Duration,
}

const PACE: Pace = Pace {
    quiet: Duration::from_secs(5),
    scan: Duration::from_secs(60),
    tell: Duration::from_secs(1),
};

pub(super) async fn run(indexer: Indexer) {
    run_at(PACE, indexer).await;
}

async fn run_at(pace: Pace, indexer: Indexer) {
    let Indexer {
        db,
        manager,
        emitter,
        bus,
        data_dir,
    } = indexer;
    let events = bus.subscribe();
    let runner = Runner {
        pace,
        lock: ScanLock::new(&data_dir),
        db,
        manager,
        emitter,
        data_dir,
        turn_ends: TurnEnds::new(pace.quiet),
        queue: Queue::default(),
        tasks: JoinSet::new(),
        next_scan: Instant::now() + pace.quiet,
        scanning: false,
        catching_up: false,
        caught_up: 0,
        told_at: None,
        lag: LagLogThrottle::new(LAG_LOG_WINDOW),
    };
    runner.run(events).await;
}

/// What a task of the runner's came to.
enum Done {
    Scanned(Result<Vec<i32>, DbError>),
    Read(i32),
    Merged,
}

struct Runner {
    db: AppDatabase,
    manager: ConnectionManager,
    emitter: EventEmitter,
    data_dir: PathBuf,
    pace: Pace,
    lock: ScanLock,
    turn_ends: TurnEnds,
    queue: Queue,
    tasks: JoinSet<Done>,
    next_scan: Instant,
    scanning: bool,
    /// There was something to catch up on, and that it is done was not told.
    catching_up: bool,
    /// How many were read since it began to.
    caught_up: usize,
    told_at: Option<Instant>,
    lag: LagLogThrottle,
}

impl Runner {
    /// Until the event bus closes: as long as the process runs.
    async fn run(mut self, mut events: Receiver<Arc<EventEnvelope>>) {
        loop {
            let scan_at = (!self.scanning).then_some(self.next_scan);
            let next = scan_at.into_iter().chain(self.turn_ends.next()).min();
            tokio::select! {
                event = events.recv() => match event {
                    Ok(event) => self.turn_ends.hear(&self.manager, &event).await,
                    Err(RecvError::Lagged(missed)) => self.lagged(missed),
                    Err(RecvError::Closed) => return,
                },
                Some(done) = self.tasks.join_next() => self.finish(done).await,
                () = WAKE.notified() => self.next_scan = Instant::now(),
                () = until(next) => self.tick().await,
            }
        }
    }

    /// A turn's end may be among what was missed. Its conversation is due
    /// then, for whichever process looks.
    fn lagged(&mut self, missed: u64) {
        self.next_scan = Instant::now();
        if let Some(lag) = self.lag.record(missed) {
            tracing::warn!(target: "codeg_lib::conversation_search",
                "the event bus was ahead by {} events, {} time(s) in the last {}s",
                lag.dropped,
                lag.occurrences,
                LAG_LOG_WINDOW.as_secs()
            );
        }
    }

    async fn tick(&mut self) {
        for conversation_id in self.turn_ends.take_quiet() {
            self.queue.add_fresh(conversation_id);
        }
        if !self.scanning && self.next_scan <= Instant::now() {
            self.next_scan = Instant::now() + self.pace.scan;
            if self.lock.is_ours() {
                self.scanning = true;
                let db = self.another_db();
                self.tasks
                    .spawn(async move { Done::Scanned(due(&db).await) });
            }
        }
        self.go_on().await;
    }

    async fn finish(&mut self, done: Result<Done, JoinError>) {
        match done {
            Ok(Done::Scanned(due)) => {
                self.scanning = false;
                match due {
                    Ok(due) => self.queue.set_backlog(due),
                    Err(error) => {
                        tracing::warn!(target: "codeg_lib::conversation_search",
                            "what is due to be read can't be told: {error}"
                        );
                    }
                }
                self.got_further().await;
            }
            Ok(Done::Read(conversation_id)) => {
                if self.queue.done(conversation_id) {
                    self.caught_up += 1;
                }
                self.got_further().await;
            }
            Ok(Done::Merged) => {}
            // Which one it was can't be told; what is due still is found again.
            Err(error) => {
                self.scanning = false;
                self.queue.forget_reading();
                tracing::warn!(target: "codeg_lib::conversation_search",
                    "a task of the search broke off: {error}"
                );
            }
        }
        self.go_on().await;
    }

    /// Read what may be read now, and close what was caught up on.
    async fn go_on(&mut self) {
        self.start_reads().await;
        if !self.catching_up || self.queue.is_catching_up() {
            return;
        }
        self.catching_up = false;
        self.tell().await;
        if std::mem::take(&mut self.caught_up) > MERGE_AFTER {
            let db = self.another_db();
            self.tasks.spawn(async move {
                if let Err(error) = store::optimize(&db.conn).await {
                    tracing::warn!(target: "codeg_lib::conversation_search",
                        "the full-text index is left as it is: {error}"
                    );
                }
                Done::Merged
            });
        }
    }

    /// One at a time while a turn runs, which the machine is for; else two.
    async fn start_reads(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let in_turn = in_turn(&self.manager).await;
        let at_once = if in_turn.is_empty() { 2 } else { 1 };
        while self.queue.reading() < at_once {
            let Some(conversation_id) = self.queue.next(|id| in_turn.contains(&Some(id))) else {
                return;
            };
            let db = self.another_db();
            let data_dir = self.data_dir.clone();
            self.tasks.spawn(async move {
                if let Err(error) = read(&db, &data_dir, conversation_id).await {
                    tracing::warn!(target: "codeg_lib::conversation_search",
                        conversation_id,
                        "what a conversation says can't be kept: {error}"
                    );
                }
                Done::Read(conversation_id)
            });
        }
    }

    /// Tell the clients, now and then while there is something to catch up on.
    /// [`Self::go_on`] tells the end of it.
    async fn got_further(&mut self) {
        if self.queue.is_catching_up() {
            self.catching_up = true;
            let recent = self
                .told_at
                .is_some_and(|told| told.elapsed() < self.pace.tell);
            if !recent {
                self.tell().await;
            }
        }
    }

    /// Tell the clients how far it is.
    async fn tell(&mut self) {
        self.told_at = Some(Instant::now());
        match store::status(&self.db.conn).await {
            Ok(status) => emit_event(&self.emitter, CONVERSATION_SEARCH_STATUS_EVENT, &status),
            Err(error) => {
                tracing::warn!(target: "codeg_lib::conversation_search",
                    "how far the search is can't be told: {error}"
                );
            }
        }
    }

    /// The database, for a task to hold.
    fn another_db(&self) -> AppDatabase {
        AppDatabase {
            conn: self.db.conn.clone(),
        }
    }
}

/// Never, without a time.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The conversations that are due; none while the search is off.
async fn due(db: &AppDatabase) -> Result<Vec<i32>, DbError> {
    if !store::enabled(&db.conn).await? {
        return Ok(Vec::new());
    }
    store::prune(&db.conn).await?;
    store::due(&db.conn, ALL_DUE).await
}

/// The conversation of each connection a turn runs on.
async fn in_turn(manager: &ConnectionManager) -> Vec<Option<i32>> {
    let states: Vec<_> = {
        let connections = manager.connections.lock().await;
        connections
            .values()
            .map(|connection| Arc::clone(&connection.state))
            .collect()
    };
    let mut in_turn = Vec::new();
    for state in states {
        let state = state.read().await;
        if hosted::turn_in_flight(&state) || state.status == ConnectionStatus::Prompting {
            in_turn.push(state.conversation_id);
        }
    }
    in_turn
}

/// Read what `conversation_id` says and keep it, if it is searched.
async fn read(db: &AppDatabase, data_dir: &Path, conversation_id: i32) -> Result<(), DbError> {
    let Some(ticket) = store::begin_read(&db.conn, conversation_id).await? else {
        return Ok(());
    };
    match saved_transcript(db, data_dir, conversation_id).await {
        // Refused, it changed meanwhile: it is still due.
        Ok(saved) => {
            let said = Said {
                messages: messages(saved.transcript.items()),
                taken_back: saved
                    .taken_back
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect(),
                in_part: saved.in_part,
            };
            store::store(&db.conn, &ticket, &said).await?;
        }
        Err(error) => {
            tracing::warn!(target: "codeg_lib::conversation_search",
                conversation_id,
                "a conversation can't be read: {error}"
            );
            store::read_failed(&db.conn, &ticket).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
