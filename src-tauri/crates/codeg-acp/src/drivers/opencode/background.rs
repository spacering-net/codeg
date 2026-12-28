//! opencode driver: `background`. Work that goes on after the call that
//! started it: commands, sub-agents, images, videos, Code Mode runs.
//!
//! `experimental.job.updated` tells of each as it goes to the background and
//! ends; after a break the list of jobs does ([`Standing::jobs`]). One that
//! isn't in that list has ended, and its agent knows; when the list couldn't be
//! read, every job stays as it was. A command that ran in the foreground is told
//! of once, as one that ended: that is no background work. Each is a
//! `background_task` item whose `task_id` is the job's id, so stopping one is
//! [`cancel_job`] with it. A command's shell says which file its output goes
//! to.
//!
//! A sub-agent always works in the background: its call returns at once, and the
//! turn that started it may end long before it does. One that works again is a
//! job under the same id, told apart by when it started: another item.
//!
//! When a job ends, OpenCode tells its agent: the note is in the inbox, and
//! starts an execution when the session is idle. A job the user stopped is
//! cancelled quietly, so there is no note.
//!
//! [`Standing::jobs`]: super::events::Standing::jobs
//! [`cancel_job`]: super::client::OpenCodeApi::cancel_job

use std::collections::HashMap;

use codeg_protocol::agent::{
    AgentEvent, BackgroundTaskKind, Item, ItemBody, ItemId, ItemStatus, TurnId,
};

use super::types::{JobInfo, JobKind, JobStatus, Millis, ShellInfo};

/// Where in the conversation a job belongs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobCx {
    /// The id its item has.
    pub item_id: ItemId,
    pub turn_id: Option<TurnId>,
    /// The item of the call that started it, once that is known.
    pub tool_call: Option<ItemId>,
}

/// Whether `one` and `other` tell of the same run of the same job.
pub fn is_same_run(one: &JobInfo, other: &JobInfo) -> bool {
    one.id == other.id && one.time.started == other.time.started
}

/// The jobs of a session and its sub-agents.
#[derive(Debug, Default)]
pub struct Background {
    jobs: Vec<Job>,
    /// When the last run of each job started, whether it runs or has ended.
    started: HashMap<String, Millis>,
    /// Where the commands that run write their output, by shell.
    files: HashMap<String, String>,
}

/// One that runs.
#[derive(Debug)]
struct Job {
    info: JobInfo,
    /// Its item, as it was told.
    item: Item,
}

