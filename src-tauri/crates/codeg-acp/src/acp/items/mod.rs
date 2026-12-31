//! [`ItemMapper`]: what an ACP connection says, as transcript items.
//!
//! The dialects turn every agent's frames into Codeg's own [`AcpEvent`]s; this
//! turns those into the `item.*` and `session.patch` events of
//! `codeg_protocol::agent` that the reducer (`session_state::Transcript`) and
//! the UI read. One mapper per connection, the same for every agent: it holds
//! state, does no I/O and has no agent branches. The one thing it asks the
//! kind is whether its items have a proven id scheme
//! (`codeg_history::item_ids`).
//!
//! # What it is not
//!
//! Turn boundaries and requests are published by the TurnController and the
//! RequestBroker. The mapper takes the running turn as input and only cleans
//! up after it: on `TurnComplete` it closes its open text, ends the retry
//! notice and remembers that the reducer settles the turn's open tool calls.
//!
//! # Rules
//!
//! - Text and reasoning make one item per run of a thread (the main one, or
//!   one sub-agent's): another thread's chunks never split a run, its own
//!   tool call, plan or user message does. Where the kind has an id scheme, a
//!   run is one agent message.
//! - Output outside a turn is nobody's: it makes no item. A call that is
//!   already on screen still takes its late report, but never reopens.
//! - A tool call's item is rebuilt from everything said about it so far (an
//!   absent field keeps what was there) and sent as the smallest event that
//!   gets there: an output append, a close, or a whole upsert. An update that
//!   comes before its call opens it.
//! - There is one plan (`todo` item) per turn, always after what came before
//!   its last change.
//! - A reply chunk that only told a failure is cut out of the text once the
//!   failure is reported on its own.
//! - A turn has at most one `error` item; the agent's own account of a failure
//!   wins over Codeg's verdict on it.
//!
//! # Item ids
//!
//! `<segment>:<kind>:<session>:<ref>` with `<ref>` = `tool:<call>`,
//! `task:<task>`, or `live:<turn>:<n>` for what has no id of its own; a
//! call's derived items append `:subagent` / `:delegation`, and a call id an
//! agent uses again in a later turn gets `@<n>`, and so does the failure of a
//! turn's later attempt. From the connection's second session, or second
//! process, on, `<session>` ends in `#<n>`. They are deterministic and unique
//! within the connection, not equal to history's. OpenCode's follow
//! `item_ids::opencode`: its provisional prompt and error ids are rebound by
//! whoever reads its store at the turn's end. A reply of GitHub Copilot's goes
//! by its message (`item_ids::copilot`), as its calls do by themselves.
//!
//! # What it keeps
//!
//! The running turn, and calls and tasks that are still running. Of finished
//! ones it keeps what a late word on them needs, their ids and how they
//! ended, for the latest `recent::KEPT` of each. A session change drops all
//! of it: agents number their tasks per session, and an event that names
//! another session than the current one is ignored.

mod calls;
mod names;
mod recent;
mod session;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use codeg_history::item_ids::copilot::CopilotIds;
use codeg_history::item_ids::opencode;
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, Failure, FailureClass, IntentAction, IntentScope, Item, ItemBody,
    ItemId, ItemStatus, NoticeSeverity, OptionIntent, RequestId, SessionPatch, TextChannel,
    TodoEntry, TodoStatus, ToolApproval, TurnId, UserBlock, UserMessageSource,
};

use crate::acp::feedback::{FeedbackItem, FeedbackStatus};
use crate::acp::types::{
    AcpEvent, ConnectionStatus, DelegationResultSummary, PlanEntryInfo, SessionFailureRecord,
    ToolApprovalInfo, TurnCompletionOrigin, UserMessageBlock,
};
use crate::models::agent::AgentType;

use self::calls::{Call, CallFrame, PastCall, PastTask, Task};
use self::recent::Recent;
use self::session::SessionFacts;

pub(crate) use self::session::config_options;
pub use self::session::MODE_OPTION_ID;

/// The `delegation` item of a `DelegationStarted`: what the child conversation
/// is, for the row of the call that started it. `None` for any other event.
pub(crate) fn delegation_body(event: &AcpEvent) -> Option<ItemBody> {
    let AcpEvent::DelegationStarted {
        child_connection_id,
        child_conversation_id,
        agent_type,
        task_preview,
        task_id,
        assistant_id,
        assistant_name,
        ..
    } = event
    else {
        return None;
    };
    Some(ItemBody::Delegation {
        task_id: task_id.clone(),
        child_conversation_id: Some(*child_conversation_id),
        child_connection_id: some_text(child_connection_id),
        agent: Some(codeg_protocol::agent::AgentInstanceId::default_for(*agent_type)),
        preview: some_text(task_preview),
        assistant_id: *assistant_id,
        assistant_name: assistant_name.clone(),
    })
}

/// How a delegation that ended with `result` shows.
pub(crate) fn delegation_status(result: &DelegationResultSummary) -> ItemStatus {
    match result {
        DelegationResultSummary::Ok { .. } => ItemStatus::Completed,
        DelegationResultSummary::Err { error_code } if error_code == "canceled" => {
            ItemStatus::Cancelled
        }
        DelegationResultSummary::Err { .. } => ItemStatus::Failed,
    }
}

