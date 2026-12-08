//! Transcript-tail watcher for Kimi Code (`agents/main/wire.jsonl`).
//!
//! Kimi Code (2.9.0+) runs background commands (`task.started` / `task.terminated`)
//! and sub-agents (`subagent.spawned` / `subagent.completed`), and continues in
//! autonomous follow-up turns (`turn.prompt` with non-user `origin`, such as
//! `task`, `cron_job`, or `goal_continuation`). Over ACP, `session/prompt` ends
//! on the foreground turn without announcing background work, and steered
//! follow-ups stream outside any prompt after `prompt.steered` -> `turn.ended`.
//!
//! Tailing `wire.jsonl` incrementally gives Codeg:
//! - live `AcpEvent::BackgroundActivity` accounting for the idle-sweep
//!   exemption, `turn_end_hold`, `"N running"` UI chip, and notification gating;
//! - live `AcpEvent::AsyncTask` (`task_type = "turn"`) lifecycles for autonomous
//!   turns (including a bounded grace bridge when `prompt.steered` precedes
//!   `turn.ended` across poll ticks) so `lifecycle.rs` keeps or flips the
//!   conversation status to `InProgress` while Kimi continues working.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::acp::emit::emit_with_state;
use crate::acp::session_state::{background_keepalive_max_age, SessionState};
use crate::acp::types::{
    AcpEvent, AsyncTaskDelta, BackgroundOutstandingTask, BackgroundSettledInfo, BackgroundTaskKind,
    AUTONOMOUS_TURN_TASK_TYPE, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
};
use crate::parsers::truncate_str;
use crate::web::event_bridge::EventEmitter;

/// How long a `prompt.steered` + `turn.ended` gap may hold an autonomous-turn
/// grace bridge before expiring if no steered `turn.prompt` arrives.
const STEERED_FOLLOWUP_GRACE: Duration = Duration::from_secs(5);

/// Periodic heartbeat cap so long-running background tasks and autonomous turns
/// refresh `SessionState`'s keep-alive clocks while silent.
const MAX_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

const AUTONOMOUS_TURN_NAME: &str = "Kimi Code is working";

#[derive(Debug, Clone)]
struct TrackedTask {
    task: BackgroundOutstandingTask,
    last_activity: Instant,
}

#[derive(Debug, Clone)]
struct OpenAutonomousTurn {
    turn_id: String,
    task_id: String,
    started_at: Instant,
    last_heartbeat: Instant,
}

#[derive(Debug, Clone)]
struct SyntheticSteeredTurn {
    task_id: String,
    opened_at: Instant,
}

struct Reader {
    home_dir: PathBuf,
    session_id: String,
    wire_path: Option<PathBuf>,
    offset: u64,
    last_stamp: Option<(SystemTime, u64)>,
    active_tasks: BTreeMap<String, TrackedTask>,
    task_descriptions: HashMap<String, String>,
    settled_ids: HashSet<String>,
    pending_steered: HashMap<String, Instant>,
    active_autonomous_turn: Option<OpenAutonomousTurn>,
    synthetic_steered_turn: Option<SyntheticSteeredTurn>,
    suppressed_turn_id: Option<String>,
    next_seq: u64,
    last_tasks: Vec<BackgroundOutstandingTask>,
    last_bg_emit: Instant,
    steered_turn_ended_pending: bool,
}

impl Reader {
    fn new(home_dir: PathBuf, session_id: String) -> Self {
        let now = Instant::now();
        let wire_path = locate_wire_path(&home_dir, &session_id);
        // Seek an already-existing wire to EOF so a resumed/reopened session
        // never resurrects unfinished tasks left behind by a dead process.
        let (offset, last_stamp) = wire_path
            .as_deref()
            .and_then(read_file_stamp)
            .map(|stamp| (stamp.1, Some(stamp)))
            .unwrap_or((0, None));

        Self {
            home_dir,
            session_id,
            wire_path,
            offset,
            last_stamp,
            active_tasks: BTreeMap::new(),
            task_descriptions: HashMap::new(),
            settled_ids: HashSet::new(),
            pending_steered: HashMap::new(),
            active_autonomous_turn: None,
            synthetic_steered_turn: None,
            suppressed_turn_id: None,
            next_seq: 0,
            last_tasks: Vec::new(),
            last_bg_emit: now,
            steered_turn_ended_pending: false,
        }
    }

