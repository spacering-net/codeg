//! The mapper against the old live snapshot: the same `AcpEvent`s go through
//! `SessionState` and through [`ItemMapper`] + `Transcript`, and both must
//! show the same text, tools, statuses, plan and failure in the same order.
//! The sequences are what the dialect tests in `connection/tests/**` and
//! `session_state/tests.rs` produce for each agent.

use codeg_protocol::agent::{
    BackgroundTaskKind, OptionCategory, OptionKind, StopReason, SubagentProgress, ToolCall,
    ToolCanonical, TurnOrigin,
};
use serde_json::{json, Value};

use super::*;
use crate::acp::session_state::{
    LiveContentBlock, SessionState, ToolCallOutput, ToolCallStatus, Transcript,
};
use crate::acp::types::{
    AsyncTaskDelta, BackgroundOutstandingTask, BackgroundSettledInfo, DelegationResultSummary,
    SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectInfo,
    SessionConfigSelectOptionInfo, SessionModeInfo, SessionModeStateInfo, SessionNotice,
    ToolCallImageInfo,
};
use crate::models::message::{ContentBlock, MessageTurn, TurnRole};

const SESSION: &str = "ses_e8267c824ffe6NWsy77YDestM5";

/// One connection, seen both ways.
struct Live {
    old: SessionState,
    mapper: ItemMapper,
    transcript: Transcript,
    turn: Option<TurnId>,
    seq: u64,
    now: DateTime<Utc>,
    /// What the mapper sent last.
    last: Vec<AgentEvent>,
}

impl Live {
    fn new(kind: AgentType) -> Self {
        let mut live = Self {
            old: SessionState::new("conn".into(), kind, None, "win".into(), None),
            mapper: ItemMapper::new(kind, "seg"),
            transcript: Transcript::new(),
            turn: None,
            seq: 0,
            now: DateTime::from_timestamp(1_766_500_000, 0).unwrap(),
            last: Vec::new(),
        };
        live.send(AcpEvent::SessionStarted {
            session_id: SESSION.into(),
        });
        live
    }