/// An approval record as the call's answered approval. The record keeps no
/// request id or option id: the request id is `approval:<tool call id>`.
pub(crate) fn recorded_approval(record: &ToolApprovalInfo) -> ToolApproval {
    ToolApproval {
        request_id: RequestId::new(format!("approval:{}", record.tool_call_id)),
        option_id: None,
        label: Some(record.option_name.clone()).filter(|label| !label.is_empty()),
        intent: option_intent(&record.option_kind),
        origin: Some(answer_origin(&record.origin)),
        at: Some(record.decided_at),
    }
}

/// An ACP option kind (`allow_once`, `reject_always`, …) as an intent.
fn option_intent(kind: &str) -> Option<OptionIntent> {
    let (action, scope) = match kind {
        "allow_once" => (IntentAction::Allow, IntentScope::Once),
        "allow_always" => (IntentAction::Allow, IntentScope::Always),
        "reject_once" => (IntentAction::Reject, IntentScope::Once),
        "reject_always" => (IntentAction::Reject, IntentScope::Always),
        _ => return None,
    };
    Some(OptionIntent { action, scope })
}

/// The origin kind of an extension's answer.
const BY_EXTENSION: &str = "extension";

/// A record's origin kind as the contract's origin; one whose details the
/// record doesn't keep (a CLI run's id, an assistant's) is `other`. Which
/// extension it was, the record's label says.
fn answer_origin(kind: &str) -> AnswerOrigin {
    if kind == BY_EXTENSION {
        return AnswerOrigin::Extension {
            instance: String::new(),
        };
    }
    serde_json::from_value(serde_json::json!({ "type": kind })).unwrap_or(AnswerOrigin::Other)
}

/// See the module docs.
pub struct ItemMapper {
    kind: AgentType,
    segment: String,
    /// The agent's session id; empty until it says one.
    session: String,
    /// How many sessions the connection has been on, the same one in another
    /// process counted again.
    sessions: u64,
    /// The turn whose output is being mapped.
    turn: Option<Turn>,
    /// The turn that completed last: what still arrives under its id is late.
    ended: Option<TurnId>,
    /// The turn that goes on after a failed attempt, and its attempt by now.
    going_on: Option<(TurnId, u32)>,
    /// How many turns began.
    turns: u64,
    /// How many `live:` ids were handed out.
    ordinal: u64,
    /// The prompt of the latest turn.
    prompt: Option<Item>,
    /// The message id of the prompt an extension rewrote last: the rewrite
    /// and the echo come in either order.
    rewritten: Option<String>,
    /// The steers since the user's last prompt, by note id.
    steers: HashMap<String, Item>,
    /// Tool calls by the agent's id: the latest turn's, and earlier ones whose
    /// background work still runs.
    calls: HashMap<String, Call>,
    /// The other calls of earlier turns.
    past_calls: Recent<PastCall>,
    /// What an extension answered about calls of the turn not seen yet.
    approvals: HashMap<String, ToolApproval>,
    /// Running background work by task id.
    tasks: HashMap<String, Task>,
    /// Background work that ended.
    past_tasks: Recent<PastTask>,
    /// Delegations by the call that made them.
    delegations: HashMap<String, Item>,
    /// The latest revision seen of each failure record.
    failures: Recent<u64>,
    facts: SessionFacts,
}

/// The state of the running turn.
struct Turn {
    id: TurnId,
    prose: Vec<Prose>,
    /// Each thread's open run (`None`: the main thread), as its place in
    /// `prose`.
    runs: HashMap<Option<String>, usize>,
    plan: Option<ItemId>,
    /// The main-thread item that arrived last.
    newest: Option<ItemId>,
    error: Option<TurnError>,
}

struct TurnError {
    id: ItemId,
    /// The agent's own words, not Codeg's verdict.
    by_agent: bool,
}

/// One text or reasoning item.
struct Prose {
    id: ItemId,
    parent: Option<ItemId>,
    reasoning: bool,
    text: String,
    at: DateTime<Utc>,
    retracted: bool,
}

impl Turn {
    fn new(id: TurnId) -> Self {
        Self {
            id,
            prose: Vec::new(),
            runs: HashMap::new(),
            plan: None,
            newest: None,
            error: None,
        }
    }

    fn item(&self, at: usize, status: ItemStatus) -> Item {
        let prose = &self.prose[at];
        let text = prose.text.clone();
        Item {
            id: prose.id.clone(),
            turn_id: Some(self.id.clone()),
            parent_id: prose.parent.clone(),
            status,
            at: Some(prose.at),
            body: if prose.reasoning {
                ItemBody::Reasoning { text }
            } else {
                ItemBody::AssistantText { text }
            },
        }
    }
}

impl ItemMapper {
    /// A mapper for one connection to an agent of `kind`, whose items belong
    /// to `segment`.
    pub fn new(kind: AgentType, segment: impl Into<String>) -> Self {
        Self {
            kind,
            segment: segment.into(),
            session: String::new(),
            sessions: 0,
            turn: None,
            ended: None,
            going_on: None,
            turns: 0,
            ordinal: 0,
            prompt: None,
            rewritten: None,
            steers: HashMap::new(),
            calls: HashMap::new(),
            past_calls: Recent::new(),
            approvals: HashMap::new(),
            tasks: HashMap::new(),
            past_tasks: Recent::new(),
            delegations: HashMap::new(),
            failures: Recent::new(),
            facts: SessionFacts::default(),
        }
    }