    fn next_id(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    fn refresh(&mut self) -> Vec<AcpEvent> {
        self.refresh_at(Instant::now(), Utc::now())
    }

    fn refresh_at(&mut self, now: Instant, wall_now: DateTime<Utc>) -> Vec<AcpEvent> {
        if self.wire_path.is_none() {
            self.wire_path = locate_wire_path(&self.home_dir, &self.session_id);
            self.offset = 0;
            self.last_stamp = None;
        }

        let mut events = Vec::new();
        let mut settled = Vec::new();

        if let Some(wire_path) = self.wire_path.clone() {
            if let Some(stamp) = read_file_stamp(&wire_path) {
                if stamp.1 < self.offset {
                    self.offset = 0;
                    self.last_stamp = None;
                }
                if self.last_stamp != Some(stamp) {
                    if let Some(lines) = self.read_new_lines(&wire_path) {
                        for line in lines {
                            self.handle_line(&line, now, wall_now, &mut events, &mut settled);
                        }
                    }
                    self.last_stamp = read_file_stamp(&wire_path);
                }
            }
        }

        self.apply_post_batch_and_maintenance(now, &mut events, &mut settled);
        events
    }

    fn suppress_current_turn(&mut self) -> Vec<AcpEvent> {
        let mut events = Vec::new();
        if let Some(open) = self.active_autonomous_turn.take() {
            self.suppressed_turn_id = Some(open.turn_id);
            events.push(autonomous_turn_delta(open.task_id, false, None, Some("stopped")));
        }
        if let Some(syn) = self.synthetic_steered_turn.take() {
            events.push(autonomous_turn_delta(syn.task_id, false, None, Some("stopped")));
        }
        self.pending_steered.clear();
        self.steered_turn_ended_pending = false;
        events
    }

    fn read_new_lines(&mut self, path: &Path) -> Option<Vec<String>> {
        let mut file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < self.offset {
            self.offset = 0;
        }
        if len == self.offset {
            return Some(Vec::new());
        }
        file.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).ok()?;
        let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
            return Some(Vec::new());
        };
        let consumed = last_nl + 1;
        self.offset += consumed as u64;
        let text = String::from_utf8_lossy(&buf[..consumed]);
        let lines = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        Some(lines)
    }

    fn handle_line(
        &mut self,
        line: &str,
        now: Instant,
        wall_now: DateTime<Utc>,
        events: &mut Vec<AcpEvent>,
        settled: &mut Vec<BackgroundSettledInfo>,
    ) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(record_type) = record.get("type").and_then(Value::as_str) else {
            return;
        };

        match record_type {
            "task.started" => self.handle_task_started(&record, now, wall_now),
            "task.terminated" | "task.completed" | "task.failed" | "task.cancelled" => {
                self.handle_task_finished(&record, record_type, settled);
            }
            "subagent.spawned" => self.handle_subagent_spawned(&record, now, wall_now),
            "subagent.completed" | "subagent.failed" | "subagent.cancelled" => {
                self.handle_subagent_finished(&record, record_type, settled);
            }
            "prompt.steered" => self.handle_prompt_steered(&record, now),
            "turn.prompt" => self.handle_turn_prompt(&record, now, events),
            "turn.ended" => self.handle_turn_ended(&record, now, events),
            _ => {}
        }
    }

    fn handle_task_started(&mut self, record: &Value, now: Instant, wall_now: DateTime<Utc>) {
        let Some(info) = record.get("info").and_then(Value::as_object) else {
            return;
        };
        let Some(task_id) = non_empty_str(info.get("taskId")) else {
            return;
        };
        if let Some(status) = non_empty_str(info.get("status")) {
            if is_terminal_kimi_status(status) {
                return;
            }
        }
        let kind = match non_empty_str(info.get("kind")) {
            Some(k) if k.eq_ignore_ascii_case("agent") || k.eq_ignore_ascii_case("subagent") => {
                BackgroundTaskKind::Agent
            }
            _ => BackgroundTaskKind::Shell,
        };
        let raw_desc = non_empty_str(info.get("description"))
            .or_else(|| non_empty_str(info.get("command")))
            .unwrap_or(task_id);
        let description = truncate_str(raw_desc, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS);
        let tool_use_id = non_empty_str(info.get("parentToolCallId")).map(str::to_string);
        let started_at_ms = info
            .get("startedAt")
            .and_then(Value::as_i64)
            .or_else(|| record.get("time").and_then(Value::as_i64))
            .unwrap_or_else(|| wall_now.timestamp_millis());

        self.settled_ids.remove(task_id);
        self.task_descriptions
            .insert(task_id.to_string(), description.clone());
        self.active_tasks.insert(
            task_id.to_string(),
            TrackedTask {
                task: BackgroundOutstandingTask {
                    task_id: task_id.to_string(),
                    kind,
                    tool_use_id,
                    description: Some(description),
                    started_at_ms,
                },
                last_activity: now,
            },
        );
    }

    fn handle_task_finished(
        &mut self,
        record: &Value,
        record_type: &str,
        settled: &mut Vec<BackgroundSettledInfo>,
    ) {
        let info = record.get("info").and_then(Value::as_object);
        let Some(task_id) = info
            .and_then(|i| non_empty_str(i.get("taskId")))
            .or_else(|| non_empty_str(record.get("taskId")))
        else {
            return;
        };
        let removed = self.active_tasks.remove(task_id);
        let status = info
            .and_then(|i| non_empty_str(i.get("status")))
            .unwrap_or_else(|| match record_type.strip_prefix("task.") {
                Some("terminated") => "completed",
                Some(rest) => rest,
                None => "completed",
            })
            .to_string();
        if self.settled_ids.insert(task_id.to_string()) {
            let summary = removed
                .as_ref()
                .and_then(|t| t.task.description.clone())
                .or_else(|| self.task_descriptions.get(task_id).cloned())
                .or_else(|| {
                    info.and_then(|i| non_empty_str(i.get("description")))
                        .map(|s| truncate_str(s, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS))
                });
            let tool_use_id = removed
                .and_then(|t| t.task.tool_use_id)
                .or_else(|| info.and_then(|i| non_empty_str(i.get("parentToolCallId"))).map(str::to_string));
            settled.push(BackgroundSettledInfo {
                task_id: task_id.to_string(),
                status,
                summary,
                tool_use_id,
                result: None,
                interim: false,
            });
        }
    }

    fn handle_subagent_spawned(&mut self, record: &Value, now: Instant, wall_now: DateTime<Utc>) {
        let Some(subagent_id) = extract_subagent_id(record) else {
            return;
        };
        let info = record.get("info").and_then(Value::as_object);
        let detached = info
            .and_then(|i| i.get("detached"))
            .and_then(Value::as_bool)
            .or_else(|| record.get("detached").and_then(Value::as_bool));
        let background = info
            .and_then(|i| i.get("background"))
            .and_then(Value::as_bool)
            .or_else(|| record.get("background").and_then(Value::as_bool));
        if detached == Some(false) && background == Some(false) {
            return;
        }
        if let Some(status) = info
            .and_then(|i| non_empty_str(i.get("status")))
            .or_else(|| non_empty_str(record.get("status")))
        {
            if is_terminal_kimi_status(status) {
                return;
            }
        }
        let raw_desc = info
            .and_then(|i| non_empty_str(i.get("description")))
            .or_else(|| non_empty_str(record.get("description")))
            .or_else(|| info.and_then(|i| non_empty_str(i.get("subagentType"))))
            .or_else(|| non_empty_str(record.get("subagentType")))
            .or_else(|| info.and_then(|i| non_empty_str(i.get("name"))))
            .or_else(|| non_empty_str(record.get("name")))
            .unwrap_or(subagent_id);
        let description = truncate_str(raw_desc, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS);
        let tool_use_id = info
            .and_then(|i| {
                non_empty_str(i.get("parentToolCallId")).or_else(|| non_empty_str(i.get("toolCallId")))
            })
            .or_else(|| {
                non_empty_str(record.get("parentToolCallId"))
                    .or_else(|| non_empty_str(record.get("toolCallId")))
            })
            .map(str::to_string);
        let started_at_ms = info
            .and_then(|i| i.get("startedAt").and_then(Value::as_i64))
            .or_else(|| record.get("time").and_then(Value::as_i64))
            .unwrap_or_else(|| wall_now.timestamp_millis());

        self.settled_ids.remove(subagent_id);
        self.task_descriptions
            .insert(subagent_id.to_string(), description.clone());
        self.active_tasks.insert(
            subagent_id.to_string(),
            TrackedTask {
                task: BackgroundOutstandingTask {
                    task_id: subagent_id.to_string(),
                    kind: BackgroundTaskKind::Agent,
                    tool_use_id,
                    description: Some(description),
                    started_at_ms,
                },
                last_activity: now,
            },
        );
    }

    fn handle_subagent_finished(
        &mut self,
        record: &Value,
        record_type: &str,
        settled: &mut Vec<BackgroundSettledInfo>,
    ) {
        let Some(subagent_id) = extract_subagent_id(record) else {
            return;
        };
        let info = record.get("info").and_then(Value::as_object);
        let removed = self.active_tasks.remove(subagent_id);
        let status = info
            .and_then(|i| non_empty_str(i.get("status")))
            .or_else(|| non_empty_str(record.get("status")))
            .unwrap_or_else(|| record_type.strip_prefix("subagent.").unwrap_or("completed"))
            .to_string();
        if self.settled_ids.insert(subagent_id.to_string()) {
            let summary = removed
                .as_ref()
                .and_then(|t| t.task.description.clone())
                .or_else(|| self.task_descriptions.get(subagent_id).cloned());
            let tool_use_id = removed.and_then(|t| t.task.tool_use_id).or_else(|| {
                info.and_then(|i| {
                    non_empty_str(i.get("parentToolCallId"))
                        .or_else(|| non_empty_str(i.get("toolCallId")))
                })
                .or_else(|| {
                    non_empty_str(record.get("parentToolCallId"))
                        .or_else(|| non_empty_str(record.get("toolCallId")))
                })
                .map(str::to_string)
            });
            settled.push(BackgroundSettledInfo {
                task_id: subagent_id.to_string(),
                status,
                summary,
                tool_use_id,
                result: None,
                interim: false,
            });
        }
    }

    fn handle_prompt_steered(&mut self, record: &Value, now: Instant) {
        if let Some(ids) = record.get("promptIds").and_then(Value::as_array) {
            for id in ids {
                if let Some(id) = id.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    self.pending_steered.insert(id.to_string(), now);
                }
            }
        }
        if let Some(id) = non_empty_str(record.get("messageId")) {
            self.pending_steered.insert(id.to_string(), now);
        }
    }

    fn handle_turn_prompt(&mut self, record: &Value, now: Instant, events: &mut Vec<AcpEvent>) {
        self.steered_turn_ended_pending = false;
        let origin = record.get("origin");
        if is_user_initiated_origin(origin) {
            self.suppressed_turn_id = None;
            self.pending_steered.clear();
            if let Some(syn) = self.synthetic_steered_turn.take() {
                events.push(autonomous_turn_delta(syn.task_id, false, None, Some("completed")));
            }
            if let Some(open) = self.active_autonomous_turn.take() {
                events.push(autonomous_turn_delta(open.task_id, false, None, Some("completed")));
            }
            return;
        }

        if let Some(prompt_id) = non_empty_str(record.get("promptId")) {
            self.pending_steered.remove(prompt_id);
        }

        let turn_id = parse_turn_id(record).unwrap_or_else(|| format!("seq-{}", self.next_id()));
        if self.suppressed_turn_id.as_deref() == Some(turn_id.as_str()) {
            return;
        }

        let replaced_syn = self.synthetic_steered_turn.take();
        let replaced_open = self.active_autonomous_turn.take();

        let cause = autonomous_turn_cause_description(origin, &self.task_descriptions);
        let task_id = format!("kimi-autonomous-turn-{turn_id}");
        if let Some(ref open) = replaced_open {
            if open.task_id == task_id {
                events.push(autonomous_turn_delta(
                    open.task_id.clone(),
                    false,
                    None,
                    Some("completed"),
                ));
            }
        }
        events.push(autonomous_turn_delta(
            task_id.clone(),
            true,
            Some(cause),
            Some("running"),
        ));
        self.active_autonomous_turn = Some(OpenAutonomousTurn {
            turn_id,
            task_id: task_id.clone(),
            started_at: now,
            last_heartbeat: now,
        });
        if let Some(syn) = replaced_syn {
            events.push(autonomous_turn_delta(syn.task_id, false, None, Some("completed")));
        }
        if let Some(open) = replaced_open {
            if open.task_id != task_id {
                events.push(autonomous_turn_delta(open.task_id, false, None, Some("completed")));
            }
        }
    }

    fn handle_turn_ended(&mut self, record: &Value, now: Instant, events: &mut Vec<AcpEvent>) {
        self.pending_steered
            .retain(|_, seen_at| now.saturating_duration_since(*seen_at) < STEERED_FOLLOWUP_GRACE);

        let ended_turn_id = parse_turn_id(record);
        let mut closed_autonomous = false;
        if let Some(open) = &self.active_autonomous_turn {
            let matches = ended_turn_id
                .as_deref()
                .is_none_or(|id| id == open.turn_id.as_str());
            if matches {
                closed_autonomous = true;
                if !self.pending_steered.is_empty() && self.synthetic_steered_turn.is_none() {
                    let seq = self.next_id();
                    let syn_id = format!("kimi-autonomous-turn-steered-{seq}");
                    events.push(autonomous_turn_delta(
                        syn_id.clone(),
                        true,
                        Some("Background task notification".to_string()),
                        Some("running"),
                    ));
                    self.synthetic_steered_turn = Some(SyntheticSteeredTurn {
                        task_id: syn_id,
                        opened_at: now,
                    });
                }
                let open = self.active_autonomous_turn.take().unwrap();
                events.push(autonomous_turn_delta(open.task_id, false, None, Some("completed")));
            }
        }
        if let Some(ref ended_id) = ended_turn_id {
            if self.suppressed_turn_id.as_deref() == Some(ended_id.as_str()) {
                self.suppressed_turn_id = None;
            }
        }

        if !closed_autonomous
            && !self.pending_steered.is_empty()
            && self.active_autonomous_turn.is_none()
            && self.synthetic_steered_turn.is_none()
        {
            self.steered_turn_ended_pending = true;
        }
    }

    fn apply_post_batch_and_maintenance(
        &mut self,
        now: Instant,
        events: &mut Vec<AcpEvent>,
        settled: &mut Vec<BackgroundSettledInfo>,
    ) {
        self.pending_steered
            .retain(|_, seen_at| now.saturating_duration_since(*seen_at) < STEERED_FOLLOWUP_GRACE);

        if std::mem::take(&mut self.steered_turn_ended_pending)
            && !self.pending_steered.is_empty()
            && self.active_autonomous_turn.is_none()
            && self.synthetic_steered_turn.is_none()
        {
            let seq = self.next_id();
            let task_id = format!("kimi-autonomous-turn-steered-{seq}");
            events.push(autonomous_turn_delta(
                task_id.clone(),
                true,
                Some("Background task notification".to_string()),
                Some("running"),
            ));
            self.synthetic_steered_turn = Some(SyntheticSteeredTurn {
                task_id,
                opened_at: now,
            });
        }

        if let Some(syn) = &self.synthetic_steered_turn {
            if now.saturating_duration_since(syn.opened_at) >= STEERED_FOLLOWUP_GRACE {
                let syn = self.synthetic_steered_turn.take().unwrap();
                events.push(autonomous_turn_delta(syn.task_id, false, None, Some("completed")));
            }
        }

        let lease = background_keepalive_max_age()
            .to_std()
            .unwrap_or(Duration::ZERO);
        let heartbeat = (lease / 2).min(MAX_HEARTBEAT_INTERVAL);

        if let Some(open) = self.active_autonomous_turn.as_mut() {
            if lease.is_zero() || now.saturating_duration_since(open.started_at) >= lease {
                let open = self.active_autonomous_turn.take().unwrap();
                events.push(autonomous_turn_delta(open.task_id, false, None, Some("completed")));
            } else if now.saturating_duration_since(open.last_heartbeat) >= heartbeat {
                open.last_heartbeat = now;
                events.push(autonomous_turn_delta(
                    open.task_id.clone(),
                    false,
                    None,
                    Some("running"),
                ));
            }
        }

        if lease.is_zero() {
            self.active_tasks.clear();
        } else {
            self.active_tasks
                .retain(|_, entry| now.saturating_duration_since(entry.last_activity) < lease);
        }

        let tasks: Vec<BackgroundOutstandingTask> = self
            .active_tasks
            .values()
            .map(|entry| entry.task.clone())
            .collect();

        let emit_bg = self.last_tasks != tasks
            || !settled.is_empty()
            || (!tasks.is_empty()
                && !lease.is_zero()
                && now.saturating_duration_since(self.last_bg_emit) >= heartbeat);

        if emit_bg {
            self.last_bg_emit = now;
            self.last_tasks.clone_from(&tasks);
            events.push(AcpEvent::BackgroundActivity {
                session_id: self.session_id.clone(),
                turns: Vec::new(),
                outstanding: tasks.len() as u32,
                outstanding_tasks: tasks,
                settled: std::mem::take(settled),
                watermark: 0,
            });
        }
    }
}

