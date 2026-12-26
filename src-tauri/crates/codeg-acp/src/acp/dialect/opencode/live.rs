//! OpenCode 2's sub-agents on the live stream: which launch a child session's
//! frames belong to, and what the background ones still owe the client.

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::OPENCODE_CHILD_SESSION_META_KEY;
use crate::acp::dialect::SharedState;
use crate::acp::types::AcpEvent;

/// A sub-agent session, as OpenCode 2 marks its updates (see
/// [`OPENCODE_CHILD_SESSION_META_KEY`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OpenCodeChildSession {
    pub(crate) id: String,
    /// The session that launched it: the root session for a sub-agent the main
    /// agent started, another child for a nested one.
    pub(crate) parent_id: Option<String>,
    /// The child session's title — the launching call's `description`.
    pub(crate) title: Option<String>,
}

/// The child session a frame's `_meta` names, if it is a sub-agent's frame.
pub(crate) fn opencode_child_session(
    meta: Option<&Map<String, Value>>,
) -> Option<OpenCodeChildSession> {
    let child = meta?.get(OPENCODE_CHILD_SESSION_META_KEY)?;
    let text = |key: &str| {
        child
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(OpenCodeChildSession {
        id: text("id")?,
        parent_id: text("parentID"),
        title: text("title"),
    })
}

/// A sub-agent tool call's title without the `"<child title>: "` prefix
/// OpenCode adds to it (`cli/src/acp/child.ts` `prefixTitle`), so the call's
/// card reads as it would at the top level.
pub(crate) fn strip_opencode_child_title<'a>(title: &'a str, child: &OpenCodeChildSession) -> &'a str {
    child
        .title
        .as_deref()
        .and_then(|prefix| title.strip_prefix(prefix))
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(title)
}

/// Where a sub-agent's frame belongs (see [`opencode_frame_route`]). A frame
/// that names no child session is the main session's own.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OpenCodeFrameRoute {
    /// Rendered inside the Agent card of the tool call that launched it.
    Subagent {
        parent_tool_call_id: String,
        child: OpenCodeChildSession,
    },
    /// Its launching call is not on screen.
    Drop,
}

/// What the OpenCode live stream has to remember across frames. Part of the
/// dialect's memory, with the connection's lifetime.
#[derive(Default)]
pub(crate) struct OpenCodeLiveState {
    /// Calls of the current turn, by tool call id. Only a call's opening frame
    /// names the tool; every later frame of OpenCode 2 is an update that names
    /// nothing, so the name is kept here, with the latest input (the
    /// completion carries none). Cleared at turn start, and an entry is
    /// dropped once its call settles.
    pub(crate) calls: HashMap<String, OpenCodeLiveCall>,
    /// The `subagent` launches seen on this connection, newest last, each with
    /// the child session it runs once that is known. Kept across turns, because
    /// a background sub-agent outlives the turn that launched it, and bounded
    /// by [`OpenCodeLiveState::MAX_SUBAGENTS`].
    pub(crate) subagents: Vec<OpenCodeSubagentLaunch>,
}

#[derive(Default)]
pub(crate) struct OpenCodeLiveCall {
    pub(crate) name: Option<String>,
    pub(crate) input: Option<Value>,
}

pub(crate) struct OpenCodeSubagentLaunch {
    pub(crate) tool_call_id: String,
    pub(crate) description: Option<String>,
    /// The child session whose frame announced this launch (a nested
    /// sub-agent), `None` for one the root session made.
    pub(crate) owner: Option<String>,
    /// The child session it runs, once known.
    pub(crate) child: Option<OpenCodeChild>,
    /// Its completion said the child runs on in the background, and the
    /// child's end has not been reported yet (see
    /// [`OpenCodeLiveState::subagent_completed`]).
    pub(crate) background: bool,
    /// When the launch was first seen, Unix ms — how long a background row
    /// in the frontend's "running" list has been going.
    pub(crate) started_at_ms: i64,
}

impl OpenCodeSubagentLaunch {
    pub(crate) fn child_id(&self) -> Option<&str> {
        self.child.as_ref().map(|child| child.id.as_str())
    }
}