impl Background {
    /// A job as it is now, after the end of the run it takes the place of, when
    /// nobody told of that. Nothing changes for one that has ended and was never
    /// seen running.
    pub fn job(&mut self, job: &JobInfo, cx: JobCx) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        let at = self.jobs.iter().position(|known| known.info.id == job.id);
        let mut known = at.map(|at| self.jobs.remove(at));
        self.started.insert(job.id.clone(), job.time.started);
        if let Some(before) = known.take_if(|known| !is_same_run(&known.info, job)) {
            let cx = JobCx {
                item_id: before.item.id.clone(),
                turn_id: None,
                tool_call: None,
            };
            let over = JobInfo {
                status: JobStatus::Completed,
                ..before.info
            };
            let item = self.item(&over, cx, Some(&before.item));
            events.push(AgentEvent::ItemUpsert { item });
        }
        let runs = job.status == JobStatus::Running;
        if known.is_none() && !runs {
            return events;
        }
        let known = known.map(|known| known.item);
        let item = self.item(job, cx, known.as_ref());
        if runs {
            let job = Job {
                info: job.clone(),
                item: item.clone(),
            };
            self.jobs.insert(at.unwrap_or(self.jobs.len()), job);
        }
        if known.as_ref() != Some(&item) {
            events.push(AgentEvent::ItemUpsert { item });
        }
        events
    }

    /// A shell started: which file its output goes to.
    pub fn shell(&mut self, shell: &ShellInfo) {
        if !shell.file.is_empty() {
            self.files.insert(shell.id.clone(), shell.file.clone());
        }
    }

    /// A shell is done.
    pub fn shell_exited(&mut self, shell: &str) {
        self.files.remove(shell);
    }

    /// Whether the job `id` runs.
    pub fn is_running(&self, id: &str) -> bool {
        self.running().any(|job| job.id == id)
    }

    /// When the last run of the job `id` started, which may have ended.
    pub fn started(&self, id: &str) -> Option<Millis> {
        self.started.get(id).copied()
    }

    /// The jobs that run, the oldest first.
    pub fn running(&self) -> impl Iterator<Item = &JobInfo> {
        self.jobs.iter().map(|job| &job.info)
    }

    /// `job` as an item; `known` is the one it had. What was known of its call
    /// and its file stays.
    fn item(&self, job: &JobInfo, cx: JobCx, known: Option<&Item>) -> Item {
        let (turn_id, tool_call) = match known {
            Some(known) if cx.tool_call.is_none() => {
                (known.turn_id.clone(), known.parent_id.clone())
            }
            _ => (cx.turn_id, cx.tool_call),
        };
        let known_file = match known.map(|known| &known.body) {
            Some(ItemBody::BackgroundTask { output_path, .. }) => output_path.clone(),
            _ => None,
        };
        let title = job.title.clone();
        let (kind, name, description, file) = match &job.kind {
            JobKind::Shell { shell_id, command } => (
                BackgroundTaskKind::Shell,
                title.unwrap_or_else(|| command.clone()),
                None,
                self.files.get(shell_id).cloned(),
            ),
            JobKind::Subagent {
                agent, description, ..
            } => (
                BackgroundTaskKind::Agent,
                description.clone(),
                Some(agent.clone()),
                None,
            ),
            JobKind::Image { path, .. } | JobKind::Video { path } => (
                BackgroundTaskKind::Other,
                title.unwrap_or_else(|| path.clone()),
                None,
                Some(path.clone()),
            ),
            JobKind::CodeMode | JobKind::Unknown => (
                BackgroundTaskKind::Other,
                title.unwrap_or_else(|| job.id.clone()),
                None,
                None,
            ),
        };
        let progress = job.progress.clone().unwrap_or_default();
        Item {
            id: cx.item_id,
            turn_id,
            parent_id: tool_call.clone(),
            status: ended_as(job.status).unwrap_or(ItemStatus::InProgress),
            at: job.time.started.at(),
            body: ItemBody::BackgroundTask {
                task_id: job.id.clone(),
                kind,
                name,
                description,
                can_stop: job.status == JobStatus::Running,
                summary: progress.message,
                output_path: file.or(known_file),
                tool_call,
                phase: progress.phase,
                current_agent: None,
                last_tool: None,
            },
        }
    }
}

