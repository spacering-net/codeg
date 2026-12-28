//! zcode driver: `background`. Work that goes on after the call that started
//! it: commands, sub-agents and workflows.
//!
//! [`State::background`] lists what a conversation has: each as it starts, while
//! it runs, and after its end until the agent was told of it. Then it is gone
//! from there, and so is what ran when a process goes away. Each is a
//! `background_task` item whose `task_id` is its [`work_id`]. A sub-agent's
//! conversation has a list of its own.
//!
//! The list doesn't say which call started the work, nor where its output goes.
//! For a sub-agent its row does; for a command it is in the words its call gives
//! the agent, which other words take the place of when the work has ended.
//!
//! When such work ends, or is cancelled, ZCode tells its agent in a turn of its
//! own ([`TurnOrigin::BackgroundResult`]), at once when none runs. It isn't told
//! of what ends with its session.
//!
//! [`State::background`]: super::types::State::background
//! [`work_id`]: super::types::BackgroundWork::work_id
//! [`TurnOrigin::BackgroundResult`]: super::types::TurnOrigin::BackgroundResult

use std::collections::HashSet;

use codeg_history::item_ids::zcode::{job_item_id, ItemRef};
use codeg_protocol::agent::{BackgroundTaskKind, Item, ItemBody, ItemId, ItemStatus, TurnId};

use super::items::Place;
use super::rows::{has_started, Rows};
use super::types::{
    BackgroundWork, Command, Row, RowBody, State, ToolStatus, WorkKind, WorkStatus,
};

/// The background work that was told of and is still listed.
#[derive(Debug, Default)]
pub struct Background {
    works: Vec<Known>,
}

/// One run of some work: the same may run again, and is listed under its name
/// again then.
#[derive(Debug)]
struct Known {
    /// Whose list it is in.
    session: String,
    work: BackgroundWork,
    /// The call that started it, once that is known.
    call: Option<Starter>,
    /// Its call's, or the one that ran when it was first listed.
    turn_id: Option<TurnId>,
    /// It had ended when the conversation was opened: nobody is told of it.
    is_past: bool,
}

#[derive(Debug)]
struct Starter {
    call_id: String,
    item_id: ItemId,
    /// The file its output goes to.
    output_path: Option<String>,
    /// What kind of sub-agent it is.
    agent: Option<String>,
}

impl Background {
    /// All the work of the conversation of `rows`, as its state lists it now and
    /// as items, what is over since the last time too. What has ended by the time
    /// the conversation `opens` is none of it.
    pub fn told(&mut self, place: &Place<'_>, rows: &Rows, opens: bool) -> Vec<Item> {
        let works = &rows.state().background;
        let mut items = Vec::new();
        self.works.retain_mut(|known| {
            if known.session != place.session || works.iter().any(|work| known.is_run(work)) {
                return true;
            }
            if !known.is_past && known.work.status == WorkStatus::Running {
                known.work.status = known.ended_as(rows);
                items.push(known.item(place));
            }
            false
        });
        let running = rows.running_turn().and_then(|row| place.turn(&row.turn_id));
        for work in works {
            let at = self
                .works
                .iter()
                .position(|known| known.session == place.session && known.is_run(work));
            let known = match at {
                Some(at) => &mut self.works[at],
                None => {
                    let mut known = Known {
                        session: place.session.to_owned(),
                        work: work.clone(),
                        call: None,
                        turn_id: running.clone(),
                        is_past: opens && work.status != WorkStatus::Running,
                    };
                    known.link(place, rows.iter());
                    self.works.push(known);
                    let last = self.works.len() - 1;
                    &mut self.works[last]
                }
            };
            if !known.is_past {
                known.work = work.clone();
                items.push(known.item(place));
            }
        }
        items
    }

    /// The rows `changed` of a conversation may say what started its work: the
    /// items of that whose call wasn't known.
    pub fn linked(&mut self, place: &Place<'_>, changed: &[&Row]) -> Vec<Item> {
        self.works
            .iter_mut()
            .filter(|known| known.session == place.session && !known.is_past)
            .filter_map(|known| {
                let is_new = known.link(place, changed.iter().copied());
                is_new.then(|| known.item(place))
            })
            .collect()
    }

    /// The items `calls` are gone, and the conversations of the `sub_agents` they
    /// started with them. The work goes on.
    pub fn unlink(&mut self, calls: &HashSet<ItemId>, sub_agents: &HashSet<String>) {
        self.works.retain(|known| !sub_agents.contains(&known.session));
        for known in &mut self.works {
            if known.call.take_if(|call| calls.contains(&call.item_id)).is_some() {
                known.turn_id = None;
            }
        }
    }