fn autonomous_turn_delta(
    task_id: String,
    spawned: bool,
    description: Option<String>,
    state: Option<&str>,
) -> AcpEvent {
    AcpEvent::AsyncTask {
        delta: AsyncTaskDelta {
            task_id,
            spawned,
            name: spawned.then(|| AUTONOMOUS_TURN_NAME.to_string()),
            task_type: spawned.then(|| AUTONOMOUS_TURN_TASK_TYPE.to_string()),
            description,
            show_in_transcript: spawned.then_some(false),
            can_stop: spawned.then_some(false),
            state: state.map(str::to_string),
            summary: None,
            last_tool_name: None,
            usage: None,
            output_file_path: None,
            tool_call_id: None,
            phase: None,
            current_agent: None,
        },
    }
}

fn is_user_initiated_origin(origin: Option<&Value>) -> bool {
    let field = |key: &str| {
        origin
            .and_then(|o| o.get(key))
            .and_then(Value::as_str)
    };
    match field("kind") {
        None | Some("user") => true,
        Some("skill_activation") | Some("plugin_command") => {
            field("trigger") == Some("user-slash")
        }
        Some("system_trigger") => field("name") == Some("subagent"),
        _ => false,
    }
}

fn autonomous_turn_cause_description(
    origin: Option<&Value>,
    task_descriptions: &HashMap<String, String>,
) -> String {
    let Some(origin) = origin else {
        return "Kimi Code started a turn without a prompt.".to_string();
    };
    let kind = non_empty_str(origin.get("kind")).unwrap_or("");
    match kind {
        "task" => non_empty_str(origin.get("taskId"))
            .and_then(|id| task_descriptions.get(id).cloned().or_else(|| Some(id.to_string())))
            .unwrap_or_else(|| "Background task notification".to_string()),
        "cron" | "cron_job" => "A scheduled task fired.".to_string(),
        _ => non_empty_str(origin.get("name"))
            .or((!kind.is_empty()).then_some(kind))
            .unwrap_or("Kimi Code started a turn without a prompt.")
            .to_string(),
    }
}

