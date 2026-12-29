//! Background work a session left running: whether the idle sweeps must
//! spare it, and how long a silent report is believed.

use chrono::{DateTime, Utc};

use super::{ActiveDelegationState, SessionState};
use crate::acp::types::{async_task_kind, async_task_state_is_terminal};
use crate::models::BackgroundWork;
use codeg_protocol::agent::BackgroundTaskKind;

impl SessionState {
    /// What runs behind the conversation now, as its row keeps it: the
    /// async-task rows, what a watcher counts beyond them, and the
    /// conversations the agent delegated to. The agent's own turn isn't behind
    /// it.
    pub fn background_work(&self) -> Vec<BackgroundWork> {
        let rows = self.async_tasks.values().filter_map(|task| {
            let kind = async_task_kind(&task.task_type);
            if async_task_state_is_terminal(&task.state) || kind == BackgroundTaskKind::Turn {
                return None;
            }
            let given = Some(task.description.trim()).filter(|text| !text.is_empty());
            Some(BackgroundWork::new(kind, given.unwrap_or(&task.name)))
        });
        let counted = self
            .background_outstanding_tasks
            .iter()
            .filter(|task| !self.async_tasks.contains_key(&task.task_id))
            .map(|task| {
                let kind = async_task_kind(task.kind.as_str());
                let given = task.description.as_deref().map(str::trim);
                let given = given.filter(|text| !text.is_empty());
                BackgroundWork::new(kind, given.unwrap_or(&task.task_id))
            });
        let delegated = self.delegated_children.iter().map(|child| {
            let card = |card: &&ActiveDelegationState| card.child_connection_id == *child;
            let card = self.active_delegations.values().find(card);
            let given = card.map(|card| card.task_preview.trim());
            let given = given.filter(|text| !text.is_empty());
            // One without a card has no name but the tool's.
            let name = given.unwrap_or("delegate_to_agent");
            BackgroundWork::new(BackgroundTaskKind::Agent, name)
        });
        BackgroundWork::listed(rows.chain(counted).chain(delegated).collect())
    }

    /// Whether a sub-agent or a workflow runs behind the conversation
    /// ([`BackgroundWork::is_awaited`]).
    pub fn agents_at_work(&self) -> bool {
        self.background_work().iter().any(BackgroundWork::is_awaited)
    }

    /// Whether this connection has launched background work (async sub-agent /
    /// background shell task) that hasn't settled yet — the idle sweeps must
    /// not reap it (disconnecting drops the ACP connection, which
    /// terminates the agent CLI process, which kills the background work).
    ///
    /// Bounded by `background_keepalive_max_age()`: the exemption requires a
    /// `BackgroundActivity` event within the window, so a wedged/dead watcher
    /// can't pin a connection alive forever. (The watcher itself also expires
    /// tasks past the same age and emits `outstanding: 0`, which resets
    /// `background_outstanding` here — this check is the belt to that
    /// suspenders.)
    pub fn has_active_background_work(&self, now: DateTime<Utc>) -> bool {
        // OR, not a sum. The two sources — the transcript watcher's
        // `background_outstanding` and the AIR async-task table — observe
        // overlapping work through different channels, so adding them would
        // double-count the same background shell. An OR cannot: whichever
        // source still believes work is pending keeps the connection alive,
        // and reaping only resumes once BOTH have let go. That asymmetry is
        // deliberate — a false "still running" costs one idle connection, a
        // false "settled" kills the agent CLI and the work with it.
        if self.has_live_async_task(now) {
            return true;
        }
        self.watcher_counts_work(now)
            || self
                .antigravity_reconcile_at
                .is_some_and(|at| now.signed_duration_since(at) < background_keepalive_max_age())
    }

    /// Whether the transcript watcher (or another `BackgroundActivity`
    /// producer) still counts work, and reported recently enough to believe
    /// it — the watcher's half of [`Self::has_active_background_work`].
    fn watcher_counts_work(&self, now: DateTime<Utc>) -> bool {
        if self.background_outstanding == 0 {
            return false;
        }
        match self.background_activity_at {
            Some(at) => now.signed_duration_since(at) < background_keepalive_max_age(),
            None => false,
        }
    }