    /// The items of what runs in the conversation of `place`.
    pub fn running(&self, place: &Place<'_>) -> Vec<Item> {
        self.works
            .iter()
            .filter(|known| known.session == place.session)
            .filter(|known| known.work.status == WorkStatus::Running)
            .map(|known| known.item(place))
            .collect()
    }
}

impl Known {
    fn is_run(&self, work: &BackgroundWork) -> bool {
        self.work.work_id == work.work_id && self.work.started_at == work.started_at
    }

    /// Looks for the call that started it in `rows`, when that isn't known: whether
    /// it is now.
    fn link<'a>(&mut self, place: &Place<'_>, rows: impl Iterator<Item = &'a Row>) -> bool {
        if self.call.is_some() {
            return false;
        }
        let Some((turn, call)) = starter_of(place, rows, &self.work.work_id) else {
            return false;
        };
        self.turn_id = place.turn(turn);
        self.call = Some(call);
        true
    }

    /// How it ended, as its call says, when it went from the list while it ran.
    fn ended_as(&self, rows: &Rows) -> WorkStatus {
        let call = self.call.as_ref().and_then(|starter| {
            rows.iter().find_map(|row| match &row.body {
                RowBody::ToolCall(call) if call.tool_call_id == starter.call_id => Some(call),
                _ => None,
            })
        });
        match call.map(|call| call.status) {
            Some(ToolStatus::Error) => WorkStatus::Failed,
            Some(ToolStatus::Cancelled) => WorkStatus::Cancelled,
            _ => WorkStatus::ResultPending,
        }
    }

    fn item(&self, place: &Place<'_>) -> Item {
        let work = &self.work;
        let call = self.call.as_ref();
        let tool_call = call.map(|call| call.item_id.clone());
        let title = work.title.trim();
        let summary = work.result_summary.as_deref().map(str::trim);
        Item {
            id: job_item_id(
                place.segment,
                place.session,
                &work.work_id,
                work.started_at.0,
            ),
            turn_id: self.turn_id.clone(),
            parent_id: tool_call.clone().or_else(|| place.parent().cloned()),
            status: match work.status {
                WorkStatus::Running => ItemStatus::InProgress,
                WorkStatus::ResultPending | WorkStatus::Unknown => ItemStatus::Completed,
                WorkStatus::Failed => ItemStatus::Failed,
                WorkStatus::Cancelled => ItemStatus::Cancelled,
            },
            at: work.started_at.at(),
            body: ItemBody::BackgroundTask {
                task_id: work.work_id.clone(),
                kind: match work.kind {
                    WorkKind::Bash => BackgroundTaskKind::Shell,
                    WorkKind::Subagent => BackgroundTaskKind::Agent,
                    WorkKind::Workflow => BackgroundTaskKind::Workflow,
                    WorkKind::Unknown => BackgroundTaskKind::Other,
                },
                name: if title.is_empty() {
                    work.work_id.clone()
                } else {
                    title.to_owned()
                },
                description: call.and_then(|call| call.agent.clone()),
                can_stop: work.status == WorkStatus::Running && work.cancellable,
                summary: summary
                    .filter(|summary| !summary.is_empty())
                    .map(str::to_owned),
                output_path: call.and_then(|call| call.output_path.clone()),
                tool_call,
                phase: None,
                current_agent: None,
                last_tool: None,
            },
        }
    }
}

/// The call among `rows` that started the work `work_id`, and the turn it is in.
fn starter_of<'a>(
    place: &Place<'_>,
    mut rows: impl Iterator<Item = &'a Row>,
    work_id: &str,
) -> Option<(&'a str, Starter)> {
    let starter = |call_id: &str| Starter {
        call_id: call_id.to_owned(),
        item_id: place.item_id(ItemRef::Call { call_id }),
        output_path: None,
        agent: None,
    };
    rows.find_map(|row| {
        let call = match &row.body {
            RowBody::ToolCall(call) => {
                let said = call.output.as_ref().map(|output| output.text.as_str());
                has_started(call, work_id).then(|| Starter {
                    output_path: said.and_then(output_path),
                    ..starter(&call.tool_call_id)
                })?
            }
            RowBody::Subagent(agent) if row.entity_id.as_deref() == Some(work_id) => Starter {
                agent: Some(agent.subagent_type.clone()),
                ..starter(agent.parent_tool_call_id.as_deref()?)
            },
            _ => return None,
        };
        Some((row.turn_id.as_str(), call))
    })
}

/// The file that a command in the background writes to, by what the agent was
/// told of it: a sentence, and others behind it.
fn output_path(said: &str) -> Option<String> {
    let (_, rest) = said.split_once("Output is being written to: ")?;
    let line = rest.lines().next()?;
    let path = line.split(". ").next()?;
    let path = path.strip_suffix('.').unwrap_or(path);
    (!path.is_empty()).then(|| path.to_owned())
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