fn extract_subagent_id(record: &Value) -> Option<&str> {
    let info = record.get("info").and_then(Value::as_object);
    let candidate = info
        .and_then(|i| {
            non_empty_str(i.get("agentId"))
                .or_else(|| non_empty_str(i.get("subagentId")))
                .or_else(|| non_empty_str(i.get("taskId")))
        })
        .or_else(|| {
            non_empty_str(record.get("subagentId"))
                .or_else(|| non_empty_str(record.get("childAgentId")))
                .or_else(|| non_empty_str(record.get("taskId")))
        })?;
    if candidate == "main" {
        return None;
    }
    Some(candidate)
}

fn parse_turn_id(record: &Value) -> Option<String> {
    let val = record.get("turnId")?;
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    if let Some(n) = val.as_u64() {
        return Some(n.to_string());
    }
    val.as_i64().map(|n| n.to_string())
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_terminal_kimi_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "completed" | "failed" | "killed" | "timed_out" | "cancelled" | "canceled" | "stopped"
    )
}

fn read_file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

fn locate_wire_path(home_dir: &Path, session_id: &str) -> Option<PathBuf> {
    let index_path = home_dir.join("session_index.jsonl");
    if let Ok(contents) = fs::read_to_string(&index_path) {
        for line in contents.lines().rev() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if value.get("sessionId").and_then(Value::as_str) == Some(session_id) {
                if let Some(dir) = non_empty_str(value.get("sessionDir")) {
                    let dir_path = Path::new(dir);
                    let resolved = if dir_path.is_absolute() {
                        dir_path.to_path_buf()
                    } else {
                        home_dir.join(dir_path)
                    };
                    let wire = resolved.join("agents").join("main").join("wire.jsonl");
                    if wire.is_file() {
                        return Some(wire);
                    }
                }
            }
        }
    }

    let sessions_dir = home_dir.join("sessions");
    let entries = fs::read_dir(&sessions_dir).ok()?;
    for entry in entries.flatten() {
        let bucket = entry.path();
        if !bucket.is_dir() {
            continue;
        }
        let wire = bucket
            .join(session_id)
            .join("agents")
            .join("main")
            .join("wire.jsonl");
        if wire.is_file() {
            return Some(wire);
        }
    }
    None
}

