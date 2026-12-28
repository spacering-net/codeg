//! zcode driver: `background`. Work that goes on after the call that started
//! it: commands, sub-agents and workflows.
//!
//! [`State::background`] lists what a conversation has: each as it starts, while
//! it runs, and after its end until the agent was told of it. Then it is gone
//! from there, and so is what ran when a process goes away. Each is a
//! `background_task` item whose `task_id` is its [`work_id`]. A sub-agent's
//! conversation has a list of its own.
//!
//! When such work ends, or is cancelled, ZCode tells its agent in a turn of its
//! own ([`TurnOrigin::BackgroundResult`]), at once when none runs. It isn't told
//! of what ends with its session.
//!
//! [`State::background`]: super::types::State::background
//! [`work_id`]: super::types::BackgroundWork::work_id
//! [`TurnOrigin::BackgroundResult`]: super::types::TurnOrigin::BackgroundResult

use codeg_protocol::agent::{AgentEvent, TurnId};

use super::types::{Command, State, WorkStatus};

/// What of the background work was told.
#[derive(Debug, Default)]
pub struct Background {}

impl Background {
    /// A conversation's state was `before` and is `now`, in the turn `turn_id`:
    /// the items of the work that is new, has changed, or is over.
    pub fn told(
        &mut self,
        _before: &State,
        _now: &State,
        _turn_id: Option<&TurnId>,
    ) -> Vec<AgentEvent> {
        Vec::new()
    }
}

/// The commands that end what runs in the background of the conversation `state`
/// is of, all of it or only `task_id`, which may also be a sub-agent that a turn
/// waits for. They go to that conversation.
///
/// A sub-agent is stopped in the run it is at: when it is at another one by the
/// time ZCode reads that, nothing is stopped.
pub fn stop(state: &State, task_id: Option<&str>) -> Vec<Command> {
    let stop_agent = |id: &str| {
        let mut running = state.subagents.running.iter();
        let control = running.find_map(|agent| {
            let control = agent.stop_control.as_ref();
            control.filter(|control| control.task_id == id)
        })?;
        Some(Command::StopSubagent {
            task_id: control.task_id.clone(),
            execution_id: control.execution_id.clone(),
        })
    };
    if let Some(command) = task_id.and_then(stop_agent) {
        return vec![command];
    }
    state
        .background
        .iter()
        .filter(|work| work.status == WorkStatus::Running && work.cancellable)
        .filter(|work| task_id.is_none_or(|wanted| work.work_id == wanted))
        .map(|work| {
            let cancel = || Command::CancelBackgroundWork {
                work_id: work.work_id.clone(),
            };
            stop_agent(&work.work_id).unwrap_or_else(cancel)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::drivers::zcode::rows::Rows;
    use crate::drivers::zcode::scripted::Recording;

    #[test]
    fn a_sub_agent_is_stopped_in_the_run_it_is_at() {
        let stop_of = |task_id: &str, execution_id: &str| Command::StopSubagent {
            task_id: task_id.to_owned(),
            execution_id: execution_id.to_owned(),
        };
        // A turn waits for the first one; the second one runs in the background.
        let first = "agent_bb090ada-9aca-41f1-93ec-f92e6b3a1340";
        let first_run = stop_of(first, "8eea43b5-797c-425f-9e26-091d6146fdca");
        let second = "agent_9f1ad020-6e63-414f-8b6e-aaf2168d3982";
        let second_run = stop_of(second, "999a9b34-0b4d-40c8-a263-df58ba5d649c");
        let frames = Recording::load("subagent/wire.ndjson").frames();
        let mut rows = Rows::of_conversation(frames[0].session.as_str());
        let (mut all, mut named) = (Vec::new(), Vec::new());
        for frame in frames {
            rows.apply(frame);
            all.extend(stop(rows.state(), None));
            named.extend(stop(rows.state(), Some(first)));
        }
        all.dedup();
        named.dedup();
        assert_eq!(all, [second_run]);
        assert_eq!(named, [first_run]);
    }

    #[test]
    fn only_what_runs_is_stopped() {
        let work = |id: &str, status: &str| {
            json!({
                "workId": id, "kind": "bash", "title": "sleep", "status": status,
                "startedAt": 1, "cancellable": status == "running",
            })
        };
        let works = json!([
            work("exec_1", "running"),
            work("exec_2", "resultPending"),
            work("exec_3", "running"),
        ]);
        let state = State {
            background: serde_json::from_value(works).unwrap(),
            ..State::default()
        };
        let cancel = |id: &str| Command::CancelBackgroundWork {
            work_id: id.to_owned(),
        };
        assert_eq!(stop(&state, None), [cancel("exec_1"), cancel("exec_3")]);
        assert_eq!(stop(&state, Some("exec_3")), [cancel("exec_3")]);
        assert!(stop(&state, Some("exec_2")).is_empty());
    }
}