    /// The events `event` adds to the transcript, in order. `turn` is the
    /// turn running when the event arrived, `None` between turns; a turn's
    /// `TurnComplete` still belongs to it.
    pub fn map(
        &mut self,
        event: &AcpEvent,
        turn: Option<&TurnId>,
        now: DateTime<Utc>,
    ) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.follow_turn(turn, &mut out);
        match event {
            AcpEvent::ContentDelta {
                text,
                parent_tool_use_id,
                message_id,
            } => self.prose(
                Chunk {
                    reasoning: false,
                    text,
                    parent: parent_tool_use_id.as_deref(),
                    message: message_id.as_deref(),
                },
                now,
                &mut out,
            ),
            AcpEvent::Thinking {
                text,
                parent_tool_use_id,
                message_id,
            } => self.prose(
                Chunk {
                    reasoning: true,
                    text,
                    parent: parent_tool_use_id.as_deref(),
                    message: message_id.as_deref(),
                },
                now,
                &mut out,
            ),
            AcpEvent::ToolCall {
                tool_call_id,
                title,
                kind,
                status,
                content,
                raw_input,
                raw_output,
                locations,
                meta,
                images,
            } => {
                self.clear_retry(&mut out);
                let frame = CallFrame {
                    opening: true,
                    title: Some(title),
                    kind: Some(kind),
                    status: Some(status),
                    content: content.as_deref(),
                    raw_input: raw_input.as_deref(),
                    raw_output: raw_output.as_deref(),
                    append: false,
                    locations: locations.as_ref(),
                    meta: meta.as_ref(),
                    images: images.as_deref(),
                };
                self.tool_frame(tool_call_id, &frame, now, &mut out);
            }
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                title,
                status,
                content,
                raw_input,
                raw_output,
                raw_output_append,
                locations,
                meta,
                images,
            } => {
                let frame = CallFrame {
                    opening: false,
                    title: title.as_deref(),
                    kind: None,
                    status: status.as_deref(),
                    content: content.as_deref(),
                    raw_input: raw_input.as_deref(),
                    raw_output: raw_output.as_deref(),
                    append: *raw_output_append == Some(true),
                    locations: locations.as_ref(),
                    meta: meta.as_ref(),
                    images: images.as_deref(),
                };
                self.tool_frame(tool_call_id, &frame, now, &mut out);
            }
            AcpEvent::PlanUpdate { entries } => self.plan(entries, now, &mut out),
            AcpEvent::UserMessage {
                message_id, blocks, ..
            } => self.user_message(message_id, blocks, now, &mut out),
            AcpEvent::PromptRewritten {
                message_id,
                display,
                ..
            } => {
                // The prompt's own echo is already the approved copy; this
                // replaces one that went out before the rewrite was known.
                self.rewritten = Some(message_id.clone());
                if let Some(item) = self.prompt.as_mut().filter(|item| op_id(item) == message_id) {
                    if let ItemBody::UserMessage {
                        source, content, ..
                    } = &mut item.body
                    {
                        *source = UserMessageSource::Rewritten;
                        *content = user_blocks(&display.blocks);
                    }
                    out.push(AgentEvent::ItemUpsert { item: item.clone() });
                }
            }
            AcpEvent::FeedbackSubmitted { item } => self.steer(item, now, &mut out),
            AcpEvent::FeedbackConsumed { ids, .. } => {
                for id in ids {
                    let Some(item) = self.steers.get_mut(id) else {
                        continue;
                    };
                    if item.status != ItemStatus::Completed {
                        item.status = ItemStatus::Completed;
                        close(&item.id, ItemStatus::Completed, &mut out);
                    }
                }
            }
            AcpEvent::FeedbackFailed { id, .. } => {
                // It never reached the agent.
                if let Some(item) = self.steers.remove(id) {
                    close(&item.id, ItemStatus::Retracted, &mut out);
                }
            }
            AcpEvent::Error { message, code, .. } => {
                self.error_event(message, code.as_deref(), now, &mut out);
            }
            AcpEvent::TurnRetrying {
                message,
                attempt,
                max_retries,
                retry_delay_ms,
                echoed_in_reply,
                echoed_text,
                ..
            } => {
                if *echoed_in_reply {
                    self.cut_echo(echoed_text.as_deref().unwrap_or(message), true, &mut out);
                }
                if self.turn.is_some() {
                    let next_at = retry_delay_ms
                        .and_then(|ms| i64::try_from(ms).ok())
                        .and_then(chrono::Duration::try_milliseconds)
                        .and_then(|delay| now.checked_add_signed(delay));
                    self.set_retry(message, *attempt, *max_retries, next_at, &mut out);
                }
            }
            AcpEvent::SessionFailure { record } => self.failure(record, now, &mut out),
            AcpEvent::SessionNotice { notice } => {
                let severity = match notice.severity.as_str() {
                    "error" => NoticeSeverity::Error,
                    "warning" => NoticeSeverity::Warning,
                    _ => NoticeSeverity::Info,
                };
                self.notice(
                    severity,
                    &notice.title,
                    notice.description.as_deref(),
                    now,
                    &mut out,
                );
            }
            AcpEvent::AsyncTask { delta } => self.async_task(delta, now, &mut out),
            AcpEvent::BackgroundActivity { session_id, .. }
            | AcpEvent::BackgroundTaskProgress { session_id, .. }
                if self.is_other_session(session_id) => {}
            AcpEvent::BackgroundActivity {
                turns,
                outstanding,
                outstanding_tasks,
                settled,
                ..
            } => {
                self.background_tasks(*outstanding, outstanding_tasks, settled, now, &mut out);
                self.background_turns(turns, &mut out);
            }
            AcpEvent::BackgroundTaskProgress {
                tool_use_id, meta, ..
            } => self.background_progress(tool_use_id, meta, &mut out),
            AcpEvent::DelegationStarted {
                parent_tool_use_id, ..
            } => {
                if let Some(body) = delegation_body(event) {
                    self.delegation_started(parent_tool_use_id, body, now, &mut out);
                }
            }
            AcpEvent::DelegationCompleted {
                parent_tool_use_id,
                result,
                ..
            } => self.delegation_completed(parent_tool_use_id, result, &mut out),
            AcpEvent::TurnComplete {
                origin,
                stop_reason,
                ..
            } => {
                let cancelled = stop_reason == "cancelled"
                    || *origin == TurnCompletionOrigin::AgentInitiatedSuperseded;
                self.end_turn(cancelled, &mut out);
            }
            AcpEvent::SessionStarted { session_id } => {
                if self.session != *session_id {
                    let first = self.session.is_empty();
                    self.leave_session(&mut out);
                    self.session.clone_from(session_id);
                    self.sessions += 1;
                    self.session_changed(first, &mut out);
                }
            }
            AcpEvent::StatusChanged { status } => {
                if matches!(status, ConnectionStatus::Disconnected | ConnectionStatus::Error) {
                    self.stop_tasks(&mut out);
                }
                if *status == ConnectionStatus::Prompting {
                    // A prompt went out: a completed turn can go on (its next
                    // attempt).
                    self.ended = None;
                }
                self.status_changed(status, &mut out);
            }
            AcpEvent::SessionModes { .. }
            | AcpEvent::ModeChanged { .. }
            | AcpEvent::SessionConfigOptions { .. }
            | AcpEvent::NativeSessionTitle { .. }
            | AcpEvent::AvailableCommands { .. }
            | AcpEvent::UsageUpdate { .. }
            | AcpEvent::PromptSuggestion { .. }
            | AcpEvent::RemoteControl { .. }
            | AcpEvent::SessionConfigStale { .. } => self.session_event(event, &mut out),
            // An extension answers without a card, so no request shows it; it
            // also says why. Any other answer is on the call by its request.
            AcpEvent::ToolApproval { approval } => {
                if approval.origin == BY_EXTENSION {
                    self.approved(&approval.tool_call_id, recorded_approval(approval), &mut out);
                }
            }
            // The broker's and the TurnController's, or Codeg's own records
            // that no item or session field stands for.
            AcpEvent::PermissionRequest { .. }
            | AcpEvent::PermissionQueueDepth { .. }
            | AcpEvent::PermissionResolved { .. }
            | AcpEvent::QuestionRequest { .. }
            | AcpEvent::QuestionResolved { .. }
            | AcpEvent::PlanApprovalRequest { .. }
            | AcpEvent::PlanApprovalResolved { .. }
            | AcpEvent::AskDelegate { .. }
            | AcpEvent::AskForwarded { .. }
            | AcpEvent::ConversationLinked { .. }
            | AcpEvent::TranscriptRolledOver { .. }
            | AcpEvent::BackgroundWorkEnded { .. }
            | AcpEvent::ConversationStatusChanged { .. }
            | AcpEvent::ConfigOptionRejected { .. }
            | AcpEvent::SelectorsReady
            | AcpEvent::PromptCapabilities { .. }
            | AcpEvent::ForkSupported { .. }
            | AcpEvent::RewindSupported { .. }
            | AcpEvent::UsageLimitsReport { .. }
            | AcpEvent::ComposerModeChanged { .. }
            | AcpEvent::SessionLoadFailed { .. }
            | AcpEvent::DelegationChildRunning { .. }
            | AcpEvent::ConnectionReplaced { .. }
            | AcpEvent::UserPromptSent { .. } => {}
        }
        out
    }

    // --- Turns ------------------------------------------------------------

    fn follow_turn(&mut self, turn: Option<&TurnId>, out: &mut Vec<AgentEvent>) {
        let turn = turn.filter(|id| self.ended.as_ref() != Some(*id));
        if self.turn.as_ref().map(|turn| &turn.id) == turn {
            return;
        }
        self.end_turn(false, out);
        if let Some(id) = turn {
            self.retire_calls();
            self.turns += 1;
            self.turn = Some(Turn::new(id.clone()));
        }
    }

    fn end_turn(&mut self, cancelled: bool, out: &mut Vec<AgentEvent>) {
        self.tell_unseen_approvals(out);
        let Some(mut turn) = self.turn.take() else {
            return;
        };
        let mut open: Vec<usize> = turn.runs.drain().map(|(_, at)| at).collect();
        open.sort_unstable();
        for at in open {
            close(&turn.prose[at].id, ItemStatus::Completed, out);
        }
        self.clear_retry(out);
        self.settle_calls(&turn.id, cancelled, out);
        self.ended = Some(turn.id);
    }

    /// Some agents never show a sub-agent's call they asked about: what an
    /// extension answered then stands in the transcript on its own.
    fn tell_unseen_approvals(&mut self, out: &mut Vec<AgentEvent>) {
        let mut unseen: Vec<ToolApproval> = self.approvals.drain().map(|(_, it)| it).collect();
        unseen.sort_by_key(|approval| approval.at);
        for approval in unseen {
            self.tell_approval(approval, out);
        }
    }

    fn tell_approval(&mut self, approval: ToolApproval, out: &mut Vec<AgentEvent>) {
        let text = "An extension answered a permission request";
        let at = approval.at.unwrap_or_else(Utc::now);
        self.notice(NoticeSeverity::Info, text, approval.label.as_deref(), at, out);
    }

    fn turn_id(&self) -> Option<TurnId> {
        self.turn.as_ref().map(|turn| turn.id.clone())
    }

    /// `turn` goes on with `attempt`: how the attempts before it failed stays
    /// where it is told.
    pub(crate) fn next_attempt(&mut self, turn: &TurnId, attempt: u32) {
        self.ended = None;
        self.going_on = Some((turn.clone(), attempt));
        if let Some(turn) = self.turn.as_mut() {
            turn.error = None;
        }
    }

    /// A message of `turn` that no event tells: what Codeg has the turn go on
    /// with.
    pub(crate) fn message(
        &mut self,
        message_id: &str,
        blocks: &[UserMessageBlock],
        turn: Option<&TurnId>,
        now: DateTime<Utc>,
    ) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.follow_turn(turn, &mut out);
        self.user_message(message_id, blocks, now, &mut out);
        out
    }

    // --- The agent's process ----------------------------------------------

    /// The agent's process is gone and another takes the conversation on:
    /// what it ran ends with it, and what it offered means nothing any more.
    pub(crate) fn leave_process(&mut self) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.end_turn(true, &mut out);
        // The turn may go on in the next one.
        self.ended = None;
        self.leave_session(&mut out);
        // Its call and task ids may come again, also in the same session.
        if !self.session.is_empty() {
            self.sessions += 1;
        }
        self.leave_facts(&mut out);
        out
    }

    /// What comes from now on is in `segment`.
    pub(crate) fn set_segment(&mut self, segment: &str) {
        segment.clone_into(&mut self.segment);
    }

    /// The new process said what it offers: what the one before had and this
    /// one doesn't is gone.
    pub(crate) fn settle_process(&mut self) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.show_options(&mut out);
        out
    }

    // --- Ids --------------------------------------------------------------

    fn id(&self, reference: &str) -> ItemId {
        // The connection can come back to a session it left.
        let again = if self.sessions > 1 {
            format!("#{}", self.sessions)
        } else {
            String::new()
        };
        ItemId::new(format!(
            "{}:{}:{}{again}:{reference}",
            self.segment,
            self.kind.as_wire(),
            self.session
        ))
    }

    /// Whether an event about `session` comes late, from one left behind.
    fn is_other_session(&self, session: &str) -> bool {
        !self.session.is_empty() && self.session != session
    }

    /// The id of something the agent gave none.
    fn live_id(&mut self) -> ItemId {
        self.ordinal += 1;
        let turn = self.turn.as_ref().map_or("-", |turn| turn.id.as_str());
        self.id(&format!("live:{turn}:{}", self.ordinal))
    }

    /// Whether all the kind's items have a proven id scheme. OpenCode is the
    /// only ACP agent with one.
    fn has_id_scheme(&self) -> bool {
        self.kind == AgentType::OpenCode
    }

    /// Whether a call's id is one of a kind in its session, so that history
    /// goes by nothing else: one that isn't known is new.
    fn has_unique_calls(&self) -> bool {
        self.has_id_scheme() || self.kind == AgentType::Copilot
    }

    /// The id history gives the text or the reasoning of the agent's message
    /// `message_id`, for the kinds where that is proven.
    fn prose_id(&self, message_id: &str, reasoning: bool) -> Option<ItemId> {
        let (segment, session) = (self.segment.as_str(), self.session.as_str());
        match self.kind {
            AgentType::OpenCode => {
                let reference = if reasoning {
                    opencode::LiveRef::AgentThought { message_id }
                } else {
                    opencode::LiveRef::AgentText { message_id }
                };
                Some(opencode::live_id(segment, session, reference))
            }
            AgentType::Copilot => Some(CopilotIds::prose(segment, session, message_id, reasoning)),
            _ => None,
        }
    }

    /// A main-thread item arrived.
    fn arrived(&mut self, id: &ItemId) {
        if let Some(turn) = self.turn.as_mut() {
            turn.newest = Some(id.clone());
        }
    }

    // --- Text and reasoning -----------------------------------------------

    fn prose(&mut self, chunk: Chunk<'_>, now: DateTime<Utc>, out: &mut Vec<AgentEvent>) {
        self.clear_retry(out);
        // An empty thought is the agent starting to think; empty text is
        // nothing.
        if self.turn.is_none() || (chunk.text.is_empty() && !chunk.reasoning) {
            return;
        }
        let parent = match chunk.parent {
            None => None,
            // Prose of a sub-agent nobody saw start has nowhere to go.
            Some(call) => match self.known_call(Some(call)) {
                Some(id) => Some(id),
                None => return,
            },
        };
        let own_id = chunk
            .message
            .and_then(|message| self.prose_id(message, chunk.reasoning));
        if own_id.is_some() && chunk.text.is_empty() {
            return;
        }
        let thread = chunk.parent.map(str::to_owned);
        let running = self.turn.as_mut().and_then(|turn| {
            let at = *turn.runs.get(&thread)?;
            let run = &mut turn.prose[at];
            let same = run.reasoning == chunk.reasoning
                && own_id.as_ref().is_none_or(|id| *id == run.id);
            same.then_some(run)
        });
        if let Some(run) = running {
            if !chunk.text.is_empty() {
                out.push(AgentEvent::ItemAppendText {
                    item_id: run.id.clone(),
                    channel: TextChannel::Text,
                    from: run.text.len() as u64,
                    text: chunk.text.to_owned(),
                });
                run.text.push_str(chunk.text);
            }
            return;
        }
        self.break_run(&thread, out);
        let id = match own_id {
            Some(id) => id,
            None => self.live_id(),
        };
        let main_thread = parent.is_none();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        // One message, one item: text after a tool call of the same message
        // continues the item the message already has.
        let known = turn
            .prose
            .iter()
            .position(|prose| prose.id == id && !prose.retracted);
        let at = match known {
            Some(at) => {
                turn.prose[at].text.push_str(chunk.text);
                at
            }
            None => {
                turn.prose.push(Prose {
                    id: id.clone(),
                    parent,
                    reasoning: chunk.reasoning,
                    text: chunk.text.to_owned(),
                    at: now,
                    retracted: false,
                });
                turn.prose.len() - 1
            }
        };
        turn.runs.insert(thread, at);
        out.push(AgentEvent::ItemUpsert {
            item: turn.item(at, ItemStatus::InProgress),
        });
        if known.is_none() && main_thread {
            self.arrived(&id);
        }
    }

    /// Close the thread's open run: what comes next is not part of it.
    fn break_run(&mut self, thread: &Option<String>, out: &mut Vec<AgentEvent>) {
        if let Some(turn) = self.turn.as_mut() {
            if let Some(at) = turn.runs.remove(thread) {
                close(&turn.prose[at].id, ItemStatus::Completed, out);
            }
        }
    }

    /// Take the failure account `echo` out of the reply it was streamed into
    /// (the rule of `SessionState`'s `drop_echoed_failure_text`): its last
    /// occurrence in the turn's last main-thread text goes, what follows it
    /// stays, and an item with nothing left is retracted. With `continued`
    /// the rest ends a paragraph, for the reply that streams on into it.
    fn cut_echo(&mut self, echo: &str, continued: bool, out: &mut Vec<AgentEvent>) {
        let echo = echo.trim();
        let Some(turn) = self.turn.as_mut().filter(|_| !echo.is_empty()) else {
            return;
        };
        let Some(at) = turn
            .prose
            .iter()
            .rposition(|prose| !prose.reasoning && prose.parent.is_none() && !prose.retracted)
        else {
            return;
        };
        let text = &turn.prose[at].text;
        let Some(start) = text.rfind(echo) else {
            return;
        };
        let before = text[..start].trim_end();
        let after = text[start + echo.len()..].trim_start();
        let rest = match (before.is_empty(), after.is_empty()) {
            (true, _) => after.to_owned(),
            (false, true) => before.to_owned(),
            (false, false) => format!("{before}\n\n{after}"),
        };
        if rest.is_empty() {
            turn.runs.retain(|_, run| *run != at);
            let prose = &mut turn.prose[at];
            prose.retracted = true;
            close(&prose.id, ItemStatus::Retracted, out);
            return;
        }
        turn.prose[at].text = if continued {
            format!("{}\n\n", rest.trim_end())
        } else {
            rest
        };
        let status = if turn.runs.values().any(|run| *run == at) {
            ItemStatus::InProgress
        } else {
            ItemStatus::Completed
        };
        out.push(AgentEvent::ItemUpsert {
            item: turn.item(at, status),
        });
    }

    // --- Plan -------------------------------------------------------------

    fn plan(&mut self, entries: &[PlanEntryInfo], now: DateTime<Utc>, out: &mut Vec<AgentEvent>) {
        if self.turn.is_none() {
            return;
        }
        self.break_run(&None, out);
        let (current, newest) = match self.turn.as_mut() {
            Some(turn) => (turn.plan.take(), turn.newest.as_ref()),
            None => return,
        };
        let id = match current {
            Some(id) if !entries.is_empty() && newest == Some(&id) => id,
            stale => {
                // Something came after it: the plan moves to the end.
                if let Some(id) = stale {
                    close(&id, ItemStatus::Retracted, out);
                }
                if entries.is_empty() {
                    return;
                }
                self.live_id()
            }
        };
        let entries = entries
            .iter()
            .map(|entry| TodoEntry {
                content: entry.content.clone(),
                status: match entry.status.as_str() {
                    "completed" => TodoStatus::Completed,
                    "in_progress" | "inprogress" => TodoStatus::InProgress,
                    _ => TodoStatus::Pending,
                },
            })
            .collect();
        out.push(AgentEvent::ItemUpsert {
            item: Item {
                id: id.clone(),
                turn_id: self.turn_id(),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(now),
                body: ItemBody::Todo { entries },
            },
        });
        self.arrived(&id);
        if let Some(turn) = self.turn.as_mut() {
            turn.plan = Some(id);
        }
    }

    // --- User messages ----------------------------------------------------

    fn user_message(
        &mut self,
        message_id: &str,
        blocks: &[UserMessageBlock],
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        self.break_run(&None, out);
        let turn_id = self.turn_id();
        let repeated = self.prompt.as_ref().filter(|item| op_id(item) == message_id);
        if repeated.is_none() {
            self.steers.clear();
        }
        let id = match (repeated, &turn_id) {
            (Some(item), _) => item.id.clone(),
            // A turn has one prompt; a second one under it has no row to be
            // bound to.
            (None, Some(turn))
                if self.has_id_scheme()
                    && self.prompt.as_ref().is_none_or(|item| item.turn_id != turn_id) =>
            {
                opencode::provisional_user_id(&self.segment, &self.session, turn.as_str())
            }
            _ => self.id(&format!("user:{message_id}")),
        };
        let source = if self.rewritten.as_deref() == Some(message_id) {
            UserMessageSource::Rewritten
        } else {
            UserMessageSource::Prompt
        };
        let item = Item {
            id: id.clone(),
            turn_id,
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(now),
            body: ItemBody::UserMessage {
                source,
                content: user_blocks(blocks),
                op_id: Some(message_id.to_owned()),
            },
        };
        self.prompt = Some(item.clone());
        out.push(AgentEvent::ItemUpsert { item });
        self.arrived(&id);
    }

    /// A note the agent was handed mid-turn is a message in the turn; one
    /// waiting for the agent to ask for it is not. One told again in a later
    /// turn came too late for its own: it is what that turn answers, and moves
    /// there.
    fn steer(&mut self, note: &FeedbackItem, now: DateTime<Utc>, out: &mut Vec<AgentEvent>) {
        let status = match note.status {
            FeedbackStatus::Sent => ItemStatus::InProgress,
            FeedbackStatus::Delivered => ItemStatus::Completed,
            FeedbackStatus::Pending | FeedbackStatus::Failed => return,
        };
        if self.turn.is_none() {
            return;
        }
        let source = match self.steers.get(&note.id) {
            None => UserMessageSource::Steer,
            Some(sent) if sent.turn_id == self.turn_id() => return,
            Some(sent) => {
                close(&sent.id, ItemStatus::Retracted, out);
                UserMessageSource::Prompt
            }
        };
        self.break_run(&None, out);
        let content = match note.blocks.as_deref() {
            Some(blocks) if !blocks.is_empty() => user_blocks(blocks),
            _ => vec![UserBlock::Text {
                text: note.text.clone(),
            }],
        };
        let item = Item {
            id: self.id(&format!("user:{}", note.id)),
            turn_id: self.turn_id(),
            parent_id: None,
            status,
            at: Some(now),
            body: ItemBody::UserMessage {
                source,
                content,
                op_id: Some(note.id.clone()),
            },
        };
        self.arrived(&item.id);
        out.push(AgentEvent::ItemUpsert { item: item.clone() });
        self.steers.insert(note.id.clone(), item);
    }

    // --- Failures and notices ---------------------------------------------

    fn error_event(
        &mut self,
        message: &str,
        code: Option<&str>,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        let by_agent = match code {
            None => true,
            Some(
                "turn_failed_auth_required"
                | "turn_failed_empty"
                | "turn_failed_empty_protocol"
                | "turn_failed_empty_metadata"
                | "turn_failed_unknown"
                // Stop reasons too, but ones the reply shows no trace of.
                | "turn_failed_max_tokens"
                | "turn_failed_context_full",
            ) => false,
            // The other codes are a stop reason or a failed action, told by
            // whoever reports those.
            Some(_) => return,
        };
        let message = message.trim();
        let message = message
            .strip_prefix("ACP protocol error:")
            .map_or(message, str::trim_start);
        let class = match code {
            Some("turn_failed_auth_required") => FailureClass::Auth,
            Some("turn_failed_context_full") => FailureClass::Context,
            _ => FailureClass::Other,
        };
        let mut failure = Failure::new(class, message);
        failure.native_code = code.map(str::to_owned);
        self.turn_error(failure, by_agent, now, out);
    }

    fn failure(
        &mut self,
        record: &SessionFailureRecord,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        // The same merge as `SessionState`: a repeated or older revision is a
        // re-delivery.
        let stale = self
            .failures
            .get(&record.id)
            .is_some_and(|seen| record.revision <= *seen);
        if stale {
            return;
        }
        self.failures.insert(record.id.clone(), record.revision);
        let title = record.title.trim();
        let details = record
            .details
            .as_deref()
            .map(str::trim)
            .filter(|details| !details.is_empty());
        match record.severity.as_str() {
            "error" => {
                if let Some(echo) = record.echo() {
                    self.cut_echo(echo, false, out);
                }
                self.turn_error(recorded_failure(record), true, now, out);
            }
            // An advisory, not a retry of the turn.
            "warning" if record.category == "unknown" => {
                self.notice(NoticeSeverity::Warning, title, details, now, out);
            }
            "warning" if self.turn.is_some() => {
                let message = if title.is_empty() {
                    details.unwrap_or_default()
                } else {
                    title
                };
                self.set_retry(message, None, None, None, out);
            }
            _ => {}
        }
    }

    /// The turn failed. Outside a turn there is nothing it is the end of.
    fn turn_error(
        &mut self,
        failure: Failure,
        by_agent: bool,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        if self.turn.is_none() || failure.message.trim().is_empty() {
            return;
        }
        self.break_run(&None, out);
        let scheme = self.has_id_scheme();
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        // Each attempt's failure stands where it happened.
        let attempt = match &self.going_on {
            Some((going_on, attempt)) if *going_on == turn.id => format!("@{attempt}"),
            _ => String::new(),
        };
        let id = match &turn.error {
            Some(told) if told.by_agent && !by_agent => return,
            Some(told) => told.id.clone(),
            None if scheme => {
                let turn = format!("{}{attempt}", turn.id);
                opencode::provisional_error_id(&self.segment, &self.session, &turn)
            }
            None => self.id(&format!("live:{}:error{attempt}", turn.id)),
        };
        out.push(AgentEvent::ItemUpsert {
            item: Item {
                id: id.clone(),
                turn_id: self.turn_id(),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(now),
                body: ItemBody::Error { failure },
            },
        });
        self.arrived(&id);
        if let Some(turn) = self.turn.as_mut() {
            turn.error = Some(TurnError { id, by_agent });
        }
    }

    fn notice(
        &mut self,
        severity: NoticeSeverity,
        text: &str,
        detail: Option<&str>,
        now: DateTime<Utc>,
        out: &mut Vec<AgentEvent>,
    ) {
        let (text, detail) = match (text.trim(), detail) {
            ("", Some(detail)) => (detail, None),
            (text, detail) => (text, detail),
        };
        if text.is_empty() {
            return;
        }
        let id = self.live_id();
        out.push(AgentEvent::ItemUpsert {
            item: Item {
                id: id.clone(),
                turn_id: self.turn_id(),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(now),
                body: ItemBody::Notice {
                    severity,
                    text: text.to_owned(),
                    detail: detail.and_then(some_text),
                    code: None,
                    params: BTreeMap::new(),
                },
            },
        });
        self.arrived(&id);
    }
}