/// A sub-agent session, as far as a background launch's settle needs it. It
/// moves with the session when a completion re-binds it to another launch
/// ([`OpenCodeLiveState::bind_child`]).
pub(crate) struct OpenCodeChild {
    pub(crate) id: String,
    /// OpenCode follows it: announced `created`, not ended yet. OpenCode keeps
    /// reporting such a child after the turn that launched it has answered,
    /// until it ends (`openChildren`, `cli/src/acp/turn.ts` `handoff`, 2.2.0)
    /// — and only such a child, so only such a child is counted as background
    /// work still out.
    pub(crate) open: bool,
    /// How it ended, while its launch has not completed yet. A blocking
    /// launch's child always ends first; the completion then says whether the
    /// launch went to the background after all.
    pub(crate) ended: Option<OpenCodeChildEnd>,
    /// Its latest words, the answer a background launch's settle reports.
    pub(crate) answer: OpenCodeChildAnswer,
}

impl OpenCodeChild {
    pub(crate) fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            open: false,
            ended: None,
            answer: OpenCodeChildAnswer::default(),
        }
    }
}

/// A sub-agent's end, as its `opencode/session/child_update` status says it
/// (`cli/src/acp/translate.ts` `childEnded`, 2.2.0).
pub(crate) struct OpenCodeChildEnd {
    /// `completed`, `failed` or `interrupted`.
    pub(crate) status: String,
    /// A failed child's error message.
    pub(crate) error: Option<String>,
}

/// The text of a sub-agent's latest assistant message, from its
/// `agent_message_chunk` frames: what OpenCode hands the parent as the
/// sub-agent's answer — the text of its last assistant message, each of which
/// is one model step (`core/src/session/subagent-job.ts`,
/// `subagent-completion.ts` `text`; `core/src/session/runner/llm.ts`).
///
/// It starts over when the child starts a new message (the chunks' `messageId`
/// changes) and when the child calls a tool, after which its next step is a
/// new message. It keeps one character past
/// [`crate::parsers::claude::BACKGROUND_RESULT_MAX_CHARS`] at most, which is
/// enough for [`crate::parsers::truncate_str`] to mark the cut.
#[derive(Default)]
pub(crate) struct OpenCodeChildAnswer {
    pub(crate) message_id: Option<String>,
    pub(crate) text: String,
    /// `text`'s length in characters.
    pub(crate) chars: usize,
}

impl OpenCodeChildAnswer {
    pub(crate) const KEPT_CHARS: usize = crate::parsers::claude::BACKGROUND_RESULT_MAX_CHARS + 1;

    pub(crate) fn push(&mut self, message_id: Option<&str>, text: &str) {
        if message_id.is_some() && message_id != self.message_id.as_deref() {
            *self = Self {
                message_id: message_id.map(str::to_string),
                ..Self::default()
            };
        }
        let room = Self::KEPT_CHARS.saturating_sub(self.chars);
        let end = text
            .char_indices()
            .nth(room)
            .map_or(text.len(), |(at, _)| at);
        let kept = &text[..end];
        self.chars += kept.chars().count();
        self.text.push_str(kept);
    }

    /// The answer, capped like every background result, or `None` when the
    /// latest message said nothing.
    pub(crate) fn take(&mut self) -> Option<String> {
        let text = std::mem::take(self).text;
        let text = text.trim();
        (!text.is_empty()).then(|| {
            crate::parsers::truncate_str(text, crate::parsers::claude::BACKGROUND_RESULT_MAX_CHARS)
        })
    }
}

/// What the background sub-agents have to tell the client when one goes to
/// the background or ends: [`AcpEvent::BackgroundActivity`]'s `outstanding`
/// and, for an end, its settle (see [`opencode_background_event`]).
#[derive(Debug)]
pub(crate) struct OpenCodeBackgroundReport {
    /// The background launches still out, whole (see
    /// [`OpenCodeLiveState::outstanding_tasks`]).
    pub(crate) outstanding: Vec<crate::acp::types::BackgroundOutstandingTask>,
    pub(crate) settled: Option<crate::acp::types::BackgroundSettledInfo>,
}

impl OpenCodeLiveState {
    pub(crate) const MAX_SUBAGENTS: usize = 64;

    pub(crate) fn turn_started(&mut self) {
        self.calls.clear();
    }

