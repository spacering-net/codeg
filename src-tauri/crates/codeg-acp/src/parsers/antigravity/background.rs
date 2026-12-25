//! Track the native task and its subsequent planner run in the same SQLite
//! trajectory. A task is updated in place, including while the WAL is open.
//! The stdout log can be silent for hours and is not a liveness signal.

use super::*;
use crate::acp::session_state::{background_keepalive_max_age, LiveContentBlock, SessionState};
use crate::acp::types::{
    AcpEvent, BackgroundOutstandingTask, BackgroundSettledInfo, BackgroundTaskKind,
    BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
};
use crate::parsers::truncate_str;
use crate::acp::emit::emit_with_state;
use crate::web::event_bridge::EventEmitter;
use chrono::{DateTime, Utc};
use prost::Message as _;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

struct Row {
    status: i32,
    task: Option<BackgroundOutstandingTask>,
    /// A sub-agent this session launched (`invoke_subagent`), as the task it
    /// stays until the child reports: the launch step settles at once while the
    /// child runs on, so the step's own status says nothing of the child's.
    launch: Option<BackgroundOutstandingTask>,
    /// A sub-agent's message to this session: `(sender, body)`. Its first one
    /// settles the launch.
    report: Option<(String, String)>,
    failed: bool,
    message: Option<TaskMessage>,
    arrived_while_idle: bool,
    user: bool,
    planner: bool,
    final_answer: bool,
    error: bool,
    /// The failed model call agy is about to make again.
    retry: Option<ModelCallRetry>,
}

impl Row {
    fn read(step: &Step, session: &str, foreground: bool) -> Self {
        let task = step.task.as_ref().and_then(|task| {
            let moved = task.moved_to_background_at.as_ref()?.to_utc()?;
            if task.id.split_once('/')?.0 != session {
                return None;
            }
            let call = correlating_call(step);
            Some(BackgroundOutstandingTask {
                task_id: task.id.clone(),
                kind: if call.is_some_and(|c| c.name == INVOKE_SUBAGENT_TOOL_NAME) {
                    BackgroundTaskKind::Agent
                } else {
                    BackgroundTaskKind::Shell
                },
                tool_use_id: call.map(|call| call.id.clone()).filter(|id| !id.is_empty()),
                description: Some(truncate_str(
                    &task.title,
                    BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
                )),
                started_at_ms: moved.timestamp_millis(),
            })
        });
        // A child's message is delivered like a task's notification (same
        // envelope, same priority), so the planner's reply to it is read the
        // same way: notified, processed, and — arriving while idle — a reply,
        // split off as the history parser splits it.
        let message = step
            .delivered_message()
            .filter(|m| m.recipient == session)
            .cloned();
        let report = step
            .agent_message()
            .filter(|_| message.is_some())
            .map(|(sender, body)| (sender.to_owned(), body.to_owned()));
        let launch = if task.is_some() {
            None
        } else {
            launched_task(step)
        };
        Self {
            status: step.status,
            task,
            launch,
            report,
            failed: step.exit_code().is_some_and(|code| code != 0),
            message,
            arrived_while_idle: !foreground,
            user: step.user_input.is_some(),
            planner: step.planner_response.is_some(),
            final_answer: step.final_answer(),
            error: step
                .error_message
                .as_ref()
                .is_some_and(|e| e.should_show_user)
                || (step.planner_response.is_some() && matches!(step.status, 4..=7 | 12)),
            retry: step.error_message.as_ref().and_then(|e| e.retrying()),
        }
    }
}

/// The outstanding task a sub-agent launch stands for, keyed by the child's
/// conversation id — the `sender` of the report that settles it — and pointing
/// at the launch call, whose card is the sub-agent's.
fn launched_task(step: &Step) -> Option<BackgroundOutstandingTask> {
    let call = correlating_call(step)
        .filter(|call| call.name == INVOKE_SUBAGENT_TOOL_NAME && !call.id.is_empty())?;
    let child = step.launched_subagent()?;
    let label = [child.role.trim(), child.type_name.trim()]
        .into_iter()
        .find(|label| !label.is_empty())
        .unwrap_or(child.conversation_id.as_str());
    let started = step
        .metadata
        .as_ref()
        .and_then(|m| m.created_at.as_ref())
        .and_then(Timestamp::to_utc)
        .unwrap_or_else(Utc::now);
    Some(BackgroundOutstandingTask {
        task_id: child.conversation_id.clone(),
        kind: BackgroundTaskKind::Agent,
        tool_use_id: Some(call.id.clone()),
        description: Some(truncate_str(label, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS)),
        started_at_ms: started.timestamp_millis(),
    })
}