/// How a job ended; `None` while it runs.
pub fn ended_as(status: JobStatus) -> Option<ItemStatus> {
    match status {
        JobStatus::Running => None,
        JobStatus::Completed | JobStatus::Unknown => Some(ItemStatus::Completed),
        JobStatus::Error => Some(ItemStatus::Failed),
        JobStatus::Cancelled => Some(ItemStatus::Cancelled),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn job(value: Value) -> JobInfo {
        serde_json::from_value(value).unwrap()
    }

    fn command(status: &str) -> JobInfo {
        job(json!({
            "kind": "shell", "id": "sh_1", "sessionID": "ses_a", "status": status,
            "title": "sleep 60", "time": { "started": 5 }, "shellID": "sh_1",
            "command": "sleep 60",
        }))
    }

    fn cx(tool_call: Option<&str>) -> JobCx {
        JobCx {
            item_id: ItemId::new("job"),
            turn_id: Some(TurnId::new(if tool_call.is_some() { "t1" } else { "t2" })),
            tool_call: tool_call.map(ItemId::new),
        }
    }

    fn item(events: Vec<AgentEvent>) -> Item {
        match events.as_slice() {
            [AgentEvent::ItemUpsert { item }] => item.clone(),
            other => panic!("not one item: {other:?}"),
        }
    }

    #[test]
    fn a_job_runs_until_it_is_told_to_have_ended() {
        let mut background = Background::default();
        background.job(&command("running"), cx(None));
        assert!(background.is_running("sh_1"));
        assert!(!background.is_running("sh_2"));
        background.job(&command("completed"), cx(None));
        assert_eq!(background.running().count(), 0);
    }

    #[test]
    fn a_job_first_heard_of_when_it_ended_ran_in_the_foreground() {
        let mut background = Background::default();
        assert!(background.job(&command("completed"), cx(None)).is_empty());
    }

    #[test]
    fn a_job_keeps_its_call_and_its_file_until_its_end() {
        let mut background = Background::default();
        let shell = json!({
            "id": "sh_1", "status": "running", "command": "sleep 60", "file": "/data/sh_1.out",
        });
        background.shell(&serde_json::from_value(shell).unwrap());

        let started = item(background.job(&command("running"), cx(Some("call"))));
        assert_eq!(started.status, ItemStatus::InProgress);
        assert_eq!(started.parent_id, Some(ItemId::new("call")));
        assert_eq!(started.at, command("running").time.started.at());
        assert!(matches!(
            &started.body,
            ItemBody::BackgroundTask {
                task_id, name, can_stop: true, output_path: Some(path), ..
            } if task_id == "sh_1" && name == "sleep 60" && path == "/data/sh_1.out"
        ));
        let again = background.job(&command("running"), cx(Some("call")));
        assert!(again.is_empty(), "nothing is new");

        // Its call may be forgotten by the time it ends, and its shell is.
        background.shell_exited("sh_1");
        let ended = item(background.job(&command("cancelled"), cx(None)));
        assert_eq!(ended.status, ItemStatus::Cancelled);
        assert_eq!((&ended.parent_id, &ended.turn_id), (&started.parent_id, &started.turn_id));
        assert!(matches!(
            &ended.body,
            ItemBody::BackgroundTask { can_stop: false, output_path: Some(path), .. }
                if path == "/data/sh_1.out"
        ));
    }

    #[test]
    fn a_job_that_runs_again_ends_the_run_before() {
        let mut background = Background::default();
        let first = item(background.job(&command("running"), cx(Some("call"))));
        let mut again = command("running");
        again.time.started = Millis(7);
        let place = JobCx {
            item_id: ItemId::new("again"),
            ..cx(None)
        };
        let events = background.job(&again, place);
        let [AgentEvent::ItemUpsert { item: over }, AgentEvent::ItemUpsert { item: runs }] =
            events.as_slice()
        else {
            panic!("not two items: {events:?}");
        };
        assert_eq!((&over.id, over.status), (&first.id, ItemStatus::Completed));
        assert_eq!((&over.parent_id, &over.turn_id), (&first.parent_id, &first.turn_id));
        assert_eq!((runs.id.as_str(), runs.status), ("again", ItemStatus::InProgress));
        assert_eq!(runs.parent_id, None);
        assert_eq!(background.started("sh_1"), Some(Millis(7)));
        assert_eq!(background.running().count(), 1);

        // Which one was the last is known after its end.
        again.status = JobStatus::Cancelled;
        background.job(&again, cx(None));
        assert_eq!(background.running().count(), 0);
        assert_eq!(background.started("sh_1"), Some(Millis(7)));
    }

    #[test]
    fn other_work_says_what_it_is() {
        let mut background = Background::default();
        let agent = job(json!({
            "kind": "subagent", "id": "ses_b", "sessionID": "ses_a", "status": "running",
            "title": "count", "time": { "started": 5 }, "childSessionID": "ses_b",
            "agent": "General", "description": "Count the files",
        }));
        assert!(matches!(
            item(background.job(&agent, cx(None))).body,
            ItemBody::BackgroundTask { kind: BackgroundTaskKind::Agent, name, .. }
                if name == "Count the files"
        ));
        let video = job(json!({
            "kind": "video", "id": "video_1", "sessionID": "ses_a", "status": "running",
            "path": "/out/a.mp4", "time": { "started": 5 },
            "progress": { "progress": 0.5, "phase": "rendering", "message": "Frame 12" },
        }));
        assert!(matches!(
            item(background.job(&video, cx(None))).body,
            ItemBody::BackgroundTask {
                kind: BackgroundTaskKind::Other, output_path: Some(path), summary: Some(summary),
                phase: Some(phase), ..
            } if path == "/out/a.mp4" && summary == "Frame 12" && phase == "rendering"
        ));
        assert_eq!(background.running().count(), 2);
    }
}