    /// Remember what a frame says about a call: its name (opening frames
    /// only) and its latest input. Returns the call's name.
    pub(crate) fn note_call(
        &mut self,
        tool_call_id: &str,
        name: Option<&str>,
        input: Option<&Value>,
    ) -> Option<String> {
        let call = self.calls.entry(tool_call_id.to_string()).or_default();
        if let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) {
            call.name = Some(name.to_string());
        }
        if let Some(input) = input.filter(|input| input.as_object().is_some_and(|o| !o.is_empty()))
        {
            call.input = Some(input.clone());
        }
        call.name.clone()
    }

    pub(crate) fn input_of(&self, tool_call_id: &str) -> Option<&Value> {
        self.calls.get(tool_call_id)?.input.as_ref()
    }

    pub(crate) fn call_settled(&mut self, tool_call_id: &str) {
        self.calls.remove(tool_call_id);
    }

    /// Record a `subagent` launch, `owner` being the child session whose frame
    /// made it (a nested sub-agent) — `None` for the root session.
    pub(crate) fn note_subagent(
        &mut self,
        tool_call_id: &str,
        description: Option<&str>,
        owner: Option<&str>,
    ) {
        let description = description
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string);
        if let Some(launch) = self
            .subagents
            .iter_mut()
            .find(|launch| launch.tool_call_id == tool_call_id)
        {
            if description.is_some() {
                launch.description = description;
            }
            return;
        }
        if self.subagents.len() == Self::MAX_SUBAGENTS {
            self.subagents.remove(0);
        }
        self.subagents.push(OpenCodeSubagentLaunch {
            tool_call_id: tool_call_id.to_string(),
            description,
            owner: owner.map(str::to_string),
            child: None,
            background: false,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
        });
    }

    /// The launch a child session's frames belong to, binding the child to one
    /// the first time it is seen (see [`OpenCodeLiveState::launch_of_child`]).
    pub(crate) fn parent_of_child(&mut self, child: &OpenCodeChildSession) -> Option<String> {
        self.launch_of_child(child)
            .map(|launch| launch.tool_call_id.clone())
    }

    /// The launch a child session belongs to, binding the child to one the
    /// first time it is seen.
    ///
    /// OpenCode names no tool call on a child's frames — only the child session
    /// (`{id, parentID, title}`) — so the binding is inferred: among the
    /// launches its parent session made that have no child yet, the one whose
    /// `description` is the child's title (OpenCode creates the child with
    /// `title: input.description`, `core/src/tool/plugin/subagent.ts`), else
    /// the newest. A launch's completion then names its child for certain
    /// (`metadata.sessionID`; see [`OpenCodeLiveState::bind_child`]).
    pub(crate) fn launch_of_child(
        &mut self,
        child: &OpenCodeChildSession,
    ) -> Option<&mut OpenCodeSubagentLaunch> {
        if let Some(index) = self
            .subagents
            .iter()
            .position(|launch| launch.child_id() == Some(child.id.as_str()))
        {
            return Some(&mut self.subagents[index]);
        }
        // The root session is not a child of anything codeg tracks, so a
        // parent that is not a known child means the root launched it.
        let owner = child.parent_id.as_deref().filter(|parent| {
            self.subagents
                .iter()
                .any(|launch| launch.child_id() == Some(*parent))
        });
        let unbound: Vec<usize> = (0..self.subagents.len())
            .rev()
            .filter(|&i| {
                let launch = &self.subagents[i];
                launch.child.is_none() && launch.owner.as_deref() == owner
            })
            .collect();
        let index = unbound
            .iter()
            .copied()
            .find(|&i| {
                child.title.is_some() && self.subagents[i].description == child.title
            })
            .or_else(|| unbound.first().copied())?;
        let launch = &mut self.subagents[index];
        launch.child = Some(OpenCodeChild::new(&child.id));
        Some(launch)
    }

    /// A launch's completion reports the child it ran (`metadata.sessionID`,
    /// `core/src/tool/plugin/subagent.ts`): bind it, undoing any guess that
    /// gave that child to another launch — and taking along what that launch
    /// learned about it.
    pub(crate) fn bind_child(&mut self, tool_call_id: &str, child_id: &str) {
        let mut carried = None;
        for launch in &mut self.subagents {
            if launch.child_id() == Some(child_id) && launch.tool_call_id != tool_call_id {
                carried = launch.child.take();
            }
        }
        if let Some(launch) = self
            .subagents
            .iter_mut()
            .find(|launch| launch.tool_call_id == tool_call_id)
        {
            if launch.child_id() != Some(child_id) {
                launch.child = Some(carried.unwrap_or_else(|| OpenCodeChild::new(child_id)));
            }
        }
    }

    /// A child session announced `created`: bound to its launch at once, and
    /// followed from here on (see [`OpenCodeChild::open`]).
    pub(crate) fn child_created(&mut self, child: &OpenCodeChildSession) {
        if let Some(child) = self
            .launch_of_child(child)
            .and_then(|launch| launch.child.as_mut())
        {
            child.open = true;
        }
    }

    /// One of a child session's `agent_message_chunk`s (see
    /// [`OpenCodeChildAnswer`]).
    pub(crate) fn child_text(&mut self, child: &OpenCodeChildSession, message_id: Option<&str>, text: &str) {
        if let Some(child) = self
            .launch_of_child(child)
            .and_then(|launch| launch.child.as_mut())
        {
            child.answer.push(message_id, text);
        }
    }

    /// A child session opened a tool call: whatever it said before is not its
    /// answer, as its next step is a new message (see [`OpenCodeChildAnswer`]).
    pub(crate) fn child_called_tool(&mut self, child: &OpenCodeChildSession) {
        if let Some(child) = self
            .launch_of_child(child)
            .and_then(|launch| launch.child.as_mut())
        {
            child.answer = OpenCodeChildAnswer::default();
        }
    }

    /// Background launches whose child OpenCode still follows: work the agent
    /// process is doing that no turn is waiting for. Keyed by the child
    /// session, the id their settle carries ([`opencode_settled`]); oldest
    /// launch first.
    pub(crate) fn outstanding_tasks(&self) -> Vec<crate::acp::types::BackgroundOutstandingTask> {
        self.subagents
            .iter()
            .filter_map(|launch| {
                let child = launch.child.as_ref().filter(|c| c.open)?;
                launch
                    .background
                    .then(|| crate::acp::types::BackgroundOutstandingTask {
                        task_id: child.id.clone(),
                        kind: crate::acp::types::BackgroundTaskKind::Agent,
                        tool_use_id: Some(launch.tool_call_id.clone()),
                        description: launch.description.as_deref().map(|d| {
                            crate::parsers::truncate_str(
                                d,
                                crate::acp::types::BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
                            )
                        }),
                        started_at_ms: launch.started_at_ms,
                    })
            })
            .collect()
    }

    /// A `subagent` launch completed — into the background when `background`
    /// (see [`opencode_subagent_went_background`]).
    ///
    /// A background launch whose child is still out is reported as such, so
    /// the idle sweeps leave the connection (and the agent process the child
    /// runs in) alone. One whose child already ended settles right away. A
    /// blocking launch's completion carries the child's answer itself, so
    /// nothing of its child is kept.
    pub(crate) fn subagent_completed(
        &mut self,
        tool_call_id: &str,
        background: bool,
    ) -> Option<OpenCodeBackgroundReport> {
        let launch = self
            .subagents
            .iter_mut()
            .find(|launch| launch.tool_call_id == tool_call_id)?;
        let child = launch.child.as_mut()?;
        if !background {
            child.ended = None;
            child.answer = OpenCodeChildAnswer::default();
            return None;
        }
        let settled = match child.ended.take() {
            // It ended before its launch said where it went.
            Some(end) => Some(opencode_settled(tool_call_id, child, end)),
            None if child.open => {
                launch.background = true;
                None
            }
            // A session OpenCode no longer follows — one a launch continued
            // (`input.sessionID`) after it had ended: its end is reported only
            // while a turn that still tracks it is being followed, so it is
            // not counted as out (nothing might ever take it off again). An
            // end that does come still settles it.
            None => {
                launch.background = true;
                return None;
            }
        };
        Some(OpenCodeBackgroundReport {
            outstanding: self.outstanding_tasks(),
            settled,
        })
    }

    /// A child session ended. Settles its launch when that went to the
    /// background; a launch still in flight learns of the end at its
    /// completion ([`OpenCodeLiveState::subagent_completed`]). A child no
    /// launch on this connection claims settles nothing.
    pub(crate) fn child_ended(
        &mut self,
        child_id: &str,
        end: OpenCodeChildEnd,
    ) -> Option<OpenCodeBackgroundReport> {
        let launch = self
            .subagents
            .iter_mut()
            .find(|launch| launch.child_id() == Some(child_id))?;
        let child = launch.child.as_mut()?;
        child.open = false;
        if !launch.background {
            child.ended = Some(end);
            return None;
        }
        launch.background = false;
        let settled = opencode_settled(&launch.tool_call_id, child, end);
        Some(OpenCodeBackgroundReport {
            outstanding: self.outstanding_tasks(),
            settled: Some(settled),
        })
    }
}