/// One text or thought delta.
struct Chunk<'a> {
    reasoning: bool,
    text: &'a str,
    /// The call of the sub-agent it is from.
    parent: Option<&'a str>,
    message: Option<&'a str>,
}

fn close(id: &ItemId, status: ItemStatus, out: &mut Vec<AgentEvent>) {
    out.push(AgentEvent::ItemClose {
        item_id: id.clone(),
        status,
    });
}

fn patch(patch: SessionPatch, out: &mut Vec<AgentEvent>) {
    out.push(AgentEvent::SessionPatch {
        patch: Box::new(patch),
    });
}

fn some_text(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

fn op_id(item: &Item) -> &str {
    match &item.body {
        ItemBody::UserMessage {
            op_id: Some(op_id), ..
        } => op_id,
        _ => "",
    }
}

fn user_blocks(blocks: &[UserMessageBlock]) -> Vec<UserBlock> {
    blocks
        .iter()
        .map(|block| match block {
            UserMessageBlock::Text { text } => UserBlock::Text { text: text.clone() },
            UserMessageBlock::Image { data, mime_type } => UserBlock::Image {
                data: data.clone(),
                mime_type: mime_type.clone(),
                uri: None,
            },
        })
        .collect()
}

/// The failure a terminal `record` of the agent's stands for.
pub(crate) fn recorded_failure(record: &SessionFailureRecord) -> Failure {
    let title = record.title.trim();
    let details = record
        .details
        .as_deref()
        .map(str::trim)
        .filter(|details| !details.is_empty());
    let message = match (title, details) {
        ("", Some(details)) => details,
        ("", None) => "The agent reported a failure without saying what went wrong.",
        (title, _) => title,
    };
    let mut failure = Failure::new(failure_class(&record.category), message);
    // A rejection codeg read off a standard error code names it.
    if let Some((class, code)) = crate::acp::connection::rejection_record_class(&record.id) {
        failure.class = class;
        failure.native_code = Some(code);
    }
    failure.retryable = record.actions.iter().any(|action| action == "retry");
    failure
}

/// A failure record's category (`connection|access|limit|request|service|
/// unknown`).
fn failure_class(category: &str) -> FailureClass {
    match category {
        "connection" => FailureClass::Transport,
        "access" => FailureClass::Auth,
        "limit" => FailureClass::UsageLimit,
        "request" => FailureClass::Request,
        _ => FailureClass::Other,
    }
}
