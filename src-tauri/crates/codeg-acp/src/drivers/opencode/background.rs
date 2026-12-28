//! opencode driver: `background`. Work that goes on after the call that
//! started it: commands, sub-agents, images, videos, Code Mode runs.
//!
//! `experimental.job.updated` tells of each as it starts, goes to the
//! background and ends; after a break the list of jobs does
//! ([`Standing::jobs`]). One that isn't in that list has ended, and its agent
//! knows; when the list couldn't be read, every job stays as it was. Each is a
//! `background_task` item whose `task_id` is the job's id, so stopping one is
//! [`cancel_job`] with it. A command's shell says which file its output goes
//! to.
//!
//! A sub-agent always works in the background: its call returns at once, and the
//! turn that started it may end long before it does.
//!
//! When a job ends, OpenCode tells its agent: the note is in the inbox, and
//! starts an execution when the session is idle. A job the user stopped is
//! cancelled quietly, so there is no note.
//!
//! [`Standing::jobs`]: super::events::Standing::jobs
//! [`cancel_job`]: super::client::OpenCodeApi::cancel_job

use codeg_protocol::agent::{AgentEvent, TurnId};

use super::types::{JobInfo, JobStatus, ShellInfo};

/// The jobs of a session and its sub-agents.
#[derive(Debug, Default)]
pub struct Background {
    jobs: Vec<JobInfo>,
}

impl Background {
    /// A job as it is now, told in the turn `turn_id`.
    pub fn job(&mut self, job: &JobInfo, _turn_id: Option<&TurnId>) -> Vec<AgentEvent> {
        match self.jobs.iter_mut().find(|known| known.id == job.id) {
            Some(known) => *known = job.clone(),
            None => self.jobs.push(job.clone()),
        }
        Vec::new()
    }

    /// A shell started, or changed: what is known of a command's output file.
    pub fn shell(&mut self, _shell: &ShellInfo) -> Vec<AgentEvent> {
        Vec::new()
    }

    /// Whether the job `id` runs.
    pub fn is_running(&self, id: &str) -> bool {
        self.running().any(|job| job.id == id)
    }

    /// The jobs that run, the oldest first.
    pub fn running(&self) -> impl Iterator<Item = &JobInfo> {
        self.jobs
            .iter()
            .filter(|job| job.status == JobStatus::Running)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_job_runs_until_it_is_told_to_have_ended() {
        let job = |status: &str| -> JobInfo {
            serde_json::from_value(json!({
                "kind": "shell", "id": "sh_1", "sessionID": "ses_a", "status": status,
                "time": { "started": 0 }, "shellID": "sh_1", "command": "sleep 60",
            }))
            .unwrap()
        };
        let mut background = Background::default();
        background.job(&job("running"), None);
        assert!(background.is_running("sh_1"));
        assert!(!background.is_running("sh_2"));
        background.job(&job("completed"), None);
        assert_eq!(background.running().count(), 0);
    }
}