/// The settle of a background launch whose child ended: the shape
/// [`AcpEvent::BackgroundActivity`] gives every agent's background sub-agent
/// (see `map_grok_subagent_notification`), keyed by the child session and
/// pointing at the launch's card, which the frontend flips from "running in
/// background" to how the child ended (`applyBackgroundSettlementToTurns`).
pub(crate) fn opencode_settled(
    tool_call_id: &str,
    child: &mut OpenCodeChild,
    end: OpenCodeChildEnd,
) -> crate::acp::types::BackgroundSettledInfo {
    crate::acp::types::BackgroundSettledInfo {
        task_id: child.id.clone(),
        status: end.status,
        summary: end.error,
        tool_use_id: Some(tool_call_id.to_string()),
        result: child.answer.take(),
        interim: false,
    }
}

/// Whether an OpenCode `subagent` launch's update completes it into the
/// background: completed, with `metadata.status: "running"` — what a
/// `background: true` launch returns at once, and what a blocking one the
/// user moved to the background returns (`core/src/tool/plugin/subagent.ts`
/// `backgroundResult`, 2.2.0; the history parser reads the same pair). A
/// FAILED launch carries the metadata of its last progress report
/// (`cli/src/acp/translate.ts` `session.tool.failed`), which says `running`
/// as well, so the status has to be `completed`. `status` is the frame's, in
/// the events' lowercased vocabulary.
pub(crate) fn opencode_subagent_went_background(
    status: Option<&str>,
    raw_output: Option<&Value>,
) -> bool {
    status == Some("completed")
        && raw_output
            .and_then(|raw| raw.pointer("/metadata/status"))
            .and_then(Value::as_str)
            == Some("running")
}