    /// Whether the watcher still counts a background SUB-AGENT
    /// ([`BackgroundTaskKind::Agent`](crate::acp::types::BackgroundTaskKind)),
    /// under the same age bound as its count. claude-agent-acp keeps every
    /// sub-agent out of the AIR async-task table (its `isSubagentTask` filter),
    /// so for Claude Code this is the only place a running sub-agent shows.
    pub fn has_outstanding_background_agent(&self, now: DateTime<Utc>) -> bool {
        self.watcher_counts_work(now)
            && self
                .background_outstanding_tasks
                .iter()
                .any(|t| t.kind == crate::acp::types::BackgroundTaskKind::Agent)
    }

    /// Whether any AIR async task is still non-terminal AND the adapter has
    /// said something about async tasks recently enough to believe it.
    ///
    /// The age bound is the same belt-and-suspenders the watcher's half of
    /// `has_active_background_work` carries, for the same reason: a row that
    /// never reaches a terminal state would otherwise exempt this connection
    /// from idle reaping FOREVER, and the exemption is the only thing standing
    /// between an idle connection and being reaped. The adapter does close every
    /// task it announced (terminal edge, superseding liveness level, and the
    /// end-of-stream / reset / stream-error `finishAll` paths), but a row can
    /// still strand when the terminal frame is published on a session id this
    /// connection has already left — a fork is the ordinary way there. That case
    /// is handled directly (`SessionStarted` clears the table on a session-id
    /// change); this window is what catches the ones nobody predicted.
    ///
    /// Refreshed by ANY async-task delta, so a task that keeps reporting keeps
    /// its exemption for as long as it runs — and, past a window with no
    /// frame, by the task's own output: a live row whose `output_file_path`
    /// changed within the window still counts. The window runs from the last
    /// sign of work, never from the launch, so a long run that keeps writing
    /// (a dev server, a test suite) is kept however long it takes, while a row
    /// whose terminal frame went missing still lapses once its file goes quiet.
    ///
    /// codex-acp publishes no `async_task_progress` channel at all (only
    /// `_spawned` and `_state_update`), so a codex background terminal stamps
    /// the clock once at its announcement; it is kept past that window only
    /// through an output file it names.
    pub fn has_live_async_task(&self, now: DateTime<Utc>) -> bool {
        if !self
            .async_tasks
            .values()
            .any(|t| !crate::acp::types::async_task_state_is_terminal(&t.state))
        {
            return false;
        }
        let max_age = background_keepalive_max_age();
        if self
            .async_task_activity_at
            .is_some_and(|at| now.signed_duration_since(at) < max_age)
        {
            return true;
        }
        self.latest_async_task_output()
            .is_some_and(|at| now.signed_duration_since(at) < max_age)
    }

    /// When a running async-task row's output file last changed — the newest
    /// across the rows that name one. Read from the files on every call: the
    /// rows' own frames say nothing while a task only writes.
    pub fn latest_async_task_output(&self) -> Option<DateTime<Utc>> {
        self.async_tasks
            .values()
            .filter(|t| !crate::acp::types::async_task_state_is_terminal(&t.state))
            .filter_map(|t| {
                let path = t.output_file_path.as_deref()?;
                let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
                Some(DateTime::<Utc>::from(modified))
            })
            .max()
    }
}

/// Max age of the background keep-alive: how long a connection with
/// launched-but-unresolved background work stays exempt from the idle sweeps
/// after the LAST sign of that work — a background event, or output a task
/// wrote. Never counted from the launch: work that keeps writing is kept
/// however long it runs. Configurable via
/// `CODEG_ACP_BACKGROUND_KEEPALIVE_MAX_SECS` (seconds; invalid → default 3600;
/// `0` disables the exemption entirely). Read once per process.
pub fn background_keepalive_max_age() -> chrono::Duration {
    static SECS: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let secs = *SECS.get_or_init(|| {
        std::env::var("CODEG_ACP_BACKGROUND_KEEPALIVE_MAX_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            // `chrono::Duration::seconds` below is an `expect` over
            // `try_seconds`, so it PANICS past `i64::MAX / 1000`. This value is
            // read on the 60-second idle sweep and on every background-watch
            // tick, so an out-of-range env value would abort the process from a
            // timer with nobody at the keyboard, and a panic there leaves no
            // trace of which setting caused it. Out of range is invalid input
            // like any other, so it takes the documented default.
            .filter(|v| *v >= 0 && chrono::Duration::try_seconds(*v).is_some())
            .unwrap_or(3600)
    });
    chrono::Duration::seconds(secs)
}