/// Connection-scoped tailer for a Kimi Code session's `agents/main/wire.jsonl`.
pub struct Watch {
    reader: Arc<Mutex<Reader>>,
}

impl Watch {
    pub async fn start(home_dir: PathBuf, session_id: String) -> Option<Self> {
        if !crate::parsers::is_safe_subagent_id(&session_id) || session_id == "." {
            return None;
        }
        let reader = tokio::task::spawn_blocking(move || Reader::new(home_dir, session_id))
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
    ) -> bool {
        let reader = Arc::clone(&self.reader);
        let Ok(events) = tokio::task::spawn_blocking(move || {
            let mut reader = reader.lock().expect("kimi background wire reader");
            reader.refresh()
        })
        .await
        else {
            return false;
        };
        for event in events {
            emit_with_state(state, emitter, event).await;
        }
        true
    }

    pub async fn before_turn_complete(
        &self,
        state: &Arc<RwLock<SessionState>>,
        emitter: &EventEmitter,
    ) {
        let _ = self.refresh(state, emitter).await;
    }

    pub async fn suppress_current_turn(
        &self,
        state: &Arc<RwLock<SessionState>>,
        emitter: &EventEmitter,
    ) {
        let reader = Arc::clone(&self.reader);
        let Ok(events) = tokio::task::spawn_blocking(move || {
            let mut reader = reader.lock().expect("kimi background wire reader");
            reader.suppress_current_turn()
        })
        .await
        else {
            return;
        };
        for event in events {
            emit_with_state(state, emitter, event).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn append_lines(path: &Path, records: &[Value]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for rec in records {
            writeln!(f, "{}", rec).unwrap();
        }
    }

    fn setup_session(home: &Path, session_id: &str) -> PathBuf {
        let session_dir = home.join("sessions").join("wd_demo").join(session_id);
        let wire = session_dir.join("agents").join("main").join("wire.jsonl");
        fs::create_dir_all(wire.parent().unwrap()).unwrap();
        let index = home.join("session_index.jsonl");
        append_lines(
            &index,
            &[json!({
                "sessionId": session_id,
                "sessionDir": session_dir.to_string_lossy(),
                "workDir": "/tmp/demo"
            })],
        );
        wire
    }

    #[test]
    fn task_started_and_terminated_emit_background_activity_once() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_task_test";
        let wire = setup_session(dir.path(), sid);

        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        append_lines(
            &wire,
            &[json!({
                "type": "task.started",
                "agentId": "main",
                "info": {
                    "taskId": "bash-1",
                    "description": "run dev server",
                    "status": "running",
                    "kind": "process",
                    "startedAt": 1796708985411i64,
                    "parentToolCallId": "Bash_1"
                },
                "time": 1796708985416i64
            })],
        );
        let events = reader.refresh_at(t0, w0);
        assert_eq!(events.len(), 1);
        match &events[0] {
            AcpEvent::BackgroundActivity {
                outstanding,
                outstanding_tasks,
                settled,
                ..
            } => {
                assert_eq!(*outstanding, 1);
                assert_eq!(outstanding_tasks.len(), 1);
                assert_eq!(outstanding_tasks[0].task_id, "bash-1");
                assert_eq!(outstanding_tasks[0].kind, BackgroundTaskKind::Shell);
                assert_eq!(
                    outstanding_tasks[0].description.as_deref(),
                    Some("run dev server")
                );
                assert_eq!(outstanding_tasks[0].tool_use_id.as_deref(), Some("Bash_1"));
                assert!(settled.is_empty());
            }
            other => panic!("expected BackgroundActivity, got {other:?}"),
        }

        append_lines(
            &wire,
            &[json!({
                "type": "task.terminated",
                "agentId": "main",
                "info": {
                    "taskId": "bash-1",
                    "status": "killed"
                },
                "time": 1796709012724i64
            })],
        );
        let events = reader.refresh_at(t0 + Duration::from_secs(1), w0);
        assert_eq!(events.len(), 1);
        match &events[0] {
            AcpEvent::BackgroundActivity {
                outstanding,
                outstanding_tasks,
                settled,
                ..
            } => {
                assert_eq!(*outstanding, 0);
                assert!(outstanding_tasks.is_empty());
                assert_eq!(settled.len(), 1);
                assert_eq!(settled[0].task_id, "bash-1");
                assert_eq!(settled[0].status, "killed");
                assert_eq!(settled[0].summary.as_deref(), Some("run dev server"));
                assert_eq!(settled[0].tool_use_id.as_deref(), Some("Bash_1"));
            }
            other => panic!("expected BackgroundActivity, got {other:?}"),
        }

        // Duplicate finish record must not re-emit settled.
        append_lines(
            &wire,
            &[json!({
                "type": "task.terminated",
                "info": { "taskId": "bash-1", "status": "killed" }
            })],
        );
        assert!(reader.refresh_at(t0 + Duration::from_secs(2), w0).is_empty());
    }

    #[test]
    fn subagent_events_ignore_main_agent_id_and_track_child_agent() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_subagent_test";
        let wire = setup_session(dir.path(), sid);
        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        append_lines(
            &wire,
            &[
                // Must be ignored because only top-level agentId="main" exists.
                json!({
                    "type": "subagent.spawned",
                    "agentId": "main",
                    "info": { "description": "bad main" }
                }),
                json!({
                    "type": "subagent.spawned",
                    "agentId": "main",
                    "info": {
                        "agentId": "agent-0",
                        "description": "explore repo",
                        "detached": true,
                        "parentToolCallId": "Agent_1"
                    },
                    "time": 1796708985000i64
                }),
            ],
        );
        let events = reader.refresh_at(t0, w0);
        assert_eq!(events.len(), 1);
        match &events[0] {
            AcpEvent::BackgroundActivity {
                outstanding,
                outstanding_tasks,
                ..
            } => {
                assert_eq!(*outstanding, 1);
                assert_eq!(outstanding_tasks[0].task_id, "agent-0");
                assert_eq!(outstanding_tasks[0].kind, BackgroundTaskKind::Agent);
            }
            other => panic!("expected BackgroundActivity, got {other:?}"),
        }

        append_lines(
            &wire,
            &[json!({
                "type": "subagent.completed",
                "agentId": "main",
                "info": { "agentId": "agent-0", "status": "completed" }
            })],
        );
        let events = reader.refresh_at(t0 + Duration::from_secs(1), w0);
        assert_eq!(events.len(), 1);
        match &events[0] {
            AcpEvent::BackgroundActivity {
                outstanding,
                settled,
                ..
            } => {
                assert_eq!(*outstanding, 0);
                assert_eq!(settled.len(), 1);
                assert_eq!(settled[0].task_id, "agent-0");
                assert_eq!(settled[0].status, "completed");
            }
            other => panic!("expected BackgroundActivity, got {other:?}"),
        }
    }