    /// A turn as the TurnController opens it.
    fn begin(&mut self, turn: &str) {
        let turn = TurnId::new(turn);
        self.apply(AgentEvent::TurnStarted {
            turn_id: turn.clone(),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        });
        self.turn = Some(turn);
        self.old.turn_in_flight = true;
        self.send(AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        });
    }

    fn in_turn(kind: AgentType) -> Self {
        let mut live = Self::new(kind);
        live.begin("t1");
        live
    }

    fn send(&mut self, event: AcpEvent) {
        self.old.apply_event(&event);
        self.last = self.mapper.map(&event, self.turn.as_ref(), self.now);
        for event in self.last.clone() {
            self.apply(event);
        }
    }

    fn send_all(&mut self, events: impl IntoIterator<Item = AcpEvent>) {
        for event in events {
            self.send(event);
        }
    }

    fn apply(&mut self, event: AgentEvent) {
        self.seq += 1;
        self.transcript.apply_event(self.seq, &event, self.now);
        for item in self.transcript.items() {
            assert!(!self.transcript.needs_resync(&item.id), "{event:?}");
        }
    }

    /// The turn ends the way the agent reports it, then the controller's way.
    fn end(&mut self, stop_reason: &str) {
        self.send(AcpEvent::TurnComplete {
            origin: TurnCompletionOrigin::Prompt,
            agents_at_work: false,
            failure: None,
            session_id: SESSION.into(),
            stop_reason: stop_reason.into(),
            agent_type: String::new(),
        });
        let turn_id = self.turn.take().expect("a turn runs");
        self.apply(AgentEvent::TurnCompleted {
            turn_id,
            attempt: 1,
            origin: TurnOrigin::Prompt,
            stop_reason: if stop_reason == "cancelled" {
                StopReason::Cancelled
            } else {
                StopReason::EndTurn
            },
            failure: None,
        });
        self.old.turn_in_flight = false;
    }

    #[track_caller]
    fn call(&self, native: &str) -> (&Item, &ToolCall) {
        let id = self.mapper.tool_call_item_id(native);
        let item = self.transcript.item(&id).expect("the call's item");
        match &item.body {
            ItemBody::ToolCall(call) => (item, call),
            other => panic!("{native} is no tool call: {other:?}"),
        }
    }

    fn bodies(&self) -> Vec<&ItemBody> {
        self.transcript.items().map(|item| &item.body).collect()
    }

    /// The main thread's text items.
    fn texts(&self) -> Vec<&str> {
        self.transcript
            .items()
            .filter(|item| item.parent_id.is_none())
            .filter_map(|item| match &item.body {
                ItemBody::AssistantText { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[track_caller]
    fn error(&self) -> &Failure {
        let mut errors = self.transcript.items().filter_map(|item| match &item.body {
            ItemBody::Error { failure } => Some(failure),
            _ => None,
        });
        let error = errors.next().expect("an error item");
        assert!(errors.next().is_none(), "one error per turn");
        error
    }

    /// Both views show the same turn.
    #[track_caller]
    fn assert_same(&self) {
        assert_eq!(new_view(&self.transcript), old_view(&self.old));
    }
}

/// What a view shows, thread by thread: rows of the main thread, then of each
/// sub-agent.
#[derive(Debug, Default, PartialEq)]
struct View {
    threads: std::collections::BTreeMap<String, Vec<Row>>,
    error: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Row {
    Text(String),
    Thought(String),
    Tool {
        id: String,
        title: String,
        status: &'static str,
        input: Option<Value>,
        output: Option<Value>,
    },
    Plan(Vec<(String, String)>),
}

impl View {
    fn push(&mut self, thread: Option<&str>, row: Row) {
        let thread = thread.unwrap_or_default().to_owned();
        let rows = self.threads.entry(thread).or_default();
        match (rows.last_mut(), &row) {
            (Some(Row::Text(sofar)), Row::Text(more))
            | (Some(Row::Thought(sofar)), Row::Thought(more)) => sofar.push_str(more),
            _ => rows.push(row),
        }
    }
}

fn json_or_text(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

fn old_view(state: &SessionState) -> View {
    let mut view = View::default();
    let Some(live) = state.live_message.as_ref() else {
        return view;
    };
    view.error.clone_from(&live.turn_error);
    for block in &live.content {
        match block {
            LiveContentBlock::Text {
                text,
                parent_tool_use_id,
            } => view.push(parent_tool_use_id.as_deref(), Row::Text(text.clone())),
            LiveContentBlock::Thinking {
                text,
                parent_tool_use_id,
            } => view.push(parent_tool_use_id.as_deref(), Row::Thought(text.clone())),
            LiveContentBlock::ToolCallRef { tool_call_id } => {
                let call = &state.active_tool_calls[tool_call_id];
                let parent = call.meta.as_ref().and_then(|meta| {
                    meta["claudeCode"]["parentToolUseId"]
                        .as_str()
                        .or(meta["codeg.parentToolCallId"].as_str())
                });
                view.push(
                    parent,
                    Row::Tool {
                        id: tool_call_id.clone(),
                        title: call.label.clone(),
                        status: match call.status {
                            ToolCallStatus::Pending | ToolCallStatus::InProgress => "open",
                            ToolCallStatus::Completed => "completed",
                            ToolCallStatus::Failed => "failed",
                        },
                        input: call.input.clone(),
                        output: match &call.output {
                            Some(ToolCallOutput::Text { content }) => {
                                Some(Value::String(content.clone()))
                            }
                            Some(ToolCallOutput::Error { message }) => {
                                Some(json!({ "error": message }))
                            }
                            Some(ToolCallOutput::Json { value }) => Some(value.clone()),
                            None => call.content.as_deref().map(json_or_text),
                        },
                    },
                );
            }
            LiveContentBlock::Plan { entries } => view.push(
                None,
                Row::Plan(
                    entries
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|entry| {
                            let field = |key: &str| entry[key].as_str().unwrap_or_default();
                            (field("content").to_owned(), field("status").to_owned())
                        })
                        .collect(),
                ),
            ),
        }
    }
    view
}

fn new_view(transcript: &Transcript) -> View {
    let native = |id: &ItemId| match &transcript.item(id).expect("a parent").body {
        ItemBody::ToolCall(call) => codeg_history::history_events::native_call_id(call)
            .expect("a native id")
            .to_owned(),
        other => panic!("nested under {other:?}"),
    };
    let mut view = View::default();
    for item in transcript.items() {
        let thread = item.parent_id.as_ref().map(native);
        let row = match &item.body {
            ItemBody::AssistantText { text } => Row::Text(text.clone()),
            ItemBody::Reasoning { text } => Row::Thought(text.clone()),
            ItemBody::ToolCall(call) => Row::Tool {
                id: native(&item.id),
                title: call.title.clone().unwrap_or_default(),
                status: match item.status {
                    ItemStatus::Pending | ItemStatus::InProgress => "open",
                    ItemStatus::Failed => "failed",
                    _ => "completed",
                },
                input: call.input.clone(),
                output: call.output.as_deref().map(json_or_text),
            },
            ItemBody::Todo { entries } => Row::Plan(
                entries
                    .iter()
                    .map(|entry| {
                        let status = match entry.status {
                            TodoStatus::Pending => "pending",
                            TodoStatus::InProgress => "in_progress",
                            TodoStatus::Completed => "completed",
                        };
                        (entry.content.clone(), status.to_owned())
                    })
                    .collect(),
            ),
            ItemBody::Error { failure } => {
                view.error = Some(failure.message.clone());
                continue;
            }
            // Beside the live message in the old view.
            ItemBody::UserMessage { .. }
            | ItemBody::Notice { .. }
            | ItemBody::Subagent { .. }
            | ItemBody::BackgroundTask { .. }
            | ItemBody::Delegation { .. } => continue,
            other => panic!("not in the old view: {other:?}"),
        };
        view.push(thread.as_deref(), row);
    }
    view
}

// --- Events -----------------------------------------------------------------

fn text(text: &str) -> AcpEvent {
    AcpEvent::ContentDelta {
        text: text.into(),
        parent_tool_use_id: None,
        message_id: None,
    }
}

fn thought(text: &str) -> AcpEvent {
    AcpEvent::Thinking {
        text: text.into(),
        parent_tool_use_id: None,
        message_id: None,
    }
}

/// `event`'s chunk as part of the message `id`, from the sub-agent `parent`.
fn chunk_of(event: AcpEvent, id: &str, parent: Option<&str>) -> AcpEvent {
    let parent_tool_use_id = parent.map(str::to_owned);
    let message_id = Some(id.to_owned());
    match event {
        AcpEvent::ContentDelta { text, .. } => AcpEvent::ContentDelta {
            text,
            parent_tool_use_id,
            message_id,
        },
        AcpEvent::Thinking { text, .. } => AcpEvent::Thinking {
            text,
            parent_tool_use_id,
            message_id,
        },
        other => other,
    }
}

/// An opening frame. `fields` are the event's optional ones, by name.
fn tool(id: &str, title: &str, kind: &str, status: &str, fields: Value) -> AcpEvent {
    AcpEvent::ToolCall {
        tool_call_id: id.into(),
        title: title.into(),
        kind: kind.into(),
        status: status.into(),
        content: string(&fields, "content"),
        raw_input: input(&fields),
        raw_output: string(&fields, "output"),
        locations: field(&fields, "locations"),
        meta: field(&fields, "meta"),
        images: None,
    }
}

fn update(id: &str, fields: Value) -> AcpEvent {
    AcpEvent::ToolCallUpdate {
        tool_call_id: id.into(),
        title: string(&fields, "title"),
        status: string(&fields, "status"),
        content: string(&fields, "content"),
        raw_input: input(&fields),
        raw_output: string(&fields, "output"),
        raw_output_append: fields.get("append").and_then(Value::as_bool),
        locations: field(&fields, "locations"),
        meta: field(&fields, "meta"),
        images: None,
    }
}

fn field(fields: &Value, key: &str) -> Option<Value> {
    fields.get(key).cloned()
}

fn string(fields: &Value, key: &str) -> Option<String> {
    fields.get(key)?.as_str().map(str::to_owned)
}

/// `input` as the connection sends it: JSON text, or a piece of it.
fn input(fields: &Value) -> Option<String> {
    Some(match fields.get("input")? {
        Value::String(piece) => piece.clone(),
        whole => whole.to_string(),
    })
}

fn plan(entries: &[(&str, &str)]) -> AcpEvent {
    AcpEvent::PlanUpdate {
        entries: entries
            .iter()
            .map(|(content, status)| PlanEntryInfo {
                content: (*content).into(),
                priority: "medium".into(),
                status: (*status).into(),
            })
            .collect(),
    }
}

fn failure_record(id: &str, revision: u64, severity: &str, title: &str) -> SessionFailureRecord {
    SessionFailureRecord {
        id: id.into(),
        revision,
        category: "service".into(),
        severity: severity.into(),
        title: title.into(),
        details: None,
        actions: Vec::new(),
        resolved: false,
        echoed_in_reply: false,
        echoed_text: None,
    }
}

fn retrying(message: &str, echoed_in_reply: bool) -> AcpEvent {
    AcpEvent::TurnRetrying {
        message: message.into(),
        error_status: Some(404),
        attempt: Some(1),
        max_retries: Some(3),
        retry_delay_ms: Some(1_500),
        echoed_in_reply,
        echoed_text: None,
    }
}

fn error(message: &str, code: Option<&str>) -> AcpEvent {
    AcpEvent::Error {
        message: message.into(),
        agent_type: "x".into(),
        code: code.map(str::to_owned),
        details: None,
        terminal: false,
    }
}

fn activity(
    tasks: Vec<BackgroundOutstandingTask>,
    settled: Vec<BackgroundSettledInfo>,
    turns: Vec<MessageTurn>,
) -> AcpEvent {
    AcpEvent::BackgroundActivity {
        session_id: SESSION.into(),
        turns,
        outstanding: tasks.len() as u32,
        outstanding_tasks: tasks,
        settled,
        watermark: 0,
    }
}

fn child_task(task_id: &str, call: &str) -> BackgroundOutstandingTask {
    BackgroundOutstandingTask {
        task_id: task_id.into(),
        kind: crate::acp::types::BackgroundTaskKind::Agent,
        tool_use_id: Some(call.into()),
        description: Some("Explore".into()),
        started_at_ms: 1_766_500_000_000,
    }
}

fn settled(task_id: &str, call: &str, status: &str, result: &str) -> BackgroundSettledInfo {
    BackgroundSettledInfo {
        task_id: task_id.into(),
        status: status.into(),
        summary: None,
        tool_use_id: Some(call.into()),
        result: Some(result.into()),
        interim: false,
    }
}

// --- Per agent --------------------------------------------------------------

/// The capture of `connection/tests/opencode.rs`: a step with a tool, then a
/// sub-agent whose frames come on the parent's session.
#[test]
fn opencode_turn_with_a_subagent() {
    const CHILD: &str = "ses_e8267be71ffeC80gJzN200uuKr";
    const LAUNCH: &str = "call_main_9_11";
    let child_call = format!("{CHILD}:call_sub_0_12");
    let child_meta = json!({
        "codeg.parentToolCallId": LAUNCH,
        "opencode": {"toolName": "read"},
    });
    let mut live = Live::in_turn(AgentType::OpenCode);
    live.send(AcpEvent::UserMessage {
        message_id: "send-1".into(),
        blocks: vec![UserMessageBlock::Text { text: "go".into() }],
        origin: None,
    });
    live.send_all([
        chunk_of(thought("Let me "), "msg_1:reasoning:0", None),
        chunk_of(thought("look."), "msg_1:reasoning:0", None),
        chunk_of(text("Reading"), "msg_1", None),
        chunk_of(text(" it."), "msg_1", None),
        tool(
            "call_1",
            "glob",
            "search",
            "pending",
            json!({"input": {}, "meta": {"opencode": {"toolName": "glob"}}}),
        ),
        update("call_1", json!({"status": "inprogress", "input": {"pattern": "*.txt"}})),
        update("call_1", json!({"status": "completed", "content": "hello.txt"})),
        tool(
            LAUNCH,
            "subagent",
            "think",
            "pending",
            json!({"input": {}, "meta": {"opencode": {"toolName": "subagent"}}}),
        ),
        update(
            LAUNCH,
            json!({"title": "agent", "status": "inprogress", "input": {
                "agent": "general", "description": "Probe child task",
                "prompt": "Read hello.txt and report.", "subagent_type": "general",
            }}),
        ),
        chunk_of(thought("Child thinking."), "msg_c1:reasoning:0", Some(LAUNCH)),
        tool(&child_call, "read", "read", "pending", json!({"input": {}, "meta": child_meta})),
        update(
            &child_call,
            json!({
                "status": "inprogress", "input": {"path": "hello.txt"}, "meta": child_meta,
                "locations": [{"path": "/w/hello.txt", "line": 3}],
            }),
        ),
        update(
            &child_call,
            json!({
                "status": "completed", "meta": child_meta,
                "output": r#"{"start_line":1,"content":"hello world"}"#,
            }),
        ),
        chunk_of(text("Child report: hello.txt read."), "msg_c2", Some(LAUNCH)),
        update(
            LAUNCH,
            json!({
                "title": "agent", "status": "completed", "output": "Child report: hello.txt read.",
            }),
        ),
        chunk_of(text("Done."), "msg_2", None),
    ]);
    live.assert_same();

    // The scheme's ids, equal to history's.
    let id = |reference| opencode::live_id("seg", SESSION, reference);
    let ids: Vec<&ItemId> = live.transcript.items().map(|item| &item.id).collect();
    assert_eq!(*ids[0], opencode::provisional_user_id("seg", SESSION, "t1"));
    assert_eq!(
        *ids[1],
        id(opencode::LiveRef::AgentThought {
            message_id: "msg_1:reasoning:0"
        })
    );
    assert_eq!(*ids[2], id(opencode::LiveRef::AgentText { message_id: "msg_1" }));
    assert_eq!(
        live.call(&child_call).0.id,
        opencode::live_id(
            "seg",
            CHILD,
            opencode::LiveRef::ToolCall {
                tool_call_id: &child_call
            }
        )
    );
    // `{pattern}` alone would read as a content search.
    assert_eq!(live.call("call_1").1.canonical, ToolCanonical::Glob);
    assert_eq!(live.call(LAUNCH).1.canonical, ToolCanonical::Subagent);
    let (child, call) = live.call(&child_call);
    assert_eq!(child.parent_id.as_ref(), Some(&live.call(LAUNCH).0.id));
    assert_eq!(call.canonical, ToolCanonical::Read);
    assert_eq!(call.locations[0].line, Some(3));

    live.end("end_turn");
    assert!(live
        .transcript
        .items()
        .all(|item| item.status == ItemStatus::Completed));
    // A failed turn's error is rebound by the same id scheme.
    live.begin("t2");
    live.send(error("ACP protocol error: Internal error", None));
    let last = live.transcript.items().last().unwrap();
    assert_eq!(last.id, opencode::provisional_error_id("seg", SESSION, "t2"));
    assert_eq!(live.error().message, "Internal error");
}

/// Text after a tool call of the same OpenCode message continues that
/// message's item, as its row has one text.
#[test]
fn an_extensions_answer_shows_on_its_call() {
    let answered = |call: &str, origin: &str| AcpEvent::ToolApproval {
        approval: ToolApprovalInfo {
            tool_call_id: call.into(),
            option_kind: "allow_once".into(),
            option_name: "Yes · acme.guard: reads only".into(),
            origin: origin.into(),
            decided_at: DateTime::from_timestamp(1_766_500_001, 0).unwrap(),
        },
    };
    let runs = |id: &str| tool(id, "ls", "execute", "in_progress", json!({}));
    let mut live = Live::in_turn(AgentType::Cline);
    // The call shows already, or comes after.
    live.send(runs("c1"));
    live.send(answered("c1", "extension"));
    live.send(answered("c2", "extension"));
    live.send(runs("c2"));
    for native in ["c1", "c2"] {
        live.send(update(native, json!({ "status": "completed", "output": "a.txt" })));
        let (item, call) = live.call(native);
        assert_eq!(item.status, ItemStatus::Completed);
        assert_eq!(call.output.as_deref(), Some("a.txt"));
        let approval = call.approval.as_ref().expect("the answer");
        assert_eq!(approval.label.as_deref(), Some("Yes · acme.guard: reads only"));
        assert!(matches!(approval.origin, Some(AnswerOrigin::Extension { .. })));
    }
    // The user's is on the call by its request.
    live.send(runs("c3"));
    live.send(answered("c3", "user"));
    assert_eq!(live.call("c3").1.approval, None);
    // One about a call that never shows is told by itself.
    live.send(answered("c4", "extension"));
    live.end("end_turn");
    let told = |live: &Live| {
        let notices = live.transcript.items().filter_map(|item| match &item.body {
            ItemBody::Notice { detail, .. } => detail.clone(),
            _ => None,
        });
        notices.collect::<Vec<_>>()
    };
    assert_eq!(told(&live), ["Yes · acme.guard: reads only"]);
    // Between turns, as a sub-agent works on: at once, and not again in the
    // next turn.
    live.send(answered("c5", "extension"));
    assert_eq!(told(&live).len(), 2);
    live.begin("t2");
    live.end("end_turn");
    assert_eq!(told(&live).len(), 2);
}

#[test]
fn an_opencode_message_has_one_text_item() {
    let mut live = Live::in_turn(AgentType::OpenCode);
    live.send_all([
        chunk_of(text("héllo "), "msg_1", None),
        tool("c", "bash", "execute", "completed", json!({"input": {"command": "ls"}})),
        chunk_of(text("wörld"), "msg_1", None),
        chunk_of(text("!"), "msg_1", None),
    ]);
    assert_eq!(live.texts(), ["héllo wörld!"]);
}

/// What GitHub Copilot's log calls a reply and a call is what they are called
/// live, a sub-agent's among them.
#[test]
fn a_copilot_reply_has_the_id_its_log_gives_it() {
    let mut live = Live::in_turn(AgentType::Copilot);
    let launch = json!({"subagent_type": "explore", "prompt": "look"});
    live.send_all([
        chunk_of(thought("Hm."), "m1", None),
        chunk_of(text("Look"), "m1", None),
        chunk_of(text("ing."), "m1", None),
        tool("c1", "agent", "other", "pending", json!({ "input": launch })),
        chunk_of(text("Found it."), "m2", Some("c1")),
        update("c1", json!({"status": "completed", "output": "Found it."})),
        chunk_of(text("Done."), "m3", None),
    ]);
    live.assert_same();
    let ids: Vec<&ItemId> = live.transcript.items().map(|item| &item.id).collect();
    let prose = |message, reasoning| CopilotIds::prose("seg", SESSION, message, reasoning);
    for id in [
        prose("m1", true),
        prose("m1", false),
        CopilotIds::call("seg", SESSION, "c1"),
        prose("m2", false),
        prose("m3", false),
    ] {
        assert!(ids.contains(&&id), "{id} is not in {ids:?}");
    }
    assert_eq!(live.texts(), ["Looking.", "Done."]);
}

/// The failure account agy streams as reply text goes when the turn is
/// continued past it, and the continued reply reads on.
#[test]
fn antigravity_retry_cuts_the_echoed_failure() {
    const FAILED: &str = "Error: NOT_FOUND (code 404)";
    let mut live = Live::in_turn(AgentType::Antigravity);
    live.send_all([
        text("Looking at it."),
        text("\n\nError: NOT_FOUND (code 404)\n"),
        retrying(FAILED, true),
    ]);
    assert_eq!(live.texts(), ["Looking at it.\n\n"]);
    let retry = live.transcript.session().retry.clone().expect("a retry");
    assert_eq!(retry.attempt, Some(1));
    assert_eq!(retry.max_attempts, Some(3));
    assert_eq!(retry.next_at, Some(live.now + chrono::Duration::milliseconds(1_500)));
    assert_eq!(retry.message.as_deref(), Some(FAILED));

    live.send(text("done"));
    assert_eq!(live.transcript.session().retry, None);
    live.assert_same();
    assert_eq!(live.texts(), ["Looking at it.\n\ndone"]);

    // The failure that ends the turn: its chunk goes, the citation after it
    // stays, and the turn tells it once.
    let mut record = failure_record("antigravity:s:7", 1, "error", "NOT_FOUND");
    record.echoed_in_reply = true;
    record.echoed_text = Some(FAILED.into());
    live.send(tool("c", "ls", "execute", "completed", json!({"input": {"command": "ls"}})));
    live.send(text(&format!("{FAILED}\n\nSources: a.rs")));
    live.send(AcpEvent::SessionFailure {
        record: record.clone(),
    });
    live.assert_same();
    assert_eq!(live.texts(), ["Looking at it.\n\ndone", "Sources: a.rs"]);
    assert_eq!(live.error().message, "NOT_FOUND");
    // Re-delivered: nothing changes.
    live.send(AcpEvent::SessionFailure { record });
    assert!(live.last.is_empty());
}

/// A reply that was nothing but the failure leaves no text at all.
#[test]
fn antigravity_reply_of_only_a_failure_is_retracted() {
    let mut live = Live::in_turn(AgentType::Antigravity);
    let mut record = failure_record("antigravity:s:1", 1, "error", "refused");
    record.category = "access".into();
    record.echoed_in_reply = true;
    live.send_all([text("refused\n"), AcpEvent::SessionFailure { record }]);
    live.assert_same();
    assert!(live.texts().is_empty());
    assert_eq!(live.error().class, FailureClass::Auth);
}

/// A prompt rejected with one of ACP's error codes: the record codeg makes of
/// it says which class it is, where its category has no word for it.
#[test]
fn a_standard_rejection_keeps_its_class() {
    for (code, category, class) in [
        ("-32003", "limit", FailureClass::UsageLimit),
        ("-32004", "service", FailureClass::Overloaded),
    ] {
        let mut live = Live::in_turn(AgentType::OpenClaw);
        let mut record = failure_record(&format!("acp-error:{code}:s1:7"), 1, "error", "No.");
        record.category = category.into();
        live.send(AcpEvent::SessionFailure { record });
        assert_eq!(live.error().class, class);
        assert_eq!(live.error().native_code.as_deref(), Some(code));
    }
    // An agent's own record keeps the class of its category.
    let mut live = Live::in_turn(AgentType::OpenClaw);
    live.send(AcpEvent::SessionFailure {
        record: failure_record("turn-7:error", 1, "error", "No."),
    });
    assert_eq!(live.error().class, FailureClass::Other);
    assert_eq!(live.error().native_code, None);
}

/// An answered question's card: the connection drops agy's trailing frames
/// before they become events (`antigravity_answered_elicitations`), so the
/// answer stands.
#[test]
fn antigravity_answered_question() {
    let mut live = Live::in_turn(AgentType::Antigravity);
    live.send_all([
        tool(
            "tc-1",
            "Run ask_question",
            "other",
            "inprogress",
            json!({"input": {"questions": [{"question": "  Deploy now?  "}]}}),
        ),
        update("tc-1", json!({"status": "pending"})),
        update(
            "tc-1",
            json!({
                "title": "ask_question", "status": "completed",
                "input": {"questions": [{"question": "Deploy now?"}]},
                "output": r#"{"answers":[{"question":"Deploy now?"}],"declined":false}"#,
            }),
        ),
    ]);
    live.assert_same();
    let (item, call) = live.call("tc-1");
    assert_eq!(item.status, ItemStatus::Completed);
    assert_eq!(call.canonical, ToolCanonical::Question);
}

/// `/compact` on agy: the card is a compaction, not a tool call.
#[test]
fn antigravity_compaction_is_its_own_frame() {
    let mut live = Live::in_turn(AgentType::Antigravity);
    live.send(tool(
        "antigravity:s:1:compaction",
        "Context compaction",
        "other",
        "completed",
        json!({"meta": {"contextCompaction": {"version": 1}}}),
    ));
    let bodies = live.bodies();
    let [ItemBody::Unmodelled { frame, payload, truncated: false }] = bodies.as_slice() else {
        panic!("{bodies:?}");
    };
    assert_eq!(frame, "context_compaction");
    assert_eq!(
        payload.as_ref().unwrap()["meta"]["contextCompaction"]["version"],
        1
    );
}

/// A streamed compaction summary grows in the payload, and one over the cap
/// leaves the frame alone.
#[test]
fn a_compaction_summary_streams_into_the_payload() {
    let meta = json!({"contextCompaction": true, "codeg.compactionSummary": true});
    let mut live = Live::in_turn(AgentType::OpenCode);
    live.send_all([
        update(
            "cmp",
            json!({"title": "Context compaction", "status": "inprogress", "meta": meta}),
        ),
        update("cmp", json!({"output": "Did ", "append": true})),
        update("cmp", json!({"output": "this.", "append": true, "status": "completed"})),
    ]);
    let bodies = live.bodies();
    let [ItemBody::Unmodelled { payload: Some(payload), .. }] = bodies.as_slice() else {
        panic!("{bodies:?}");
    };
    assert_eq!(payload["output"], "Did this.");

    live.send(update("cmp", json!({"output": "x".repeat(20_000)})));
    let bodies = live.bodies();
    assert!(matches!(
        bodies.as_slice(),
        [ItemBody::Unmodelled { payload: None, truncated: true, .. }]
    ));
}

/// agy's sub-agent: the launch settles with an ack, names its child, and the
/// child's report turns up after the turn, out of its store.
#[test]
fn antigravity_subagent_reports_after_the_turn() {
    const LAUNCH: &str = "call_4151712681099565128";
    const CHILD: &str = "d7ec694e-3ab4-4496-865b-a202a88d0eac";
    let input = json!({
        "description": "File Researcher", "prompt": "List the files",
        "subagent_type": "research", "model": "flash",
    });
    let child_call = format!("{CHILD}:call_12757491812022625554");
    let child_meta = json!({"codeg.parentToolCallId": LAUNCH});
    let mut live = Live::in_turn(AgentType::Antigravity);
    live.send_all([
        tool(
            LAUNCH,
            "agent",
            "other",
            "inprogress",
            json!({"input": input, "meta": {"antigravitySubagent": {}}}),
        ),
        update(
            LAUNCH,
            json!({
                "title": "agent", "status": "completed",
                "output": crate::parsers::antigravity::SUBAGENT_LAUNCH_ACK,
                "meta": {"antigravitySubagent": {"childSessionId": CHILD}},
            }),
        ),
        activity(vec![child_task(CHILD, LAUNCH)], Vec::new(), Vec::new()),
        tool(
            &child_call,
            "ls -la",
            "execute",
            "pending",
            json!({"input": {"command": "ls -la"}, "meta": child_meta}),
        ),
        update(
            &child_call,
            json!({
                "status": "completed", "meta": child_meta,
                "output": r#"{"output":"README.md\nmain.py\n","exit_code":0}"#,
            }),
        ),
        text("Launched."),
    ]);
    live.assert_same();
    assert_eq!(live.call(&child_call).1.exit_code, Some(0));
    assert_eq!(live.call(&child_call).1.name, "bash");
    let subagent = live.call(LAUNCH).1.subagent_ref.clone().expect("a sub-agent");
    let status = |live: &Live| live.transcript.item(&subagent).unwrap().status;
    assert!(matches!(
        &live.transcript.item(&subagent).unwrap().body,
        ItemBody::Subagent { child_session_id: Some(child), title: Some(title), agent: Some(agent), .. }
            if child == CHILD && title == "File Researcher" && agent == "research"
    ));

    // The child runs on past the turn, and past the next one's start.
    live.end("end_turn");
    assert_eq!(status(&live), ItemStatus::InProgress);
    live.begin("t2");
    live.end("end_turn");
    assert_eq!(status(&live), ItemStatus::InProgress);
    assert!(live.transcript.has_active_background_work(live.now));

    live.send(activity(
        Vec::new(),
        vec![settled(CHILD, LAUNCH, "completed", "Two files.")],
        vec![MessageTurn {
            id: "agy-bg-1".into(),
            role: TurnRole::Assistant,
            blocks: vec![ContentBlock::Text {
                text: "The sub-agent found two files.".into(),
            }],
            timestamp: live.now,
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
            send_id: None,
            extension_appended: Vec::new(),
        }],
    ));
    assert_eq!(status(&live), ItemStatus::Completed);
    assert!(!live.transcript.has_active_background_work(live.now));
    let output = live.call(LAUNCH).1.output.clone().unwrap();
    let marker = output.strip_prefix(crate::parsers::claude::BACKGROUND_TASK_MARKER);
    let marker: Value = serde_json::from_str(marker.expect("the lifecycle marker")).unwrap();
    assert_eq!(marker["result"], "Two files.");
    assert_eq!(marker["status"], "completed");
    // The turn agy ran on its own, which no frame carried.
    assert_eq!(live.texts().last(), Some(&"The sub-agent found two files."));
}

/// Cursor: MCP calls that never say their name, `_toolName`, an edit whose
/// input is its diff.
#[test]
fn cursor_tools() {
    let mut live = Live::in_turn(AgentType::Cursor);
    let edit = json!({"file_path": "/w/a.rs", "old_string": "a", "new_string": "b"});
    live.send_all([
        text("Working"),
        tool("mcp", "MCP: tool", "other", "pending", json!({"input": {}})),
        tool(
            "task",
            "Task: Subagent task",
            "other",
            "pending",
            json!({"input": {"_toolName": "task"}}),
        ),
        tool("edit", "Edit a.rs", "edit", "inprogress", json!({"input": edit})),
        update("edit", json!({"status": "completed"})),
        tool("sh", "`ls`", "execute", "pending", json!({"input": {"command": "ls"}})),
        update("sh", json!({"status": "failed", "output": r#"{"exitCode":1,"stderr":"no"}"#})),
        tool(
            "query",
            "docs",
            "other",
            "pending",
            json!({"input": {
                "providerIdentifier": "codeg-mcp", "toolName": "task_progress", "args": {},
            }}),
        ),
        text("Done"),
    ]);
    live.assert_same();
    assert_eq!(live.call("mcp").1.canonical, ToolCanonical::Other);
    assert_eq!(live.call("task").1.canonical, ToolCanonical::Subagent);
    assert_eq!(live.call("edit").1.canonical, ToolCanonical::Edit);
    assert_eq!(live.call("sh").1.canonical, ToolCanonical::Shell);
    assert_eq!(live.call("query").1.canonical, ToolCanonical::Codeg);

    // The broker claims the nameless call.
    live.send(update(
        "mcp",
        json!({"meta": {"codeg.delegation": {"task_id": "d1", "status": "running"}}}),
    ));
    live.send(AcpEvent::DelegationStarted {
        parent_connection_id: "conn".into(),
        parent_tool_use_id: "mcp".into(),
        child_connection_id: "child".into(),
        child_conversation_id: 42,
        agent_type: AgentType::Codex,
        task_preview: "Build it".into(),
        task_id: "d1".into(),
        assistant_id: None,
        assistant_name: None,
        bot_uid: None,
    });
    live.assert_same();
    let (item, call) = live.call("mcp");
    assert_eq!(call.name, "delegate_to_agent");
    let id = ItemId::new(format!("{}:delegation", item.id));
    let delegation = live.transcript.item(&id).unwrap().clone();
    assert_eq!(delegation.parent_id.as_ref(), Some(&item.id));
    assert!(matches!(
        &delegation.body,
        ItemBody::Delegation { task_id, child_conversation_id: Some(42), agent: Some(agent), .. }
            if task_id == "d1" && agent.kind() == AgentType::Codex
    ));
    // It outlives the turn, and its end is its own.
    live.end("end_turn");
    assert_eq!(
        live.transcript.item(&id).unwrap().status,
        ItemStatus::InProgress
    );
    live.send(AcpEvent::DelegationCompleted {
        parent_connection_id: "conn".into(),
        parent_tool_use_id: "mcp".into(),
        child_connection_id: "child".into(),
        child_conversation_id: 42,
        agent_type: AgentType::Codex,
        result: DelegationResultSummary::Err {
            error_code: "canceled".into(),
        },
        assistant_id: None,
        assistant_name: None,
        bot_uid: None,
    });
    assert_eq!(
        live.transcript.item(&id).unwrap().status,
        ItemStatus::Cancelled
    );
}

/// Grok: a sub-agent the turn waits for says how far it is on updates of its
/// launch, until the launch is done.
#[test]
fn a_waited_for_subagent_says_how_far_it_is() {
    let mut live = Live::in_turn(AgentType::Grok);
    let tick = |calls: u64| {
        let meta = json!({
            "grokSubagentSession": {"subagentId": "sub-1", "childSessionId": "sub-1"},
            "grokSubagentProgress": {
                "toolCallCount": calls, "turnCount": 2, "durationMs": 4200,
                "contextUsagePct": 12.5, "errorCount": 0,
            },
        });
        update("call-1", json!({ "meta": meta }))
    };
    live.send_all([
        tool(
            "call-1",
            "agent",
            "other",
            "in_progress",
            json!({"input": {"description": "Explore", "subagent_type": "explore"}}),
        ),
        tick(3),
    ]);
    let subagent = live.call("call-1").1.subagent_ref.clone().expect("a sub-agent");
    let progress = |live: &Live| match &live.transcript.item(&subagent).unwrap().body {
        ItemBody::Subagent { progress, .. } => progress.clone(),
        other => panic!("no sub-agent: {other:?}"),
    };
    live.send(tick(4));
    assert_eq!(
        progress(&live),
        Some(SubagentProgress {
            tool_calls: Some(4),
            turns: Some(2),
            duration_ms: Some(4200),
            context_percent: Some(12.5),
        })
    );
    // The launch itself did not change, so it is not sent again.
    assert!(
        matches!(&live.last[..], [AgentEvent::ItemUpsert { item }] if item.id == subagent),
        "{:?}",
        live.last
    );
    live.send(update("call-1", json!({"status": "completed", "output": "Mapped."})));
    assert_eq!(progress(&live), None);
    live.assert_same();
}

/// Grok: titles that change through a call's life, plan mode, an unwrapped
/// MCP call, a background sub-agent paired after its launch settled.
#[test]
fn grok_tools_and_background_subagent() {
    let mut live = Live::in_turn(AgentType::Grok);
    live.send_all([
        thought("hm"),
        tool(
            "plan",
            "enter_plan_mode",
            "other",
            "pending",
            json!({"meta": {"x.ai/tool": {"name": "enter_plan_mode", "kind": "enter_plan"}}}),
        ),
        update("plan", json!({"title": "Plan mode entered", "status": "completed"})),
        tool(
            "out",
            "get_command_or_subagent_output",
            "other",
            "pending",
            json!({"meta": {"x.ai/tool": {"name": "get_command_or_subagent_output"}}}),
        ),
        update("out", json!({"title": "/bin/bash -lc 'pnpm dev'", "status": "completed"})),
        tool(
            "mcp",
            "codeg-mcp__cancel_delegation",
            "other",
            "pending",
            json!({"input": {"task_id": "d1"}, "meta": {"x.ai/tool": {"name": "use_tool"}}}),
        ),
        tool(
            "call-1",
            "agent",
            "other",
            "pending",
            json!({"input": {"description": "Explore", "subagent_type": "explore"}}),
        ),
        update("call-1", json!({"status": "completed", "output": "Launched in the background."})),
        text("On it."),
    ]);
    live.assert_same();
    assert_eq!(live.call("plan").1.canonical, ToolCanonical::PlanMode);
    assert_eq!(live.call("out").1.canonical, ToolCanonical::Background);
    assert_eq!(live.call("mcp").1.canonical, ToolCanonical::Codeg);

    live.end("end_turn");
    let progress = json!({
        "grokSubagentSession": {"subagentId": "sub-1", "childSessionId": "sub-1"},
        "grokSubagentProgress": {"toolCallCount": 7},
    });
    let mut tick = AcpEvent::BackgroundTaskProgress {
        session_id: SESSION.into(),
        tool_use_id: "call-1".into(),
        task_id: "sub-1".into(),
        meta: progress,
    };
    live.send_all([
        activity(vec![child_task("sub-1", "call-1")], Vec::new(), Vec::new()),
        tick.clone(),
    ]);
    let subagent = live.call("call-1").1.subagent_ref.clone().expect("a sub-agent");
    assert_eq!(
        live.transcript.item(&subagent).unwrap().status,
        ItemStatus::InProgress
    );
    let progress = |live: &Live| match &live.transcript.item(&subagent).unwrap().body {
        ItemBody::Subagent { progress, .. } => progress.clone(),
        other => panic!("no sub-agent: {other:?}"),
    };
    let at = |tool_calls| {
        Some(SubagentProgress {
            tool_calls: Some(tool_calls),
            ..Default::default()
        })
    };
    assert_eq!(progress(&live), at(7));
    // A tick that says the same changes nothing.
    live.send(tick.clone());
    assert!(live.last.is_empty());
    let AcpEvent::BackgroundTaskProgress { meta, .. } = &mut tick else {
        unreachable!()
    };
    meta["grokSubagentProgress"]["toolCallCount"] = json!(9);
    live.send(tick);
    assert_eq!(progress(&live), at(9));
    live.send(activity(
        Vec::new(),
        vec![settled("sub-1", "call-1", "failed", "It broke.")],
        Vec::new(),
    ));
    assert_eq!(
        live.transcript.item(&subagent).unwrap().status,
        ItemStatus::Failed
    );
    // Over: how far it was goes, as in history.
    assert_eq!(progress(&live), None);
    let task = live
        .transcript
        .items()
        .find(|item| matches!(item.body, ItemBody::BackgroundTask { .. }))
        .unwrap();
    assert_eq!(task.status, ItemStatus::Failed);
    assert_eq!(task.parent_id.as_ref(), Some(&live.call("call-1").0.id));
}

/// Kimi: one plan per turn, at the end of what came before its last change.
#[test]
fn kimi_plan_follows_the_turn() {
    let mut live = Live::in_turn(AgentType::KimiCode);
    live.send_all([
        plan(&[("Read", "in_progress"), ("Write", "pending")]),
        plan(&[("Read", "completed"), ("Write", "pending")]),
    ]);
    live.assert_same();
    let first = live.transcript.items().last().unwrap().id.clone();
    live.send_all([
        tool("0:tool_1", "Bash", "execute", "pending", json!({"input": "{\"comm"})),
        update("0:tool_1", json!({"input": "and\":\"ls\"}"})),
        update("0:tool_1", json!({"status": "completed", "output": "a.txt"})),
        plan(&[("Read", "completed"), ("Write", "in_progress")]),
        text("Writing."),
    ]);
    live.assert_same();
    assert!(live.transcript.item(&first).is_none(), "the plan moved");
    assert_eq!(
        live.bodies()
            .iter()
            .filter(|body| matches!(body, ItemBody::Todo { .. }))
            .count(),
        1
    );
    live.send(plan(&[]));
    assert!(!live
        .bodies()
        .iter()
        .any(|body| matches!(body, ItemBody::Todo { .. })));
}

/// DeepSeek: failure records that are retries, advisories and the turn's end,
/// notices, and its announced background tasks.
#[test]
fn deepseek_failures_notices_and_tasks() {
    let mut live = Live::in_turn(AgentType::DeepSeek);
    live.send_all([
        text("Hi"),
        AcpEvent::SessionFailure {
            record: failure_record("r", 1, "warning", "Reconnecting"),
        },
    ]);
    let retry = live.transcript.session().retry.clone().expect("a retry");
    assert_eq!(retry.message.as_deref(), Some("Reconnecting"));
    live.send(text(" there"));
    assert_eq!(live.transcript.session().retry, None);
    live.assert_same();
    assert_eq!(live.texts(), ["Hi there"]);

    let mut advisory = failure_record("a", 1, "warning", "Config ignored");
    advisory.category = "unknown".into();
    advisory.details = Some("settings.json: line 3".into());
    live.send(AcpEvent::SessionFailure { record: advisory });
    live.send(AcpEvent::SessionNotice {
        notice: SessionNotice {
            severity: "info".into(),
            title: "Model switched".into(),
            description: None,
        },
    });
    let notices: Vec<_> = live
        .bodies()
        .into_iter()
        .filter_map(|body| match body {
            ItemBody::Notice {
                severity,
                text,
                detail,
                ..
            } => Some((*severity, text.clone(), detail.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices,
        [
            (
                NoticeSeverity::Warning,
                "Config ignored".to_owned(),
                Some("settings.json: line 3".to_owned())
            ),
            (NoticeSeverity::Info, "Model switched".to_owned(), None),
        ]
    );
    // The record that was retrying is revised into the turn's end.
    live.send(AcpEvent::SessionFailure {
        record: failure_record("r", 2, "error", "Service unavailable"),
    });
    live.assert_same();
    assert_eq!(live.error().message, "Service unavailable");

    live.send(tool(
        "sh",
        "pnpm dev",
        "execute",
        "inprogress",
        json!({"input": {"command": "pnpm dev"}}),
    ));
    let delta = |value: Value| AcpEvent::AsyncTask {
        delta: serde_json::from_value::<AsyncTaskDelta>(value).unwrap(),
    };
    // A task nobody announced is nothing.
    live.send(delta(json!({"task_id": "x", "spawned": false, "state": "running"})));
    assert!(live.last.is_empty());
    live.send(delta(json!({
        "task_id": "b1", "spawned": true, "name": "pnpm dev", "task_type": "shell",
        "description": "", "can_stop": true, "state": "running", "tool_call_id": "sh",
    })));
    live.end("end_turn");
    live.send(delta(json!({
        "task_id": "b1", "spawned": false, "state": "stopped", "summary": "Stopped by the user",
    })));
    let task = live.transcript.items().last().unwrap();
    assert_eq!(task.status, ItemStatus::Cancelled);
    let ItemBody::BackgroundTask {
        kind,
        description,
        summary,
        tool_call,
        can_stop,
        ..
    } = &task.body
    else {
        panic!("{task:?}");
    };
    assert_eq!(*kind, BackgroundTaskKind::Shell);
    assert_eq!(*description, None);
    assert_eq!(summary.as_deref(), Some("Stopped by the user"));
    assert_eq!(tool_call.as_ref(), Some(&live.call("sh").0.id));
    assert!(*can_stop);
}

// --- Rules ------------------------------------------------------------------

/// A message sent into the running turn sits where it arrived; a note waiting
/// to be pulled is no message, and one the agent refused goes.
#[test]
fn a_steer_splits_the_reply() {
    let mut live = Live::in_turn(AgentType::KimiCode);
    let note = |id: &str, acknowledged| AcpEvent::FeedbackSubmitted {
        item: FeedbackItem::new_native(
            id.into(),
            "also the tests".into(),
            live_now(),
            None,
            acknowledged,
        ),
    };
    live.send(text("Fixing"));
    live.send(note("n1", false));
    live.send(note("n1", false));
    live.send(text("Tests too"));
    let statuses = |live: &Live| -> Vec<ItemStatus> {
        live.transcript.items().map(|item| item.status).collect()
    };
    assert_eq!(live.texts(), ["Fixing", "Tests too"]);
    assert_eq!(
        statuses(&live),
        [ItemStatus::Completed, ItemStatus::InProgress, ItemStatus::InProgress]
    );
    assert!(matches!(
        live.bodies()[1],
        ItemBody::UserMessage { source: UserMessageSource::Steer, content, op_id: Some(op) }
            if op == "n1" && *content == [UserBlock::Text { text: "also the tests".into() }]
    ));
    live.assert_same();
    live.send(AcpEvent::FeedbackConsumed {
        ids: vec!["n1".into()],
        delivered_at: live_now(),
    });
    assert_eq!(statuses(&live)[1], ItemStatus::Completed);

    live.send(note("n2", false));
    live.send(AcpEvent::FeedbackFailed {
        id: "n2".into(),
        message: "busy".into(),
    });
    live.send(AcpEvent::FeedbackSubmitted {
        item: FeedbackItem::new_pending("n3".into(), "later".into(), live_now()),
    });
    let users = live
        .bodies()
        .iter()
        .filter(|body| matches!(body, ItemBody::UserMessage { .. }))
        .count();
    assert_eq!(users, 1);
}

/// A steer told again in the turn the agent gave it is the same item, now that
/// turn's prompt; the others stay where they were sent.
#[test]
fn a_steer_that_came_too_late_moves_to_the_turn_that_answers_it() {
    let mut live = Live::in_turn(AgentType::Grok);
    let note = |id: &str| AcpEvent::FeedbackSubmitted {
        item: FeedbackItem::new_native(id.into(), id.into(), live_now(), None, true),
    };
    live.send(text("Reading a.rs."));
    live.send(note("b.rs too"));
    live.send(note("c.rs as well"));
    live.send(text("Done."));
    live.end("end_turn");
    let sent = live.transcript.items().nth(2).expect("the steer").id.clone();
    for turn in ["t2", "t3"] {
        live.begin(turn);
        if turn == "t2" {
            live.send(note("c.rs as well"));
            live.send(note("c.rs as well"));
        }
        live.send(text("Read it."));
        live.end("end_turn");
    }
    let rows: Vec<(&str, &str)> = live
        .transcript
        .items()
        .map(|item| {
            let turn = item.turn_id.as_ref().map_or("", |turn| turn.as_str());
            let body = match &item.body {
                ItemBody::UserMessage { source: UserMessageSource::Steer, .. } => "steer",
                ItemBody::UserMessage { source: UserMessageSource::Prompt, .. } => "prompt",
                _ => "reply",
            };
            (turn, body)
        })
        .collect();
    let expected = [
        ("t1", "reply"),
        ("t1", "steer"),
        ("t1", "reply"),
        ("t2", "prompt"),
        ("t2", "reply"),
        ("t3", "reply"),
    ];
    assert_eq!(rows, expected);
    assert_eq!(live.transcript.items().nth(3).expect("the prompt").id, sent);
}

fn live_now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_766_500_000, 0).unwrap()
}

/// One account per failed turn: the agent's words win over Codeg's verdict,
/// whichever comes first, and a stop reason is no failure.
#[test]
fn a_failed_turn_has_one_error() {
    let mut live = Live::in_turn(AgentType::Cursor);
    live.send(error("The turn ended without output", Some("turn_failed_empty")));
    assert_eq!(live.error().native_code.as_deref(), Some("turn_failed_empty"));
    live.send(error("ACP protocol error: quota exceeded", None));
    live.send(error("Sign in again", Some("turn_failed_auth_required")));
    live.send(error("Refused", Some("turn_failed_refusal")));
    live.send(error("  ", None));
    assert_eq!(live.error().message, "quota exceeded");
    live.end("end_turn");
    // Nothing failed between turns.
    live.send(error("late", None));
    assert!(live.last.is_empty());
}

/// A reply the token limit cut off says so once, unless the agent already did.
#[test]
fn a_cut_off_reply_says_why_it_stops() {
    let mut live = Live::in_turn(AgentType::DeepSeek);
    live.send(text("The answer so far is"));
    live.send(error("Its reply was cut off.", Some("turn_failed_max_tokens")));
    assert_eq!(live.error().message, "Its reply was cut off.");
    assert_eq!(live.error().class, FailureClass::Other);
    live.end("max_tokens");
    assert_eq!(live.error().message, "Its reply was cut off.");

    let mut live = Live::in_turn(AgentType::Gemini);
    live.send(error("The context is full.", Some("turn_failed_context_full")));
    assert_eq!(live.error().class, FailureClass::Context);

    let mut live = Live::in_turn(AgentType::Grok);
    live.send(error("ACP protocol error: response truncated", None));
    live.send(error("Its reply was cut off.", Some("turn_failed_max_tokens")));
    assert_eq!(live.error().message, "response truncated");
}

/// An update that comes before its call opens it, and the call fills it in.
#[test]
fn an_update_before_its_call_opens_it() {
    let mut live = Live::in_turn(AgentType::Cursor);
    live.send_all([
        text("a"),
        update("c", json!({"status": "inprogress", "output": "partial"})),
        text("b"),
        tool("c", "ls", "execute", "inprogress", json!({"input": {"command": "ls"}})),
        update("c", json!({"status": "completed"})),
    ]);
    live.assert_same();
    assert_eq!(live.texts(), ["a", "b"]);
    assert_eq!(live.call("c").1.output.as_deref(), Some("partial"));
}

/// Output goes out as the smallest event that gets there.
#[test]
fn output_appends_and_replaces() {
    let mut live = Live::in_turn(AgentType::Grok);
    live.send(tool("c", "ls", "execute", "inprogress", json!({"input": {"command": "ls"}})));
    let id = live.call("c").0.id.clone();
    let output = |text: &str, replace| AgentEvent::ItemAppendOutput {
        item_id: id.clone(),
        text: text.into(),
        replace,
    };
    live.send(update("c", json!({"content": "rendered"})));
    live.assert_same();
    assert_eq!(live.last, [output("rendered", true)]);
    // The first raw output takes the rendered content's place.
    live.send(update("c", json!({"output": "one\n", "append": true})));
    assert_eq!(live.last, [output("one\n", true)]);
    live.send(update("c", json!({"output": "twö\n", "append": true})));
    assert_eq!(live.last, [output("twö\n", false)]);
    live.send(update("c", json!({"output": "one\ntwö\nthree"})));
    assert_eq!(live.last, [output("three", false)]);
    live.send(update("c", json!({"output": "summary", "status": "completed"})));
    live.assert_same();
    assert_eq!(
        live.last,
        [
            output("summary", true),
            AgentEvent::ItemClose {
                item_id: id.clone(),
                status: ItemStatus::Completed,
            },
        ]
    );
    assert_eq!(live.call("c").1.output.as_deref(), Some("summary"));
    // Said again: nothing.
    live.send(update("c", json!({"output": "summary", "status": "completed"})));
    assert!(live.last.is_empty());
}

/// Two sub-agents and the main thread streaming at once stay three texts.
#[test]
fn threads_do_not_split_each_other() {
    let mut live = Live::in_turn(AgentType::CodeBuddy);
    let from = |event, parent| chunk_of(event, "m", Some(parent));
    live.send_all([
        tool("a", "agent", "think", "inprogress", json!({})),
        tool("b", "agent", "think", "inprogress", json!({})),
        text("main "),
        from(text("a1 "), "a"),
        from(text("b1 "), "b"),
        text("goes on"),
        from(text("a2"), "a"),
        from(thought("b?"), "b"),
        from(text("lost"), "gone"),
    ]);
    assert_eq!(live.texts(), ["main goes on"]);
    let nested: Vec<(&str, &str)> = live
        .transcript
        .items()
        .filter_map(|item| match (&item.parent_id, &item.body) {
            (Some(parent), ItemBody::AssistantText { text }) => {
                Some((parent.as_str().rsplit(':').next().unwrap(), text.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(nested, [("a", "a1 a2"), ("b", "b1 ")]);
}

/// The turn's end settles what the agent left open; a late report still says
/// how a call ended, but nothing reopens and nothing new starts.
#[test]
fn between_turns_calls_settle_and_nothing_starts() {
    let mut live = Live::in_turn(AgentType::Grok);
    live.send_all([
        tool("c", "sleep 9", "execute", "inprogress", json!({"input": {"command": "sleep 9"}})),
        tool("d", "ls", "execute", "completed", json!({"input": {"command": "ls"}})),
    ]);
    live.end("cancelled");
    assert_eq!(live.call("c").0.status, ItemStatus::Cancelled);
    live.send_all([
        update("c", json!({"status": "inprogress"})),
        text("ghost"),
        thought("ghost"),
        tool("e", "ls", "execute", "pending", json!({})),
        plan(&[("x", "pending")]),
    ]);
    assert_eq!(live.transcript.items().count(), 2);
    assert_eq!(live.call("c").0.status, ItemStatus::Cancelled);

    live.begin("t2");
    let late = live.call("c").0.id.clone();
    live.send(update("c", json!({"status": "failed", "output": "timed out"})));
    let item = live.transcript.item(&late).unwrap();
    assert_eq!(item.status, ItemStatus::Failed);
    assert!(matches!(
        &item.body,
        ItemBody::ToolCall(call) if call.output.as_deref() == Some("timed out")
    ));
    live.send(update("c", json!({"status": "completed"})));
    assert!(live.last.is_empty(), "it said how it ended");
    // `d` was over before the turn began: a repeat of it is nothing, and the
    // same id opened again is another call.
    live.send(update("d", json!({"status": "completed"})));
    assert!(live.last.is_empty());
    live.send(tool("d", "pwd", "execute", "completed", json!({"input": {"command": "pwd"}})));
    assert_eq!(live.transcript.items().count(), 3);
    assert!(live.call("d").0.id.as_str().ends_with("tool:d@2"));
    assert_eq!(live.call("d").0.turn_id, Some(TurnId::new("t2")));
}

/// What still arrives under a completed turn's id is late, until the next
/// prompt goes out.
#[test]
fn a_completed_turn_takes_no_more_output() {
    let mut live = Live::in_turn(AgentType::Grok);
    let turn = live.turn.clone();
    live.end("end_turn");
    live.turn = turn;
    live.send(text("ghost"));
    assert!(live.last.is_empty());
    live.send(AcpEvent::StatusChanged {
        status: ConnectionStatus::Prompting,
    });
    live.send(text("next attempt"));
    assert_eq!(live.texts(), ["next attempt"]);
}

/// A tool's pictures, and an input that never becomes JSON.
#[test]
fn images_and_freeform_input() {
    let mut live = Live::in_turn(AgentType::Custom("my-agent"));
    live.send(AcpEvent::ToolCall {
        tool_call_id: "img".into(),
        title: "Screenshot".into(),
        kind: "other".into(),
        status: "completed".into(),
        content: None,
        raw_input: None,
        raw_output: None,
        locations: None,
        meta: None,
        images: Some(vec![ToolCallImageInfo {
            data: "aGk=".into(),
            mime_type: "image/png".into(),
            uri: None,
        }]),
    });
    let (item, call) = live.call("img");
    assert_eq!(item.id.as_str(), format!("seg:custom:my-agent:{SESSION}:tool:img"));
    assert_eq!(call.images[0].data.as_deref(), Some("aGk="));

    let patch = "*** Begin Patch\n*** Add File: a\n+x\n*** End Patch";
    live.send(tool("p", "Edit", "edit", "inprogress", json!({"input": patch})));
    let (_, call) = live.call("p");
    assert_eq!(call.canonical, ToolCanonical::Edit);
    assert_eq!(call.input_streaming.as_deref(), Some(patch));
    live.send(update("p", json!({"status": "completed"})));
    assert_eq!(live.call("p").1.input, Some(json!(patch)));
    assert_eq!(live.call("p").1.input_streaming, None);
}

/// A prompt an extension rewrote: its echo goes out before or after the word
/// of the rewrite.
#[test]
fn a_rewritten_prompt_replaces_its_echo() {
    let block = |text: &str| UserMessageBlock::Text { text: text.into() };
    let echo = |text: &str| AcpEvent::UserMessage {
        message_id: "m".into(),
        blocks: vec![block(text)],
        origin: None,
    };
    let rewritten = AcpEvent::PromptRewritten {
        message_id: "m".into(),
        display: crate::acp::types::PromptDisplayCopy {
            text: "approved".into(),
            blocks: vec![block("approved")],
        },
        send_id: "s".into(),
        extensions: Vec::new(),
    };
    for events in [
        [echo("raw"), rewritten.clone()],
        [rewritten.clone(), echo("approved")],
    ] {
        let mut live = Live::in_turn(AgentType::Qoder);
        live.send_all(events);
        let bodies = live.bodies();
        let [ItemBody::UserMessage {
            source, content, ..
        }] = bodies.as_slice()
        else {
            panic!("{bodies:?}");
        };
        assert_eq!(*source, UserMessageSource::Rewritten);
        assert_eq!(*content, user_blocks(&[block("approved")]));
    }
}

// --- What is kept -------------------------------------------------------------

/// `event`, a background one, on the session `session`.
fn on_session(event: AcpEvent, session: &str) -> AcpEvent {
    match event {
        AcpEvent::BackgroundActivity {
            turns,
            outstanding,
            outstanding_tasks,
            settled,
            watermark,
            ..
        } => AcpEvent::BackgroundActivity {
            session_id: session.into(),
            turns,
            outstanding,
            outstanding_tasks,
            settled,
            watermark,
        },
        other => other,
    }
}

fn announced(task_id: &str, state: &str) -> AcpEvent {
    AcpEvent::AsyncTask {
        delta: serde_json::from_value(json!({
            "task_id": task_id, "spawned": true, "name": "pnpm dev", "task_type": "shell",
            "description": "", "can_stop": true, "state": state,
        }))
        .unwrap(),
    }
}

/// The background task items, by id and status.
fn task_items(live: &Live) -> Vec<(ItemId, ItemStatus)> {
    live.transcript
        .items()
        .filter(|item| matches!(item.body, ItemBody::BackgroundTask { .. }))
        .map(|item| (item.id.clone(), item.status))
        .collect()
}

/// A session's tasks end with it: the next one can use their ids for its own,
/// also when it is one the connection was on before, and what still comes
/// about the one left behind is nothing.
#[test]
fn a_task_id_means_another_task_in_another_session() {
    const FORK: &str = "ses_fork";
    let launch = || {
        tool(
            "call-1",
            "agent",
            "other",
            "completed",
            json!({"input": {"description": "Explore", "subagent_type": "explore"}}),
        )
    };
    let running = || activity(vec![child_task("sub-1", "call-1")], Vec::new(), Vec::new());
    let mut live = Live::in_turn(AgentType::Grok);
    live.send_all([launch(), running(), announced("b1", "running")]);
    live.end("end_turn");
    let old = task_items(&live);
    assert_eq!(old.len(), 2);
    assert!(old.iter().all(|(_, status)| *status == ItemStatus::InProgress));

    live.send(AcpEvent::SessionStarted {
        session_id: FORK.into(),
    });
    let left = task_items(&live);
    assert!(left.iter().all(|(_, status)| *status == ItemStatus::Cancelled));

    // Late words of the old session, before and in the new one's first turn.
    let late = [
        activity(
            vec![child_task("sub-2", "call-1")],
            vec![settled("sub-1", "call-1", "failed", "It broke.")],
            vec![MessageTurn {
                id: "bg-1".into(),
                role: TurnRole::Assistant,
                blocks: vec![ContentBlock::Text {
                    text: "Ghost".into(),
                }],
                timestamp: live.now,
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: None,
                agent_message_id: None,
                send_id: None,
                extension_appended: Vec::new(),
            }],
        ),
        AcpEvent::BackgroundTaskProgress {
            session_id: SESSION.into(),
            tool_use_id: "call-1".into(),
            task_id: "sub-1".into(),
            meta: json!({"grokSubagentSession": {"childSessionId": "sub-1"}}),
        },
    ];
    for event in late.clone() {
        live.send(event);
        assert!(live.last.is_empty());
    }
    live.begin("t2");
    live.send_all([
        launch(),
        on_session(running(), FORK),
        announced("b1", "running"),
    ]);
    for event in late {
        live.send(event);
        assert!(live.last.is_empty());
    }
    let both = task_items(&live);
    assert_eq!(both[..2], left[..], "the old items stay as they were");
    assert_eq!(both.len(), 4);
    assert!(both[2..]
        .iter()
        .all(|(_, status)| *status == ItemStatus::InProgress));

    live.send_all([
        on_session(
            activity(
                Vec::new(),
                vec![settled("sub-1", "call-1", "completed", "Done.")],
                Vec::new(),
            ),
            FORK,
        ),
        announced("b1", "completed"),
    ]);
    let both = task_items(&live);
    assert_eq!(both[..2], left[..]);
    assert!(both[2..]
        .iter()
        .all(|(_, status)| *status == ItemStatus::Completed));
    live.end("end_turn");

    // Back on the first session.
    live.send(AcpEvent::SessionStarted {
        session_id: SESSION.into(),
    });
    live.begin("t3");
    live.send_all([launch(), running(), announced("b1", "running")]);
    let all = task_items(&live);
    assert_eq!(all[..4], both[..]);
    assert_eq!(all.len(), 6);
    let launches = live
        .transcript
        .items()
        .filter(|item| matches!(item.body, ItemBody::ToolCall(_)))
        .count();
    assert_eq!(launches, 3);
}

/// Of finished calls and tasks only so many are remembered, the oldest going
/// first; an id used again after that is still a new item.
#[test]
fn finished_work_is_kept_up_to_a_cap() {
    let ls = |id: &str| {
        tool(id, "ls", "execute", "completed", json!({"input": {"command": "ls"}}))
    };
    let mut live = Live::in_turn(AgentType::DeepSeek);
    live.send_all([ls("first"), announced("first", "completed")]);
    live.end("end_turn");
    live.now += chrono::Duration::seconds(1);
    live.begin("t2");
    for n in 0..recent::KEPT {
        let id = format!("n{n}");
        live.send_all([ls(&id), announced(&id, "completed")]);
    }
    live.end("end_turn");
    live.begin("t3");
    assert!(live.mapper.calls.is_empty());
    assert!(live.mapper.tasks.is_empty());
    assert_eq!(live.mapper.past_calls.len(), recent::KEPT);
    assert_eq!(live.mapper.past_tasks.len(), recent::KEPT);
    assert!(!live.mapper.past_calls.contains("first"));
    assert!(!live.mapper.past_tasks.contains("first"));

    // One still remembered: a restated task is the same item, and it can
    // still be said to have ended otherwise.
    let count = live.transcript.items().count();
    live.send_all([
        announced("n7", "completed"),
        AcpEvent::AsyncTask {
            delta: serde_json::from_value(
                json!({"task_id": "n7", "spawned": false, "state": "failed"}),
            )
            .unwrap(),
        },
    ]);
    assert_eq!(live.transcript.items().count(), count);
    let failed: Vec<_> = task_items(&live)
        .into_iter()
        .filter(|(_, status)| *status == ItemStatus::Failed)
        .collect();
    assert_eq!(failed.len(), 1);
    assert!(failed[0].0.as_str().ends_with("task:n7"));

    // One let go: its id is a new call's and a new task's.
    live.send_all([ls("first"), announced("first", "running")]);
    assert_eq!(live.transcript.items().count(), count + 2);
    assert_eq!(live.call("first").0.turn_id, Some(TurnId::new("t3")));
    assert_eq!(task_items(&live)[0].1, ItemStatus::Completed);

    // Calls whose work runs on into the next turn go the same way, each as
    // soon as its work ends and not with the turn.
    let started_by = |id: &str, state: &str| {
        let AcpEvent::AsyncTask { mut delta } = announced(id, state) else {
            unreachable!()
        };
        delta.tool_call_id = Some(id.to_owned());
        AcpEvent::AsyncTask { delta }
    };
    live.send(announced("first", "completed"));
    for n in 0..recent::KEPT {
        let id = format!("r{n}");
        live.send_all([ls(&id), started_by(&id, "running")]);
    }
    live.end("end_turn");
    live.begin("t4");
    assert_eq!(live.mapper.calls.len(), recent::KEPT);
    live.send_all([ls("own"), started_by("own", "completed")]);
    for n in 0..recent::KEPT {
        live.send(started_by(&format!("r{n}"), "completed"));
        assert_eq!(live.mapper.calls.len(), recent::KEPT - n);
    }
    assert!(live.mapper.calls.contains_key("own"), "this turn's call stays");
    assert!(live.mapper.tasks.is_empty());
    assert_eq!(live.mapper.past_calls.len(), recent::KEPT);
    assert!(live.mapper.past_calls.contains("r0"));
    assert!(!live.mapper.past_calls.contains("first"));

    // The end of a call let go of is not a call of this turn.
    let count = live.transcript.items().count();
    live.send(update("n0", json!({"status": "completed", "output": "done"})));
    assert!(!live.mapper.calls.contains_key("n0"));
    assert_eq!(live.transcript.items().count(), count);
    // One that no frame opened is, as Gemini's approved ones are.
    live.send(update("unopened", json!({"status": "failed", "content": "no such file"})));
    assert!(live.mapper.calls.contains_key("unopened"));
    assert_eq!(live.transcript.items().count(), count + 1);
}

/// Copilot's calls keep the ids history has, however many came before.
#[test]
fn a_copilot_call_has_its_own_id_in_a_long_session() {
    let ls = |id: &str| {
        tool(id, "ls", "execute", "completed", json!({"input": {"command": "ls"}}))
    };
    let mut live = Live::in_turn(AgentType::Copilot);
    for n in 0..=recent::KEPT {
        live.send(ls(&format!("n{n}")));
    }
    live.end("end_turn");
    live.begin("t2");
    assert!(live.mapper.past_calls.forgot());
    live.send(ls("c1"));
    let id = CopilotIds::call("seg", SESSION, "c1");
    assert!(live.transcript.item(&id).is_some());
}

/// A sub-agent nobody listed as running reports after the next turn began:
/// its launch still takes the report.
#[test]
fn a_past_launch_takes_its_report() {
    let mut live = Live::in_turn(AgentType::Antigravity);
    live.send(tool(
        "call-1",
        "agent",
        "other",
        "completed",
        json!({
            "input": {"description": "Explore"}, "output": "Launched.",
            "meta": {"antigravitySubagent": {"childSessionId": "sub-1"}},
        }),
    ));
    let (item, call) = live.call("call-1");
    let launch = item.id.clone();
    let subagent = call.subagent_ref.clone().expect("a sub-agent");
    live.end("end_turn");
    live.begin("t2");
    assert!(live.mapper.calls.is_empty());
    live.send(activity(
        Vec::new(),
        vec![settled("sub-1", "call-1", "failed", "It broke.")],
        Vec::new(),
    ));
    let ItemBody::ToolCall(call) = &live.transcript.item(&launch).unwrap().body else {
        panic!("a tool call");
    };
    let output = call.output.as_deref().unwrap();
    let marker = output.strip_prefix(crate::parsers::claude::BACKGROUND_TASK_MARKER);
    let marker: Value = serde_json::from_str(marker.expect("the lifecycle marker")).unwrap();
    assert_eq!(marker["result"], "It broke.");
    assert_eq!(
        live.transcript.item(&subagent).unwrap().status,
        ItemStatus::Failed
    );
}

// --- Session ----------------------------------------------------------------

fn select(
    id: &str,
    category: Option<&str>,
    current: &str,
    values: &[&str],
) -> SessionConfigOptionInfo {
    SessionConfigOptionInfo {
        id: id.into(),
        name: id.into(),
        description: None,
        category: category.map(str::to_owned),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: current.into(),
            options: values
                .iter()
                .map(|value| SessionConfigSelectOptionInfo {
                    value: (*value).into(),
                    name: (*value).into(),
                    description: None,
                    reasoning_efforts: None,
                })
                .collect(),
            groups: Vec::new(),
        }),
        recommended_value: None,
    }
}

fn values(live: &Live) -> Vec<(String, OptionCategory, Option<String>)> {
    live.transcript
        .session()
        .options
        .iter()
        .flatten()
        .map(|option| {
            let value = match &option.kind {
                OptionKind::Select { value, .. } => value.clone(),
                OptionKind::Boolean { value } => Some(value.to_string()),
            };
            (option.id.clone(), option.category, value)
        })
        .collect()
}

#[test]
fn a_speed_option_has_its_category() {
    let mut live = Live::new(AgentType::OpenClaw);
    live.send(AcpEvent::SessionConfigOptions {
        config_options: vec![
            select("tier", Some("speed"), "fast", &["standard", "fast"]),
            select("tone", None, "dry", &["dry", "warm"]),
        ],
    });
    let categories: Vec<_> = values(&live).into_iter().map(|(_, category, _)| category).collect();
    assert_eq!(categories, [OptionCategory::Speed, OptionCategory::Other]);
}

#[test]
fn modes_are_an_option_until_the_agent_has_options() {
    let mut live = Live::new(AgentType::Grok);
    let mode = |id: &str| SessionModeInfo {
        id: id.into(),
        name: id.into(),
        description: None,
    };
    let row = |id: &str, category, value: &str| (id.to_owned(), category, Some(value.to_owned()));
    live.send(AcpEvent::SessionModes {
        modes: SessionModeStateInfo {
            current_mode_id: "default".into(),
            available_modes: vec![mode("default"), mode("plan")],
        },
    });
    live.send(AcpEvent::ModeChanged {
        mode_id: "plan".into(),
    });
    assert_eq!(values(&live), [row(MODE_OPTION_ID, OptionCategory::Mode, "plan")]);

    live.send(AcpEvent::SessionConfigOptions {
        config_options: vec![
            select("effort", Some("mode"), "high", &["low", "high"]),
            select("mode", None, "plan", &["default", "plan"]),
        ],
    });
    live.send(AcpEvent::ModeChanged {
        mode_id: "default".into(),
    });
    assert_eq!(
        values(&live),
        [
            row("effort", OptionCategory::Mode, "high"),
            row("mode", OptionCategory::Mode, "default"),
        ]
    );
    // The same list again is no change.
    live.send(AcpEvent::ModeChanged {
        mode_id: "default".into(),
    });
    assert!(live.last.is_empty());
}

#[test]
fn session_facts_are_patches() {
    let mut live = Live::new(AgentType::DeepSeek);
    live.send_all([
        AcpEvent::NativeSessionTitle {
            title: "Fix the build".into(),
        },
        AcpEvent::UsageUpdate {
            used: 1_000,
            size: 128_000,
        },
        AcpEvent::PromptSuggestion {
            text: Some("run the tests".into()),
        },
    ]);
    let session = live.transcript.session();
    assert_eq!(session.session_id.as_deref(), Some(SESSION));
    assert_eq!(session.title.as_deref(), Some("Fix the build"));
    assert_eq!(session.context_usage.unwrap().used, 1_000);
    assert_eq!(session.prompt_suggestion.as_deref(), Some("run the tests"));
    // The next prompt takes the suggestion away.
    live.begin("t1");
    assert_eq!(live.transcript.session().prompt_suggestion, None);
    live.end("end_turn");

    // Another session: its predecessor's suggestion and tasks are not its.
    live.send(AcpEvent::PromptSuggestion {
        text: Some("again".into()),
    });
    live.send(activity(vec![child_task("bg", "none")], Vec::new(), Vec::new()));
    live.send(AcpEvent::SessionStarted {
        session_id: "fork".into(),
    });
    assert_eq!(live.transcript.session().prompt_suggestion, None);
    assert_eq!(live.transcript.session().session_id.as_deref(), Some("fork"));
    assert!(!live.transcript.has_active_background_work(live.now));
}

/// Kimi's MCP sign-in tool says what to do as a new title of its call: a
/// notice under the call while it runs, and the call keeps its name.
#[test]
fn an_mcp_sign_in_shows_its_link_while_the_call_runs() {
    let notices = |live: &Live| -> Vec<(Option<ItemId>, String)> {
        live.transcript
            .items()
            .filter(|item| item.status != ItemStatus::Retracted)
            .filter_map(|item| match &item.body {
                ItemBody::Notice { text, .. } => Some((item.parent_id.clone(), text.clone())),
                _ => None,
            })
            .collect()
    };
    let name = "mcp__notion__authenticate";
    let link = "Open this URL in your browser to authorize \"notion\":\n\nhttps://mcp.notion.com/a";

    let mut live = Live::in_turn(AgentType::KimiCode);
    live.send(tool("auth", name, "other", "in_progress", json!({})));
    assert!(notices(&live).is_empty());
    live.send(update("auth", json!({ "title": link })));
    let call = live.mapper.tool_call_item_id("auth");
    assert_eq!(notices(&live), [(Some(call.clone()), link.to_owned())]);
    assert_eq!(live.call("auth").1.title.as_deref(), Some(name));
    // The next word replaces it.
    let authorized = "Authorized — reconnecting notion…";
    live.send(update("auth", json!({ "title": authorized })));
    assert_eq!(notices(&live), [(Some(call), authorized.to_owned())]);
    live.send(update(
        "auth",
        json!({ "status": "completed", "content": "Signed in to notion." }),
    ));
    assert!(notices(&live).is_empty());
    let (item, body) = live.call("auth");
    assert_eq!(item.status, ItemStatus::Completed);
    assert_eq!(body.name, name);
    assert_eq!(body.output.as_deref(), Some("Signed in to notion."));

    // The turn's end takes it down too.
    live.send(tool("again", name, "other", "in_progress", json!({})));
    live.send(update("again", json!({ "title": link })));
    assert_eq!(notices(&live).len(), 1);
    live.end("cancelled");
    assert!(notices(&live).is_empty());

    // Any other call's new title is its title.
    let mut live = Live::in_turn(AgentType::KimiCode);
    live.send(tool("read", "Read a file", "read", "in_progress", json!({})));
    live.send(update("read", json!({ "title": "Read Cargo.toml" })));
    assert!(notices(&live).is_empty());
    assert_eq!(live.call("read").1.title.as_deref(), Some("Read Cargo.toml"));
}