/// Lightweight interpreted rows. Completed output bytes are read only when
/// projecting a new reply. Rows that are still running must be read again:
/// agy can add task_details and later publish the exit status at the same idx.
struct Reader {
    directory: PathBuf,
    fallback: Option<PathBuf>,
    session: String,
    epoch: DateTime<Utc>,
    conn: Option<Connection>,
    version: Option<i64>,
    next: i64,
    revisit: Vec<i64>,
    rows: BTreeMap<i64, Row>,
    yielded_before_window: bool,
    settled: HashSet<String>,
    delivered_through: i64,
    terminal_seen: HashMap<String, Instant>,
    last_tasks: Vec<BackgroundOutstandingTask>,
    last_emit: Instant,
    last_step_change_at: Instant,
    /// Launches settled by the last report, as `(launch call id, the card's
    /// settled output)`: [`Watch::refresh`] hands them to a card still in the
    /// streaming reply, which a `BackgroundActivity` settle cannot reach.
    settled_launches: Vec<(String, String)>,
    /// How many reports each settled sub-agent's settlement carried: a later
    /// one settles its card again, with every report, as history shows it.
    launch_reports: HashMap<String, usize>,
    /// The model call the last read found agy waiting to make again: the
    /// newest step, so nothing has come of it yet.
    retrying: Option<ModelCallRetry>,
}

impl Reader {
    fn new(directory: PathBuf, fallback: Option<PathBuf>, session: String) -> Self {
        let path = session_db_path(&directory, fallback.as_deref(), &session);
        let epoch = Utc::now();
        let conn = Self::open(&path);
        // A restored session has a new process. Its predecessor's unfinished
        // rows must not be reacquired or its old results announced again.
        let next = conn
            .as_ref()
            .and_then(|c| {
                c.query_row("SELECT coalesce(max(idx) + 1, 0) FROM steps", [], |r| {
                    r.get(0)
                })
                .ok()
            })
            .unwrap_or(0);
        Self {
            directory,
            fallback,
            session,
            epoch,
            conn,
            next,
            revisit: Vec::new(),
            rows: BTreeMap::new(),
            version: None,
            yielded_before_window: false,
            settled: HashSet::new(),
            delivered_through: -1,
            terminal_seen: HashMap::new(),
            last_tasks: Vec::new(),
            last_emit: Instant::now(),
            last_step_change_at: Instant::now(),
            settled_launches: Vec::new(),
            launch_reports: HashMap::new(),
            retrying: None,
        }
    }

    fn open(path: &Path) -> Option<Connection> {
        let db = open_trajectory(path)?;
        // The history reader may need a writable file descriptor for SQLite's
        // WAL index recovery. All SQL issued by this watcher is read-only.
        db.pragma_update(None, "query_only", true).ok()?;
        Some(db)
    }

    fn refresh(&mut self, foreground: bool) -> rusqlite::Result<Option<AcpEvent>> {
        if self.conn.is_none() {
            let path = session_db_path(&self.directory, self.fallback.as_deref(), &self.session);
            self.conn = Self::open(&path);
        }
        let Some(conn) = &self.conn else {
            return Err(rusqlite::Error::InvalidQuery);
        };
        // data_version must be read on the SAME connection and before the
        // snapshot: a commit during our read then dirties the next tick.
        let version: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        if self.version != Some(version) {
            let tx = conn.unchecked_transaction()?;
            let end: i64 =
                tx.query_row("SELECT coalesce(max(idx) + 1, 0) FROM steps", [], |r| {
                    r.get(0)
                })?;
            let next = self.next.min(end);
            let mut updates = Vec::new();
            let mut stage = |idx: i64, bytes: Option<Vec<u8>>| {
                let step = bytes.and_then(|b| Step::decode(b.as_slice()).ok());
                // A temporarily missing file at connection start must not
                // make a restored session's old task rows live again.
                let parsed = step
                    .filter(|step| {
                        step.metadata
                            .as_ref()
                            .and_then(|m| m.created_at.as_ref())
                            .and_then(Timestamp::to_utc)
                            .is_none_or(|at| at >= self.epoch)
                    })
                    .map(|step| (step.terminal(), Row::read(&step, &self.session, foreground)));
                updates.push((idx, parsed));
            };
            {
                let mut existing =
                    tx.prepare_cached("SELECT step_payload FROM steps WHERE idx = ?1")?;
                for &idx in self.revisit.iter().filter(|&&idx| idx < next) {
                    stage(idx, existing.query_row([idx], |r| r.get(0)).optional()?);
                }
                let mut tail = tx.prepare_cached(
                    "SELECT idx, step_payload FROM steps WHERE idx >= ?1 ORDER BY idx",
                )?;
                for row in tail.query_map([next], |r| Ok((r.get(0)?, r.get(1)?)))? {
                    let (idx, bytes) = row?;
                    stage(idx, Some(bytes));
                }
            }
            tx.commit()?;
            if !updates.is_empty() || end != self.next {
                self.last_step_change_at = Instant::now();
            }
            self.revisit.clear();
            if end < self.next {
                self.rows.retain(|idx, _| *idx < end);
                self.delivered_through = self.delivered_through.min(end - 1);
            }
            self.next = end;
            self.retrying = None;
            for (idx, parsed) in updates {
                let Some((terminal, mut row)) = parsed else {
                    self.rows.remove(&idx);
                    continue;
                };
                if !terminal {
                    self.revisit.push(idx);
                }
                if idx + 1 == end {
                    self.retrying = row.retry.take();
                }
                if self
                    .rows
                    .get(&idx)
                    .is_some_and(|prev| prev.arrived_while_idle)
                {
                    row.arrived_while_idle = true;
                }
                if row.task.is_some()
                    || row.launch.is_some()
                    || row.message.is_some()
                    || row.planner
                    || row.user
                    || row.error
                {
                    self.rows.insert(idx, row);
                }
            }
            self.version = Some(version);
        }
        self.report(foreground, Instant::now())
    }