    #[test]
    fn steered_turn_ended_bridges_until_autonomous_turn_prompt_and_cron_cause() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_steered_test";
        let wire = setup_session(dir.path(), sid);
        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        append_lines(
            &wire,
            &[
                json!({
                    "type": "turn.prompt",
                    "agentId": "main",
                    "origin": { "kind": "user" },
                    "promptId": "msg_1",
                    "turnId": 1
                }),
                json!({
                    "type": "task.started",
                    "info": { "taskId": "bash-63", "description": "preview app", "status": "running", "kind": "process" }
                }),
                json!({
                    "type": "task.terminated",
                    "info": { "taskId": "bash-63", "status": "killed" }
                }),
                json!({
                    "type": "prompt.steered",
                    "activePromptId": "msg_1",
                    "promptIds": ["task:bash-63:killed"],
                    "messageId": "task:bash-63:killed"
                }),
                json!({
                    "type": "turn.ended",
                    "turnId": 1,
                    "reason": "completed"
                }),
            ],
        );

        let events = reader.refresh_at(t0, w0);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.spawned
                    && delta.task_id == "kimi-autonomous-turn-steered-1"
                    && delta.task_type.as_deref() == Some(AUTONOMOUS_TURN_TASK_TYPE)
                    && delta.state.as_deref() == Some("running")
        ));

        // Autonomous turn opens on disk in the next poll.
        append_lines(
            &wire,
            &[json!({
                "type": "turn.prompt",
                "origin": { "kind": "task", "taskId": "bash-63", "status": "killed" },
                "promptId": "task:bash-63:killed",
                "turnId": 2
            })],
        );
        let events = reader.refresh_at(t0 + Duration::from_millis(50), w0);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-steered-1"
                    && delta.state.as_deref() == Some("completed")
        ));
        assert!(matches!(
            &events[1],
            AcpEvent::AsyncTask { delta }
                if delta.spawned
                    && delta.task_id == "kimi-autonomous-turn-2"
                    && delta.description.as_deref() == Some("preview app")
                    && delta.state.as_deref() == Some("running")
        ));

        // Autonomous turn finishes.
        append_lines(
            &wire,
            &[json!({ "type": "turn.ended", "turnId": 2, "reason": "completed" })],
        );
        let events = reader.refresh_at(t0 + Duration::from_secs(1), w0);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-2"
                    && delta.state.as_deref() == Some("completed")
        ));

        // Cron job autonomous turn maps to the shared scheduled task wording.
        append_lines(
            &wire,
            &[json!({
                "type": "turn.prompt",
                "origin": { "kind": "cron_job", "jobId": "j1" },
                "turnId": 3
            })],
        );
        let events = reader.refresh_at(t0 + Duration::from_secs(2), w0);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-3"
                    && delta.description.as_deref() == Some("A scheduled task fired.")
        ));
    }

    #[test]
    fn synthetic_steered_grace_expires_if_no_followup_turn_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_grace_expiry";
        let wire = setup_session(dir.path(), sid);
        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        append_lines(
            &wire,
            &[
                json!({
                    "type": "prompt.steered",
                    "promptIds": ["task:bash-1:completed"],
                    "messageId": "task:bash-1:completed"
                }),
                json!({ "type": "turn.ended", "turnId": 1 }),
            ],
        );
        let events = reader.refresh_at(t0, w0);
        assert_eq!(events.len(), 1);

        assert!(reader
            .refresh_at(t0 + STEERED_FOLLOWUP_GRACE - Duration::from_millis(100), w0)
            .is_empty());

        let events = reader.refresh_at(t0 + STEERED_FOLLOWUP_GRACE, w0);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-steered-1"
                    && delta.state.as_deref() == Some("completed")
        ));
    }

    #[test]
    fn existing_wire_starts_at_eof_and_partial_lines_wait_for_newline() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_eof_partial";
        let wire = setup_session(dir.path(), sid);
        append_lines(
            &wire,
            &[json!({
                "type": "task.started",
                "info": { "taskId": "stale-from-dead-proc", "status": "running", "kind": "process" }
            })],
        );

        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();
        assert!(reader.refresh_at(t0, w0).is_empty());

        // Write a partial JSON line without trailing newline.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&wire).unwrap();
            write!(
                f,
                "{}",
                r#"{"type":"task.started","info":{"taskId":"live-1","status":"running","#
            )
            .unwrap();
        }
        assert!(reader.refresh_at(t0 + Duration::from_secs(1), w0).is_empty());

        // Complete the line with trailing newline.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&wire).unwrap();
            writeln!(f, "{}", r#""kind":"process"}}"#).unwrap();
        }
        let events = reader.refresh_at(t0 + Duration::from_secs(2), w0);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AcpEvent::BackgroundActivity { outstanding: 1, outstanding_tasks, .. }
                if outstanding_tasks[0].task_id == "live-1"
        ));
    }

    #[test]
    fn suppress_current_turn_stops_open_turn_and_blocks_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_suppress";
        let wire = setup_session(dir.path(), sid);
        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        append_lines(
            &wire,
            &[json!({
                "type": "turn.prompt",
                "origin": { "kind": "task", "taskId": "bash-9" },
                "turnId": 5
            })],
        );
        let events = reader.refresh_at(t0, w0);
        assert_eq!(events.len(), 1);

        let stopped = reader.suppress_current_turn();
        assert_eq!(stopped.len(), 1);
        assert!(matches!(
            &stopped[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-5"
                    && delta.state.as_deref() == Some("stopped")
        ));
    }

    #[test]
    fn silent_task_emits_heartbeat_and_expires_after_keepalive() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_keepalive";
        let wire = setup_session(dir.path(), sid);
        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        append_lines(
            &wire,
            &[json!({
                "type": "task.started",
                "info": { "taskId": "bash-long", "status": "running", "kind": "process" }
            })],
        );
        let events = reader.refresh_at(t0, w0);
        assert_eq!(events.len(), 1);

        let max_age = background_keepalive_max_age().to_std().unwrap();
        let heartbeat = (max_age / 2).min(MAX_HEARTBEAT_INTERVAL);
        assert!(reader
            .refresh_at(t0 + heartbeat - Duration::from_secs(1), w0)
            .is_empty());

        let hb_events = reader.refresh_at(t0 + heartbeat, w0);
        assert_eq!(hb_events.len(), 1);
        assert!(matches!(
            &hb_events[0],
            AcpEvent::BackgroundActivity { outstanding: 1, settled, .. } if settled.is_empty()
        ));

        let expired = reader.refresh_at(t0 + max_age + Duration::from_secs(1), w0);
        assert_eq!(expired.len(), 1);
        assert!(matches!(
            &expired[0],
            AcpEvent::BackgroundActivity { outstanding: 0, outstanding_tasks, .. }
                if outstanding_tasks.is_empty()
        ));
    }

    #[test]
    fn steered_handoff_opens_successor_before_closing_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "session_handoff_order";
        let wire = setup_session(dir.path(), sid);
        let mut reader = Reader::new(dir.path().to_path_buf(), sid.to_string());
        let t0 = Instant::now();
        let w0 = Utc::now();

        // Foreground user turn gets steered, then ends: opens synthetic steered bridge.
        append_lines(
            &wire,
            &[
                json!({ "type": "prompt.steered", "promptIds": ["task:sh-1:completed"], "messageId": "m1" }),
                json!({ "type": "turn.ended", "turnId": 1 }),
            ],
        );
        let events = reader.refresh_at(t0, w0);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-steered-1"
                    && delta.spawned
                    && delta.state.as_deref() == Some("running")
        ));

        // Autonomous turn.prompt replaces the synthetic bridge: successor MUST emit `running` BEFORE bridge emits `completed`.
        append_lines(
            &wire,
            &[json!({
                "type": "turn.prompt",
                "origin": { "kind": "task", "taskId": "sh-1" },
                "turnId": 2
            })],
        );
        let events = reader.refresh_at(t0 + Duration::from_millis(50), w0);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-2"
                    && delta.spawned
                    && delta.state.as_deref() == Some("running")
        ));
        assert!(matches!(
            &events[1],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-steered-1"
                    && !delta.spawned
                    && delta.state.as_deref() == Some("completed")
        ));

        // Autonomous turn 2 itself gets steered and ends in the same batch: synthetic successor MUST emit `running` BEFORE turn 2 emits `completed`.
        append_lines(
            &wire,
            &[
                json!({ "type": "prompt.steered", "promptIds": ["task:sh-2:completed"], "messageId": "m2" }),
                json!({ "type": "turn.ended", "turnId": 2 }),
            ],
        );
        let t1 = t0 + Duration::from_millis(100);
        let events = reader.refresh_at(t1, w0);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-steered-2"
                    && delta.spawned
                    && delta.state.as_deref() == Some("running")
        ));
        assert!(matches!(
            &events[1],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-2"
                    && !delta.spawned
                    && delta.state.as_deref() == Some("completed")
        ));

        // Follow-up turn 3 opens BEFORE synthetic bridge 2 closes.
        append_lines(
            &wire,
            &[json!({
                "type": "turn.prompt",
                "origin": { "kind": "task", "taskId": "sh-2" },
                "turnId": 3
            })],
        );
        let events = reader.refresh_at(t1 + Duration::from_millis(20), w0);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-3"
                    && delta.spawned
                    && delta.state.as_deref() == Some("running")
        ));
        assert!(matches!(
            &events[1],
            AcpEvent::AsyncTask { delta }
                if delta.task_id == "kimi-autonomous-turn-steered-2"
                    && !delta.spawned
                    && delta.state.as_deref() == Some("completed")
        ));
    }
}