/// What [`OpenCodeLiveState`] reports about the background sub-agents, as
/// [`AcpEvent::BackgroundActivity`] on the session the conversation knows
/// (OpenCode's root session, which a sub-agent's frames ride on); `None`
/// before the session is bound. Works outside a turn as inside one:
/// `SessionState` mirrors `outstanding` for the idle sweeps, and the frontend
/// flips the launch's card wherever it is — or holds the settle until the
/// turn that holds the card is promoted.
pub(crate) async fn opencode_background_event(
    state: &SharedState,
    report: OpenCodeBackgroundReport,
) -> Option<AcpEvent> {
    let session_id = state.read().await.external_id.clone()?;
    Some(AcpEvent::BackgroundActivity {
        session_id,
        turns: Vec::new(),
        outstanding: u32::try_from(report.outstanding.len()).unwrap_or(u32::MAX),
        outstanding_tasks: report.outstanding,
        settled: report.settled.into_iter().collect(),
        watermark: 0,
    })
}

/// Where a sub-agent's frame belongs.
///
/// OpenCode 2 sends a sub-agent's frames on the PARENT's session, marked with
/// [`OPENCODE_CHILD_SESSION_META_KEY`] — inline as plain `session/update`s, or
/// unwrapped from [`super::OPENCODE_CHILD_UPDATE_METHOD`] by the dialect's
/// `connection_frame` — with the tool call ids prefixed by the child session
/// and the titles by its title (`cli/src/acp/translate.ts` `route`,
/// `cli/src/acp/child.ts`). Unrouted, the sub-agent's text and thoughts read
/// as the main agent's reply and its calls as the main agent's.
///
/// They are routed into the Agent card of the call that launched the
/// sub-agent, the way Claude's sub-agent transcripts are, while that card is in
/// the current turn. A frame whose launch is not — a background sub-agent still
/// working after its turn ended, or one codeg never saw launched — is dropped:
/// there is no card on screen to put it in, and the history parser folds the
/// child's work into the launch's card on reload. What the card does get live
/// is the child's end, with its answer ([`OpenCodeLiveState::child_ended`]).
pub(crate) async fn opencode_frame_route(
    child: OpenCodeChildSession,
    state: &SharedState,
    opencode: &mut OpenCodeLiveState,
) -> OpenCodeFrameRoute {
    let Some(parent_tool_call_id) = opencode.parent_of_child(&child) else {
        tracing::debug!(target: "codeg_lib::acp::connection",
            "[ACP][OpenCode] dropping a sub-agent frame no launch on this connection claims"
        );
        return OpenCodeFrameRoute::Drop;
    };
    if !state
        .read()
        .await
        .active_tool_calls
        .contains_key(&parent_tool_call_id)
    {
        tracing::debug!(target: "codeg_lib::acp::connection",
            "[ACP][OpenCode] dropping a sub-agent frame: its launch ({parent_tool_call_id}) \
             is not in this turn"
        );
        return OpenCodeFrameRoute::Drop;
    }
    OpenCodeFrameRoute::Subagent {
        parent_tool_call_id,
        child,
    }
}