    fn report(&mut self, foreground: bool, now: Instant) -> rusqlite::Result<Option<AcpEvent>> {
        self.report_at(foreground, now, Utc::now())
    }

    fn report_at(
        &mut self,
        foreground: bool,
        now: Instant,
        wall_now: DateTime<Utc>,
    ) -> rusqlite::Result<Option<AcpEvent>> {
        let mut notified = HashSet::new();
        // Keep the connection after the shell exits, while the planner reads
        // its native notification and possibly runs more tools.
        let mut reading = HashMap::new();
        let mut episode = None;
        let mut replies = Vec::new();
        let mut yielded = self.yielded_before_window;
        for (&idx, row) in &self.rows {
            if row.user {
                reading.clear();
                episode = None;
                yielded = false;
            }
            if let Some(msg) = &row.message {
                notified.insert(msg.sender.as_str());
                if msg.priority == 3 {
                    reading.insert(msg.sender.as_str(), idx);
                    if yielded && !msg.id.is_empty() {
                        episode = Some((idx, msg.id.as_str(), row.arrived_while_idle));
                        yielded = false;
                    }
                }
            }
            if row.planner {
                yielded = row.final_answer;
            }
            if row.final_answer || row.error {
                reading.clear();
                if let Some((start, id, idle)) = episode.take() {
                    if idx > self.delivered_through {
                        replies.push((start, idx, id.to_owned(), idle));
                    }
                }
            }
        }

        let mut tasks = Vec::new();
        let mut settled = Vec::new();
        let max_age = background_keepalive_max_age();
        let lease = max_age.to_std().unwrap_or_default();
        let mut new_settlements = Vec::new();
        // What each sub-agent has reported, by child.
        let mut reports: HashMap<&str, Vec<&str>> = HashMap::new();
        for (sender, body) in self.rows.values().filter_map(|row| row.report.as_ref()) {
            reports.entry(sender).or_default().push(body);
        }
        // A launch the harness also tracks as a native task is that task's.
        let native_calls: HashSet<&str> = self
            .rows
            .values()
            .filter_map(|row| row.task.as_ref()?.tool_use_id.as_deref())
            .collect();
        for row in self.rows.values() {
            // A native task ends with its step; a launched sub-agent with its
            // first report, which is also its result. The reports are joined
            // only when they settle: this runs on every poll.
            let (task, status, bodies) = if let Some(task) = &row.task {
                let status = match row.status {
                    STEP_STATUS_DONE if !row.failed => Some("completed"),
                    STEP_STATUS_DONE | STEP_STATUS_ERROR => Some("failed"),
                    4..=6 | 12 => Some("cancelled"),
                    _ => None,
                };
                (task, status, None)
            } else if let Some(task) = row.launch.as_ref().filter(|task| {
                task.tool_use_id
                    .as_deref()
                    .is_none_or(|call| !native_calls.contains(call))
            }) {
                match reports.get(task.task_id.as_str()) {
                    Some(bodies) => (task, Some("completed"), Some(bodies)),
                    None => (task, None, None),
                }
            } else {
                continue;
            };
            let Some(status) = status else {
                // Same bound as the Claude watcher: a command that never ends
                // (a dev server, a watch mode) — or a sub-agent that never
                // reports — stops counting once it is older than the
                // keep-alive, or the heartbeat below would pin the connection
                // and any held run forever.
                let age_ms = wall_now.timestamp_millis() - task.started_at_ms;
                if lease.is_zero() || age_ms < max_age.num_milliseconds() {
                    tasks.push(task.clone());
                }
                continue;
            };
            let launch = row.task.is_none();
            let report_count = bodies.map_or(0, Vec::len);
            let more_reports = launch
                && self
                    .launch_reports
                    .get(&task.task_id)
                    .is_some_and(|seen| *seen < report_count);
            if !self.settled.contains(&task.task_id) || more_reports {
                new_settlements.push(task.task_id.clone());
                let result = bodies.and_then(|bodies| subagent_report(bodies.iter().copied()));
                if launch {
                    self.launch_reports.insert(task.task_id.clone(), report_count);
                    if let Some(call) = &task.tool_use_id {
                        self.settled_launches.push((
                            call.clone(),
                            subagent_lifecycle_marker(&task.task_id, result.as_deref()),
                        ));
                    }
                }
                settled.push(BackgroundSettledInfo {
                    task_id: task.task_id.clone(),
                    status: status.into(),
                    // A sub-agent's card has its title already; the history
                    // parser's marker carries no summary either.
                    summary: if launch { None } else { task.description.clone() },
                    tool_use_id: task.tool_use_id.clone(),
                    result,
                    interim: false,
                });
            }
            let seen = *self
                .terminal_seen
                .entry(task.task_id.clone())
                .or_insert(now);
            let id = task.task_id.as_str();
            let processing = reading.get(id).is_some_and(|notice_idx| {
                now.duration_since(self.last_step_change_at) < lease
                    || self.revisit.iter().any(|idx| idx > notice_idx)
            });
            // Bounded like a running task: a follow-up that starts a command of
            // its own leaves a non-terminal row behind the notice, which must
            // not keep this finished task counted past the keep-alive.
            if status != "cancelled"
                && now.duration_since(seen) < lease
                && (processing || !notified.contains(id))
            {
                tasks.push(task.clone());
            }
        }
        let mut turns = Vec::new();
        let mut watermark = 0;
        for (start, end, id, idle) in &replies {
            if !foreground || *idle {
                let mut stmt = self.conn.as_ref().unwrap().prepare_cached(
                    "SELECT step_payload FROM steps WHERE idx > ?1 AND idx <= ?2 ORDER BY idx",
                )?;
                let mut steps = Vec::new();
                for item in stmt.query_map([start, end], |r| r.get::<_, Vec<u8>>(0))? {
                    if let Ok(step) = decode_step(item?.as_slice()) {
                        steps.push(step);
                    }
                }
                if let Some(mut turn) = project_steps(&steps).turns.pop() {
                    turn.id = format!("agy-bg-{id}");
                    turns.push(turn);
                    watermark = (*end + 1) as u64;
                }
            }
        }
        if let Some((_, end, _, _)) = replies.last() {
            self.delivered_through = *end;
        }
        self.settled.extend(new_settlements);
        // An unchanged, healthy DB still confirms a silent task on this live
        // connection. Refresh the bounded sweep lease without sending a UI
        // event on every poll.
        let heartbeat = (lease / 2).min(Duration::from_secs(30));
        let emit = self.last_tasks != tasks
            || !settled.is_empty()
            || !turns.is_empty()
            || (!tasks.is_empty()
                && !lease.is_zero()
                && now.duration_since(self.last_emit) >= heartbeat);
        if tasks.is_empty() && self.revisit.is_empty() {
            self.rows.clear();
            self.terminal_seen.clear();
            self.settled.clear();
            self.launch_reports.clear();
            self.yielded_before_window = yielded;
        }
        if !emit {
            return Ok(None);
        }
        self.last_emit = now;
        self.last_tasks.clone_from(&tasks);
        Ok(Some(AcpEvent::BackgroundActivity {
            session_id: self.session.clone(),
            outstanding: tasks.len() as u32,
            outstanding_tasks: tasks,
            settled,
            turns,
            watermark,
        }))
    }
}

pub struct Watch {
    reader: Arc<Mutex<Reader>>,
}

impl Watch {
    pub async fn start(dir: PathBuf, session: String) -> Option<Self> {
        if !crate::parsers::is_safe_subagent_id(&session) {
            return None;
        }
        let reader = tokio::task::spawn_blocking(move || {
            Reader::new(dir, default_trajectory_dir(), session)
        })
        .await
        .ok()?;
        Some(Self {
            reader: Arc::new(Mutex::new(reader)),
        })
    }

    pub async fn refresh(
        &self,
        state: &Arc<RwLock<SessionState>>,
        emitter: &EventEmitter,
        foreground: bool,
    ) -> bool {
        let reader = Arc::clone(&self.reader);
        // No connection/state lock across disk I/O. A failed read never
        // publishes an empty set or advances the last confirmed cursor.
        let Ok(Ok((event, launches, retrying))) = tokio::task::spawn_blocking(move || {
            let mut reader = reader.lock().expect("antigravity trajectory reader");
            let event = reader.refresh(foreground)?;
            Ok::<_, rusqlite::Error>((
                event,
                std::mem::take(&mut reader.settled_launches),
                reader.retrying.take(),
            ))
        })
        .await
        else {
            return false;
        };
        // agy rides out an overloaded or unreachable model for up to two and a
        // half minutes without a word on the ACP channel. The retry line is a
        // turn's, and the next output takes it down.
        if let Some(retry) = retrying.filter(|_| foreground) {
            emit_with_state(
                state,
                emitter,
                AcpEvent::TurnRetrying {
                    message: retry.text,
                    error_status: retry.http_status.map(i64::from),
                    attempt: retry.attempt,
                    max_retries: None,
                    retry_delay_ms: None,
                    echoed_in_reply: false,
                    echoed_text: None,
                },
            )
            .await;
        }
        // A launch whose card is still in the streaming reply: the settle below
        // can only reach a card once its turn has ended, so the card takes its
        // settled output as an update of its own call now.
        if foreground && !launches.is_empty() {
            let in_reply: Vec<(String, String)> = {
                let state = state.read().await;
                launches
                    .into_iter()
                    .filter(|(call, _)| {
                        state.live_message.as_ref().is_some_and(|message| {
                            message.content.iter().any(|block| {
                                matches!(
                                    block,
                                    LiveContentBlock::ToolCallRef { tool_call_id } if tool_call_id == call
                                )
                            })
                        })
                    })
                    .collect()
            };
            for (call, output) in in_reply {
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::ToolCallUpdate {
                        tool_call_id: call,
                        title: None,
                        status: None,
                        content: None,
                        raw_input: None,
                        raw_output: Some(output),
                        raw_output_append: None,
                        locations: None,
                        meta: None,
                        images: None,
                    },
                )
                .await;
            }
        }
        if let Some(event) = event {
            emit_with_state(state, emitter, event).await;
        }
        if state.read().await.antigravity_reconcile_at.is_some() {
            state.write().await.antigravity_reconcile_at = None;
        }
        true
    }

    pub async fn before_turn_complete(
        &self,
        state: &Arc<RwLock<SessionState>>,
        emitter: &EventEmitter,
    ) {
        if self.refresh(state, emitter, true).await {
            return;
        }
        let mut state = state.write().await;
        if state.background_outstanding > 0 || !state.active_tool_calls.is_empty() {
            // An unreadable task store can hide a launch or a completion.
            // A text-only turn without outstanding tasks has no handoff.
            state.antigravity_reconcile_at.get_or_insert_with(Utc::now);
            tracing::warn!(target: "codeg_lib::parsers::antigravity::background", "[ACP][Antigravity] trajectory unavailable at turn end; keeping the connection for reconciliation");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, ContentBlock};
    use crate::parsers::AgentParser;

    fn put(conn: &Connection, idx: i64, step: Step) {
        conn.execute(
            "INSERT OR REPLACE INTO steps VALUES (?1, ?2)",
            rusqlite::params![idx, step.encode_to_vec()],
        )
        .unwrap();
    }

    fn task(id: &str, status: i32) -> Step {
        Step {
            status,
            task: Some(NativeTask {
                id: format!("session/{id}"),
                title: id.into(),
                moved_to_background_at: Some(Timestamp {
                    seconds: Utc::now().timestamp(),
                    nanos: 0,
                }),
            }),
            ..Step::default()
        }
    }

    fn notification(id: &str) -> Step {
        Step {
            status: STEP_STATUS_DONE,
            system_message: Some(SystemMessage {
                display: None,
                kind: "task_notification".into(),
                message: Some(TaskMessage {
                    id: format!("note-{id}"),
                    recipient: "session".into(),
                    sender: format!("session/{id}"),
                    priority: 3,
                }),
            }),
            ..Step::default()
        }
    }

    fn answer(text: &str) -> Step {
        Step {
            status: STEP_STATUS_DONE,
            planner_response: Some(PlannerResponse {
                response: text.into(),
                ..Default::default()
            }),
            ..Step::default()
        }
    }

    fn db(path: &Path) -> Connection {
        let db = Connection::open(path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)").unwrap();
        db
    }

    #[test]
    fn live_wal_task_survives_turn_and_native_result_processing_then_matches_history() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("session.db");
        let writer = db(&path);
        put(&writer, 0, task("old-process", 2));
        let mut reader = Reader::new(tmp.path().into(), None, "session".into());
        put(
            &writer,
            1,
            Step {
                status: 2,
                ..Step::default()
            },
        );
        assert!(reader.refresh(true).unwrap().is_none());
        put(&writer, 1, task("test", 2)); // The launch is an in-place update.
        put(&writer, 2, answer("waiting"));
        assert!(matches!(
            reader.refresh(true).unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 1, .. })
        ));
        assert!(reader.refresh(false).unwrap().is_none());
        reader.last_emit -= Duration::from_secs(3601);
        assert!(matches!(
            reader.refresh(false).unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 1, .. })
        ));

        put(&writer, 1, task("test", STEP_STATUS_DONE));
        let Some(AcpEvent::BackgroundActivity {
            outstanding: 1,
            settled,
            ..
        }) = reader.refresh(false).unwrap()
        else {
            panic!("dropped the handoff")
        };
        assert_eq!(settled[0].status, "completed");
        put(&writer, 3, notification("test"));
        put(
            &writer,
            4,
            Step {
                status: 2,
                planner_response: Some(PlannerResponse::default()),
                ..Default::default()
            },
        );
        assert!(reader.refresh(false).unwrap().is_none());
        put(&writer, 4, answer("verified the result"));
        let Some(AcpEvent::BackgroundActivity {
            outstanding: 0,
            turns,
            settled,
            watermark,
            ..
        }) = reader.refresh(false).unwrap()
        else {
            panic!("missing autonomous reply")
        };
        assert!(settled.is_empty());
        assert_eq!(turns.len(), 1);
        let detail = AntigravityParser::with_base_dir(tmp.path().into())
            .get_conversation("session")
            .unwrap();
        assert_eq!(detail.transcript_watermark, Some(watermark));
        assert_eq!(turns[0].id, detail.turns.last().unwrap().id);
        assert!(
            matches!(&turns[0].blocks[..], [ContentBlock::Text {text}] if text == "verified the result")
        );
        assert!(reader.refresh(false).unwrap().is_none());
    }

    /// A sub-agent launch settles at once while the child runs on: it counts
    /// as background work until the child reports, and the report settles the
    /// launch's card — with what the history parser shows for it.
    #[test]
    fn a_launched_subagent_runs_until_it_reports_then_settles_its_card() {
        const CHILD: &str = "bd3cabb7-c298-4ced-ac05-8b72585fd4d4";
        let tmp = tempfile::tempdir().unwrap();
        let writer = db(&tmp.path().join("session.db"));
        let mut reader = Reader::new(tmp.path().into(), None, "session".into());
        let call = ChatToolCall {
            id: "call_invoke".into(),
            name: INVOKE_SUBAGENT_TOOL_NAME.into(),
            arguments_json: r#"{"Prompt":"List the files","Role":"File Researcher","TypeName":"research"}"#.into(),
        };
        put(
            &writer,
            0,
            Step {
                status: STEP_STATUS_DONE,
                planner_response: Some(PlannerResponse {
                    tool_calls: vec![call.clone()],
                    ..Default::default()
                }),
                ..Step::default()
            },
        );
        put(
            &writer,
            1,
            Step {
                status: STEP_STATUS_DONE,
                metadata: Some(StepMetadata {
                    tool_call: Some(call),
                    ..Default::default()
                }),
                generic_tool: Some(GenericTool {
                    result: Some(GenericResult {
                        text: "Created the following subagent:\n{}".into(),
                        render: Some(GenericRender {
                            subject: Some(GenericRenderSubject {
                                subagent: Some(LaunchedSubagent {
                                    conversation_id: CHILD.into(),
                                    role: "File Researcher".into(),
                                    type_name: "research".into(),
                                }),
                            }),
                            details: None,
                        }),
                    }),
                }),
                ..Step::default()
            },
        );
        put(&writer, 2, answer("launched"));
        let Some(AcpEvent::BackgroundActivity {
            outstanding: 1,
            outstanding_tasks,
            settled,
            ..
        }) = reader.refresh(true).unwrap()
        else {
            panic!("the running child is not counted")
        };
        assert!(settled.is_empty());
        assert_eq!(outstanding_tasks[0].task_id, CHILD);
        assert_eq!(outstanding_tasks[0].kind, BackgroundTaskKind::Agent);
        assert_eq!(outstanding_tasks[0].tool_use_id.as_deref(), Some("call_invoke"));
        assert_eq!(outstanding_tasks[0].description.as_deref(), Some("File Researcher"));
        assert!(reader.settled_launches.is_empty());

        put(
            &writer,
            3,
            Step {
                status: STEP_STATUS_DONE,
                system_message: Some(SystemMessage {
                    display: Some(SystemMessageDisplay {
                        body: Some(SystemMessageBody {
                            text: "Two files".into(),
                        }),
                    }),
                    kind: AGENT_MESSAGE_KIND.into(),
                    message: Some(TaskMessage {
                        id: "msg-1".into(),
                        recipient: "session".into(),
                        sender: CHILD.into(),
                        priority: 3,
                    }),
                }),
                ..Step::default()
            },
        );
        let Some(AcpEvent::BackgroundActivity { settled, .. }) = reader.refresh(true).unwrap() else {
            panic!("the report did not settle the launch")
        };
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].task_id, CHILD);
        assert_eq!(settled[0].status, "completed");
        assert_eq!(settled[0].tool_use_id.as_deref(), Some("call_invoke"));
        assert_eq!(settled[0].result.as_deref(), Some("Two files"));
        let marker = subagent_lifecycle_marker(CHILD, Some("Two files"));
        assert_eq!(
            reader.settled_launches,
            [("call_invoke".to_string(), marker.clone())]
        );

        let detail = AntigravityParser::with_base_dir(tmp.path().into())
            .get_conversation("session")
            .unwrap();
        let output = detail
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    ..
                } if id == "call_invoke" => output_preview.clone(),
                _ => None,
            });
        assert_eq!(output, Some(marker));
    }

    /// agy waits out an overloaded model in silence; the step it stores for
    /// each failed try raises the retry line, once, while a turn is running
    /// and nothing has come of the retry yet.
    #[tokio::test]
    async fn a_model_call_agy_makes_again_raises_the_retry_line() {
        let failed_try = |n: u32| Step {
            status: STEP_STATUS_DONE,
            error_message: Some(ErrorMessageStep {
                error: Some(ErrorDetails {
                    short_error: format!(
                        "API error (attempt {n}): Error 503, Message: The model is overloaded., \
                         Status: UNAVAILABLE, Details: []"
                    ),
                    ..Default::default()
                }),
                effect: 4,
                ..Default::default()
            }),
            ..Step::default()
        };
        let tmp = tempfile::tempdir().unwrap();
        let writer = db(&tmp.path().join("session.db"));
        let watch = Watch {
            reader: Arc::new(Mutex::new(Reader::new(
                tmp.path().into(),
                None,
                "session".into(),
            ))),
        };
        let state = Arc::new(RwLock::new(SessionState::new(
            "connection".into(),
            AgentType::Antigravity,
            None,
            "main".into(),
            None,
        )));
        let mut events = state.read().await.in_process_stream().subscribe();
        let mut refresh = async |foreground: bool| {
            assert!(watch.refresh(&state, &EventEmitter::Noop, foreground).await);
            let mut tries = Vec::new();
            while let Ok(envelope) = events.try_recv() {
                if let AcpEvent::TurnRetrying {
                    message,
                    error_status,
                    attempt,
                    ..
                } = &envelope.payload
                {
                    assert_eq!(message, "The model is overloaded.");
                    assert_eq!(*error_status, Some(503));
                    tries.push(*attempt);
                }
            }
            tries
        };

        put(&writer, 0, failed_try(1));
        assert_eq!(refresh(true).await, [Some(1)]);
        assert!(refresh(true).await.is_empty(), "told once");
        put(&writer, 1, failed_try(2));
        put(&writer, 2, failed_try(3));
        assert_eq!(refresh(true).await, [Some(3)], "only the wait under way");
        put(&writer, 3, failed_try(4));
        put(&writer, 4, answer("done"));
        assert!(refresh(true).await.is_empty(), "the retry went through");
        put(&writer, 5, failed_try(1));
        assert!(refresh(false).await.is_empty(), "no turn to show it in");
        assert!(refresh(true).await.is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_store_preserves_pending_work_and_releases_a_text_only_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let watch = Watch {
            reader: Arc::new(Mutex::new(Reader::new(
                tmp.path().into(),
                None,
                "session".into(),
            ))),
        };
        let state = Arc::new(RwLock::new(SessionState::new(
            "connection".into(),
            AgentType::Antigravity,
            None,
            "main".into(),
            None,
        )));
        watch
            .before_turn_complete(&state, &EventEmitter::Noop)
            .await;
        assert!(state.read().await.antigravity_reconcile_at.is_none());
        state.write().await.background_outstanding = 1;
        watch
            .before_turn_complete(&state, &EventEmitter::Noop)
            .await;
        assert!(state.read().await.antigravity_reconcile_at.is_some());
    }

    #[test]
    fn late_created_native_db_in_the_default_home_is_seen_by_watch_and_history() {
        let tmp = tempfile::tempdir().unwrap();
        let configured = tmp.path().join("configured");
        let default = tmp.path().join("default");
        std::fs::create_dir(&default).unwrap();
        let mut reader = Reader::new(configured.clone(), Some(default.clone()), "session".into());
        assert!(reader.refresh(true).is_err());
        let writer = db(&default.join("session.db"));
        put(&writer, 0, task("check", 2));
        put(&writer, 1, answer("waiting"));
        assert!(matches!(
            reader.refresh(true).unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 1, .. })
        ));
        let parser = AntigravityParser {
            base_dir: configured.clone(),
            legacy_dir: None,
            fallback: Some(default),
        };
        assert!(parser.get_conversation("session").is_ok());
        assert!(parser.list_conversations().unwrap().is_empty());
        std::fs::create_dir(&configured).unwrap();
        assert!(parser.list_conversations().unwrap().is_empty());
        assert!(parser.get_conversation("session").is_ok());
    }

    #[test]
    fn a_notification_without_a_follow_up_expires_and_a_running_step_holds_it_within_the_lease() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = db(&tmp.path().join("session.db"));
        let mut reader = Reader::new(tmp.path().into(), None, "session".into());
        put(&writer, 0, task("check", STEP_STATUS_DONE));
        put(&writer, 1, answer("waiting"));
        put(&writer, 2, notification("check"));
        put(
            &writer,
            3,
            Step {
                status: 2,
                ..Default::default()
            },
        );
        assert!(matches!(
            reader.refresh(false).unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 1, .. })
        ));
        let lease = background_keepalive_max_age().to_std().unwrap();
        // The store has been quiet for longer than the lease, but the step
        // after the notice is still running: the task still counts.
        reader.last_step_change_at -= lease + Duration::from_secs(1);
        let _ = reader.report(false, Instant::now()).unwrap();
        assert_eq!(reader.last_tasks.len(), 1);
        // Not past the keep-alive, though: a row that never finishes (a
        // command the follow-up started) must not pin the finished task.
        let after_lease = Instant::now() + lease + Duration::from_secs(1);
        let _ = reader.report(false, after_lease).unwrap();
        assert!(reader.last_tasks.is_empty());
        put(
            &writer,
            3,
            Step {
                status: STEP_STATUS_DONE,
                ..Default::default()
            },
        );
        // Move the fake report clock back before doing another real read.
        reader.last_emit = Instant::now();
        reader.refresh(false).unwrap();
        assert!(matches!(
            reader
                .report(false, Instant::now() + lease + Duration::from_secs(1))
                .unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 0, .. })
        ));
    }

    #[test]
    fn a_command_that_never_ends_stops_counting_past_the_keepalive() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = db(&tmp.path().join("session.db"));
        let mut reader = Reader::new(tmp.path().into(), None, "session".into());
        put(&writer, 0, task("dev-server", 2));
        put(&writer, 1, answer("server is up"));
        assert!(matches!(
            reader.refresh(false).unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 1, .. })
        ));
        let lease = background_keepalive_max_age();
        let later = Utc::now() + lease + chrono::Duration::seconds(1);
        // Still running in the store, but older than the keep-alive: dropped
        // once (no settlement — it never ended), and no heartbeat after that.
        let Some(AcpEvent::BackgroundActivity {
            outstanding: 0,
            settled,
            ..
        }) = reader.report_at(false, Instant::now(), later).unwrap()
        else {
            panic!("an expired task kept the connection")
        };
        assert!(settled.is_empty());
        reader.last_emit -= Duration::from_secs(3601);
        assert!(reader
            .report_at(false, Instant::now(), later)
            .unwrap()
            .is_none());
    }

    #[test]
    fn concurrent_failure_cancel_and_user_prompt_do_not_create_synthetic_replies() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("session.db");
        let writer = db(&path);
        let mut reader = Reader::new(tmp.path().into(), None, "session".into());
        put(&writer, 0, task("first", 2));
        put(&writer, 1, task("second", 2));
        put(&writer, 2, answer("waiting"));
        assert!(matches!(
            reader.refresh(true).unwrap(),
            Some(AcpEvent::BackgroundActivity { outstanding: 2, .. })
        ));
        put(&writer, 0, task("first", 6));
        let mut failed = task("second", STEP_STATUS_DONE);
        failed.generic_tool = Some(GenericTool {
            result: Some(GenericResult {
                render: Some(GenericRender {
                    subject: None,
                    details: Some(GenericRenderDetails {
                        command: Some(CommandResult {
                            exit_code: Some(7),
                            output: "failed".into(),
                        }),
                        ..Default::default()
                    }),
                }),
                ..Default::default()
            }),
        });
        put(&writer, 1, failed);
        put(&writer, 3, notification("second"));
        let Some(AcpEvent::BackgroundActivity {
            outstanding: 1,
            settled,
            ..
        }) = reader.refresh(false).unwrap()
        else {
            panic!("missing failure and cancellation")
        };
        assert_eq!(
            settled
                .iter()
                .map(|s| s.status.as_str())
                .collect::<Vec<_>>(),
            ["cancelled", "failed"]
        );
        put(
            &writer,
            4,
            Step {
                status: STEP_STATUS_DONE,
                user_input: Some(UserInput {
                    query: "new request".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        put(&writer, 5, answer("foreground reply"));
        let Some(AcpEvent::BackgroundActivity {
            outstanding: 0,
            turns,
            ..
        }) = reader.refresh(true).unwrap()
        else {
            panic!("did not release the completed tasks")
        };
        assert!(turns.is_empty());
        assert!(reader.refresh(false).unwrap().is_none());
    }
}
