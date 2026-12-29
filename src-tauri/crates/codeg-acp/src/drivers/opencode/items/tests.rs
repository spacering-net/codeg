//! What a client shows for the events of a session. That it is what history
//! says of the same session is the recordings' to prove
//! (`tests/driver_contract/parity/opencode.rs`).

use std::sync::Arc;

use codeg_protocol::agent::{AnswerOrigin, RequestPayload, ToolCall, UserBlock};

use super::*;
use crate::driver::broker::{AnswerError, AnswerRoute, Delivery, RequestBroker};
use crate::driver::fake::FakeHost;
use crate::driver::{BrokerHandle, Fence};
use crate::drivers::opencode::events::PlacedForm;
use crate::drivers::opencode::types::{ExecutionInterrupted, InterruptReason, PermissionReply};

const FENCE: Fence = Fence(1);
const SESSION: &str = "ses_a";
/// The session of a sub-agent.
const CHILD: &str = "ses_b";

/// A tool call: its session, its message, its own id.
type At = (&'static str, &'static str, &'static str);

const CALL: At = (SESSION, "msg_1", "call_1");
const CHILD_CALL: At = (CHILD, "msg_2", "call_2");

/// A conversation as a client has it, in the turn `t1`.
struct Shown {
    projector: Projector,
    /// How many events there were.
    told: u32,
    items: Vec<Item>,
    broker: RequestBroker,
    /// What the broker says.
    host: Arc<FakeHost>,
}

impl Shown {
    fn new() -> Self {
        let mut projector = Projector::new(ProjectorCx {
            segment: "s0".to_owned(),
            session: SESSION.to_owned(),
            directory: "/project".into(),
            binding: CredentialBinding::new("open_code:test"),
        });
        projector.set_turn(Some(TurnId::new("t1")));
        let host = FakeHost::new(FENCE);
        Self {
            projector,
            told: 0,
            items: Vec::new(),
            broker: RequestBroker::new(FENCE, host.clone()),
            host,
        }
    }

    // -- what OpenCode tells -----------------------------------------------

    fn event(&mut self, kind: &str, data: Value) {
        self.told += 1;
        let event = Event::read(json!({
            "id": format!("evt_{:04}", self.told),
            "created": 1_000 + self.told,
            "type": kind,
            "data": data,
        }))
        .unwrap();
        assert!(!matches!(event.body, EventBody::Unknown { .. }), "{event:?}");
        let outs = self.projector.apply(&event);
        self.show(outs);
    }

    /// The id of the row the last event wrote.
    fn last_row(&self) -> String {
        format!("ses_a:msg_{:04}", self.told)
    }

    fn event_of(&mut self, session: &str, kind: &str, mut data: Value) {
        data["sessionID"] = json!(session);
        self.event(kind, data);
    }

    fn own(&mut self, kind: &str, data: Value) {
        self.event_of(SESSION, kind, data);
    }

    /// The agent of `session` starts the message `id`.
    fn step(&mut self, session: &str, id: &str) {
        let data = json!({
            "assistantMessageID": id, "agent": "build", "started": 1_000,
            "model": { "providerID": "p", "id": "m" },
        });
        self.event_of(session, "session.step.started", data);
    }

    /// `text.delta` and the like, of the conversation's message `id`.
    fn writes(&mut self, what: &str, id: &str, ordinal: usize, text: &str) {
        let data = json!({
            "assistantMessageID": id, "ordinal": ordinal, "delta": text, "text": text,
        });
        self.own(&format!("session.{what}"), data);
    }

    /// `input.started` and the like.
    fn tool(&mut self, what: &str, (session, message, call): At, mut data: Value) {
        data["assistantMessageID"] = json!(message);
        data["id"] = json!(call);
        self.event_of(session, &format!("session.tool.{what}"), data);
    }

    /// The call runs.
    fn calls(&mut self, at: At, name: &str, input: Value) {
        self.tool("input.started", at, json!({ "name": name }));
        self.tool("input.ended", at, json!({ "text": input.to_string() }));
        self.tool("called", at, json!({ "input": input }));
    }

    /// Its command runs in `shell`.
    fn runs_in(&mut self, at: At, shell: &str) {
        let metadata = json!({ "shellID": shell });
        self.tool("progress", at, json!({ "metadata": metadata }));
    }

    fn succeeds(&mut self, at: At, text: &str, metadata: Value) {
        let content = json!([{ "type": "text", "text": text }]);
        let data = json!({ "content": content, "metadata": metadata });
        self.tool("success", at, data);
    }

    /// The call `at` asks for a permission.
    fn asks(&mut self, id: &str, (session, message, call): At) {
        self.event_of(session, "permission.asked", permission(id, message, call));
    }

    /// The sub-agent's job.
    fn job(&mut self, status: &str) {
        self.job_since(1_000, status);
    }

    fn job_since(&mut self, started: i64, status: &str) {
        let info = agent_job(CHILD, SESSION, status, started);
        self.event("experimental.job.updated", json!({ "info": info }));
    }

    /// Something comes into the inbox of the conversation, and the agent takes
    /// it.
    fn delivers(&mut self, id: &str, kind: &str, payload: Value) {
        let item = json!({ "type": kind, "delivery": "steer", "payload": payload });
        let enqueued = json!({ "inboxID": id, "item": item });
        self.own("session.inbox.enqueued", enqueued);
        self.own("session.inbox.delivered", json!({ "inboxID": id }));
    }

    // -- what the driver does ----------------------------------------------

    /// The user answers the request `id`: what goes to OpenCode.
    fn answers(&mut self, id: &str, answer: RequestAnswer) -> Vec<Out> {
        let (id, by) = (RequestId::new(id), AnswerOrigin::User);
        let answered = self.broker.answer(FENCE, &id, answer, by).unwrap();
        let AnswerRoute::Driver { claim, .. } = answered.route else {
            panic!("{id} isn't the driver's");
        };
        let (outs, result) = match self.projector.answer(&id, &answered.answer) {
            Ok(outs) => (outs, Ok(())),
            Err(NotTaken { error, again }) => (again, Err(error)),
        };
        let is_reply = |out: &Out| matches!(out, Out::Reply(_));
        let (replies, rest): (Vec<_>, Vec<_>) = outs.into_iter().partition(is_reply);
        self.show(rest);
        assert!(self.broker.settle_delivery(claim, Delivery::of(&result)));
        replies
    }

    /// How many things there were to do.
    fn catches_up(&mut self, standing: &Standing) -> usize {
        let outs = self.projector.caught_up(standing);
        let count = outs.len();
        self.show(outs);
        count
    }

    fn reads(&mut self, shell: &str, output: &str, cursor: u64) {
        let page = ShellOutput {
            output: output.to_owned(),
            cursor,
            ..ShellOutput::default()
        };
        let outs = self.projector.shell_output(shell, &page);
        self.show(outs);
    }

    // -- what the client makes of it ---------------------------------------

    fn show(&mut self, outs: Vec<Out>) {
        for out in outs {
            match out {
                Out::Event(event) => self.change(event),
                Out::Open(request) => {
                    let id = request.request_id.clone();
                    assert!(self.broker.open(FENCE, request), "{id} is open");
                }
                Out::Withdraw { request_id, cause } => {
                    let open = self.waiting();
                    self.broker.withdraw(FENCE, &request_id, cause);
                    assert_ne!(self.waiting(), open, "{request_id} isn't open");
                }
                other => panic!("nothing to show: {other:?}"),
            }
        }
    }

    fn change(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::ItemUpsert { item } => {
                match self.items.iter_mut().find(|known| known.id == item.id) {
                    Some(known) => *known = item,
                    None => self.items.push(item),
                }
            }
            AgentEvent::ItemAppendText {
                item_id,
                channel,
                from,
                text: more,
            } => {
                let so_far = match (channel, &mut self.known(&item_id).body) {
                    (
                        TextChannel::Text,
                        ItemBody::AssistantText { text } | ItemBody::Reasoning { text },
                    ) => text,
                    (TextChannel::Input, ItemBody::ToolCall(call)) => {
                        call.input_streaming.get_or_insert_with(String::new)
                    }
                    (_, other) => panic!("{item_id} has no such text: {other:?}"),
                };
                assert_eq!(so_far.len() as u64, from, "{item_id}");
                so_far.push_str(&more);
            }
            AgentEvent::ItemAppendOutput {
                item_id,
                text,
                replace,
            } => {
                let ItemBody::ToolCall(call) = &mut self.known(&item_id).body else {
                    panic!("{item_id} is no tool call");
                };
                let output = call.output.get_or_insert_with(String::new);
                if replace {
                    output.clear();
                }
                output.push_str(&text);
            }
            AgentEvent::ItemClose { item_id, status } => {
                self.known(&item_id).status = status;
                self.items
                    .retain(|item| item.status != ItemStatus::Retracted);
            }
            other => panic!("not about an item: {other:?}"),
        }
    }

    /// The requests the user can answer, by their ids.
    fn waiting(&self) -> Vec<String> {
        let open = self.broker.open_requests().into_iter();
        open.map(|request| request.request_id.to_string()).collect()
    }

    fn known(&mut self, id: &ItemId) -> &mut Item {
        let known = self.items.iter_mut().find(|item| item.id == *id);
        known.unwrap_or_else(|| panic!("no item {id}"))
    }

    fn find(&self, id: &str) -> Option<&Item> {
        let id = format!("s0:opencode:{id}");
        self.items.iter().find(|item| item.id.as_str() == id)
    }

    fn item(&self, id: &str) -> &Item {
        self.find(id).unwrap_or_else(|| panic!("no item {id}"))
    }

    fn status(&self, id: &str) -> ItemStatus {
        self.item(id).status
    }

    fn text(&self, id: &str) -> (&str, ItemStatus) {
        let item = self.item(id);
        match &item.body {
            ItemBody::AssistantText { text } | ItemBody::Reasoning { text } => {
                (text.as_str(), item.status)
            }
            other => panic!("{id} has no text: {other:?}"),
        }
    }

    fn call(&self, id: &str) -> &ToolCall {
        match &self.item(id).body {
            ItemBody::ToolCall(call) => call,
            other => panic!("{id} is no tool call: {other:?}"),
        }
    }
}

fn permission(id: &str, message: &str, call: &str) -> Value {
    json!({
        "id": id, "action": "bash", "resources": ["rm out"],
        "source": { "type": "tool", "messageID": message, "id": call },
    })
}

/// The call `call_1` of `session` waits for a permission.
fn waits(id: &str, session: &str) -> PermissionRequest {
    let mut asked = permission(id, "msg_1", "call_1");
    asked["sessionID"] = json!(session);
    serde_json::from_value(asked).unwrap()
}

/// The job of the sub-agent `child`, which `parent` launched.
fn agent_job(child: &str, parent: &str, status: &str, started: i64) -> Value {
    json!({
        "kind": "subagent", "id": child, "sessionID": parent, "status": status,
        "title": "count", "time": { "started": started },
        "childSessionID": child, "agent": "General", "description": "count",
    })
}

/// How things stand when `running` runs and the conversation has `rows`.
fn standing(running: &[&str], rows: Value) -> Standing {
    Standing {
        running: running.iter().map(|session| session.to_string()).collect(),
        jobs: Some(Vec::new()),
        messages: vec![(SESSION.to_owned(), serde_json::from_value(rows).unwrap())],
        ..Standing::default()
    }
}

/// How things stand while the sub-agent works on, which began at `started`.
fn at_work(started: i64) -> Standing {
    let job = agent_job(CHILD, SESSION, "running", started);
    Standing {
        jobs: Some(vec![serde_json::from_value(job).unwrap()]),
        ..standing(&[SESSION, CHILD], json!([]))
    }
}

/// An assistant message that is being written, as it is stored.
fn unfinished_row(id: &str, content: Value) -> Value {
    json!({
        "id": id, "type": "assistant", "agent": "build", "content": content,
        "model": { "providerID": "p", "id": "m" }, "time": { "created": 1_000 },
    })
}

#[test]
fn an_item_is_found_in_the_message_it_is_made_of() {
    let rows: Vec<SessionMessage> = serde_json::from_value(json!([
        { "id": "msg_0001", "type": "user", "text": "hello", "time": { "created": 10 } },
        {
            "id": "msg_0005", "type": "assistant", "agent": "build",
            "model": { "providerID": "p", "id": "m" },
            "content": [
                { "type": "text", "text": "hel" },
                { "type": "reasoning", "text": "th", "time": { "created": 15 } },
                {
                    "type": "tool", "id": "call_1", "name": "bash",
                    "state": { "status": "streaming", "input": "{" },
                    "time": { "created": 16 },
                },
            ],
            "time": { "created": 15 },
        },
    ]))
    .unwrap();
    let row = |item: &str| {
        let item = ItemId::new(format!("s0:opencode:{item}"));
        row_of(&rows, "s0", "ses_a", &item)
    };
    assert_eq!(row("ses_a:msg_0001"), Some(0));
    assert_eq!(row("ses_a:msg_0005:text"), Some(1));
    assert_eq!(row("ses_a:msg_0005:reasoning:0"), Some(1));
    assert_eq!(row("ses_a:tool:call_1"), Some(1));
    assert_eq!(row("ses_a:tool:call_2"), None);
    assert_eq!(row("ses_b:msg_0001"), None);
}

#[test]
fn a_users_message_is_the_drivers_when_it_was_claimed() {
    let mut shown = Shown::new();
    let claim = Claim {
        op_id: "op-1".to_owned(),
        source: UserMessageSource::Steer,
    };
    shown.projector.claim("msg_1", claim);
    shown.delivers("msg_1", "user", json!({ "text": "hello" }));
    shown.delivers("msg_2", "user", json!({ "text": "hello" }));

    let said = |id: &str| match &shown.item(id).body {
        ItemBody::UserMessage {
            source,
            content,
            op_id,
        } => (*source, content.clone(), op_id.clone()),
        other => panic!("{id} isn't the user's: {other:?}"),
    };
    let hello = vec![UserBlock::Text {
        text: "hello".to_owned(),
    }];
    let op_id = Some("op-1".to_owned());
    let claimed = (UserMessageSource::Steer, hello.clone(), op_id);
    assert_eq!(said("ses_a:msg_1"), claimed);
    assert_eq!(said("ses_a:msg_2"), (UserMessageSource::Prompt, hello, None));
    let turn_id = Some(TurnId::new("t1"));
    assert!(shown.items.iter().all(|item| item.turn_id == turn_id));
}

#[test]
fn a_message_that_waits_in_the_inbox_is_shown_once_the_agent_has_it() {
    let mut shown = Shown::new();
    let waiting = json!([{
        "id": "msg_1", "sessionID": SESSION, "type": "user", "delivery": "steer",
        "payload": { "text": "hello" },
    }]);
    shown.catches_up(&Standing {
        inbox: serde_json::from_value(waiting).unwrap(),
        ..Standing::default()
    });
    assert!(shown.items.is_empty());
    shown.own("session.inbox.delivered", json!({ "inboxID": "msg_1" }));
    assert_eq!(shown.status("ses_a:msg_1"), ItemStatus::Completed);
}

#[test]
fn a_text_grows_as_it_is_written() {
    let mut shown = Shown::new();
    let text = "ses_a:msg_1:text";
    shown.step(SESSION, "msg_1");
    shown.writes("text.started", "msg_1", 0, "");
    assert!(shown.items.is_empty());
    // Blanks wait for what follows them: history has none at the end.
    for (delta, so_far) in [
        ("Hel", "Hel"),
        ("lo \n", "Hello"),
        ("there", "Hello \nthere"),
    ] {
        shown.writes("text.delta", "msg_1", 0, delta);
        assert_eq!(shown.text(text), (so_far, ItemStatus::InProgress));
    }
    shown.writes("text.ended", "msg_1", 0, "Hello \nthere\n");
    assert_eq!(shown.text(text), ("Hello \nthere", ItemStatus::Completed));

    // Another text of the message is more of the same item.
    let both = "Hello \nthere\n\nagain";
    shown.writes("text.delta", "msg_1", 1, "aga");
    shown.writes("text.delta", "msg_1", 1, "in");
    assert_eq!(shown.text(text), (both, ItemStatus::InProgress));
    let ended = json!({ "assistantMessageID": "msg_1", "finish": "stop" });
    shown.own("session.step.ended", ended);
    assert_eq!(shown.text(text), (both, ItemStatus::Completed));
    assert_eq!(shown.items.len(), 1);
}

#[test]
fn each_reasoning_is_an_item_by_its_place() {
    let mut shown = Shown::new();
    let second = "ses_a:msg_1:reasoning:1";
    shown.step(SESSION, "msg_1");
    shown.writes("reasoning.delta", "msg_1", 0, "  ");
    shown.writes("reasoning.ended", "msg_1", 0, "");
    shown.writes("reasoning.delta", "msg_1", 1, "Hm");
    assert_eq!(shown.text(second), ("Hm", ItemStatus::InProgress));
    shown.writes("reasoning.ended", "msg_1", 1, "Hm, no");
    assert_eq!(shown.text(second), ("Hm, no", ItemStatus::Completed));
    assert_eq!(shown.items.len(), 1);
}

/// The cases of OpenCode's own test of it
/// (`packages/ai/test/provider/open-responses-finals.test.ts`).
#[test]
fn the_end_of_a_text_says_what_it_is_whatever_was_written() {
    let ended = json!({ "assistantMessageID": "msg_1", "finish": "stop" });
    let (text, reasoning) = ("ses_a:msg_1:text", "ses_a:msg_1:reasoning:0");
    for whole in ["Draft expanded", "D", "Replacement", ""] {
        let mut shown = Shown::new();
        shown.step(SESSION, "msg_1");
        for (what, id) in [("reasoning", reasoning), ("text", text)] {
            shown.writes(&format!("{what}.delta"), "msg_1", 0, "Draft");
            assert_eq!(shown.text(id), ("Draft", ItemStatus::InProgress));
            shown.writes(&format!("{what}.ended"), "msg_1", 0, whole);
        }
        shown.own("session.step.ended", ended.clone());
        for id in [reasoning, text] {
            if whole.is_empty() {
                assert!(shown.find(id).is_none(), "{id}");
            } else {
                assert_eq!(shown.text(id), (whole, ItemStatus::Completed));
            }
        }
    }

    // Another text of the message takes the place of one that was taken back.
    let mut shown = Shown::new();
    shown.step(SESSION, "msg_1");
    shown.writes("text.delta", "msg_1", 0, "Draft");
    shown.writes("text.ended", "msg_1", 0, "");
    shown.writes("text.delta", "msg_1", 1, "Real");
    assert_eq!(shown.text(text), ("Real", ItemStatus::InProgress));

    // Without an end, what was written is all there is.
    shown.own("session.step.ended", ended);
    assert_eq!(shown.text(text), ("Real", ItemStatus::Completed));
}

#[test]
fn a_call_is_told_from_its_first_input_to_its_end() {
    let mut shown = Shown::new();
    let id = "ses_a:tool:call_1";
    shown.step(SESSION, "msg_1");
    shown.tool("input.started", CALL, json!({ "name": "shell" }));
    assert_eq!(shown.status(id), ItemStatus::Pending);
    for delta in ["{\"command\"", ":\"make\"}"] {
        shown.tool("input.delta", CALL, json!({ "delta": delta }));
    }
    let input = "{\"command\":\"make\"}";
    assert_eq!(shown.call(id).input_streaming.as_deref(), Some(input));
    assert_eq!(shown.call(id).input, None);

    let input = json!({ "command": "make" });
    shown.tool("called", CALL, json!({ "input": input }));
    assert_eq!(shown.status(id), ItemStatus::InProgress);
    assert_eq!(shown.call(id).input_streaming, None);
    assert!(shown.call(id).input.is_some());

    shown.succeeds(CALL, "built", json!({ "status": "completed", "exit": 0 }));
    assert_eq!(shown.status(id), ItemStatus::Completed);
    assert_eq!(shown.call(id).output.as_deref(), Some("built"));

    // Told again, it stays as it is.
    let before = shown.items.clone();
    shown.tool("called", CALL, json!({ "input": input }));
    shown.runs_in(CALL, "sh_1");
    assert_eq!(shown.items, before);
}

#[test]
fn what_a_command_writes_is_read_while_it_runs() {
    let mut shown = Shown::new();
    let id = "ses_a:tool:call_1";
    let shell = |cursor| vec![("sh_1".to_owned(), cursor)];
    shown.step(SESSION, "msg_1");
    shown.calls(CALL, "shell", json!({ "command": "make" }));
    assert!(shown.projector.running_shells().is_empty());
    shown.runs_in(CALL, "sh_1");
    assert_eq!(shown.projector.running_shells(), shell(0));

    shown.reads("sh_1", "one\n", 4);
    shown.reads("sh_1", "", 4);
    shown.reads("sh_2", "another's\n", 10);
    assert_eq!(shown.call(id).output.as_deref(), Some("one\n"));
    assert_eq!(shown.projector.running_shells(), shell(4));

    // A long one keeps its end, whole characters of it.
    let long = format!("{}x", "é".repeat(40_000));
    shown.reads("sh_1", &long, 80_005);
    let kept = shown.call(id).output.clone().unwrap();
    assert!(!kept.is_empty() && kept.len() < 64 * 1024 && long.ends_with(&kept));
    shown.reads("sh_1", "\nend", 80_009);
    assert_eq!(shown.call(id).output, Some(format!("{kept}\nend")));

    shown.succeeds(CALL, "all of it", json!({ "status": "completed" }));
    assert!(shown.projector.running_shells().is_empty());
    shown.reads("sh_1", "too late", 80_017);
    assert_eq!(shown.call(id).output.as_deref(), Some("all of it"));
}

#[test]
fn a_failure_is_an_error_and_a_stop_is_not() {
    let mut shown = Shown::new();
    let fails = |shown: &mut Shown, id: &str, kind: &str| {
        shown.step(SESSION, id);
        shown.writes("text.delta", id, 0, "Hel");
        let error = json!({ "type": kind, "message": "no luck" });
        let data = json!({ "assistantMessageID": id, "error": error });
        shown.own("session.step.failed", data);
        shown.own("session.execution.failed", json!({ "error": error }));
    };
    fails(&mut shown, "msg_1", "provider.internal");
    match &shown.item("ses_a:msg_1:error").body {
        ItemBody::Error { failure } => assert_eq!(failure.message, "no luck"),
        other => panic!("not an error: {other:?}"),
    }
    assert_eq!(shown.items.len(), 2);

    fails(&mut shown, "msg_2", "aborted");
    let text = shown.text("ses_a:msg_2:text");
    assert_eq!(text, ("Hel", ItemStatus::Completed));
    assert_eq!(shown.items.len(), 3);
}

#[test]
fn a_step_that_is_tried_again_goes_on_with_its_message() {
    let mut shown = Shown::new();
    shown.step(SESSION, "msg_1");
    let wait = json!({
        "assistantMessageID": "msg_1", "attempt": 1, "at": 2_000,
        "error": { "type": "provider.rate-limit", "message": "slow down" },
    });
    shown.own("session.retry.scheduled", wait);
    shown.step(SESSION, "msg_1");
    shown.writes("text.delta", "msg_1", 0, "Hello");
    let text = shown.text("ses_a:msg_1:text");
    assert_eq!(text, ("Hello", ItemStatus::InProgress));
    assert_eq!(shown.items.len(), 1);
}

#[test]
fn a_run_the_output_limit_ended_says_so() {
    let mut shown = Shown::new();
    let error = json!({ "type": "output-limit", "message": "too long, twice" });
    shown.own("session.execution.failed", json!({ "error": error }));
    match &shown.item(&format!("{}:error", shown.last_row())).body {
        ItemBody::Error { failure } => assert_eq!(failure.message, "too long, twice"),
        other => panic!("not an error: {other:?}"),
    }
}

/// A sub-agent runs a command; the call that launched it has returned.
fn with_sub_agent() -> Shown {
    let mut shown = Shown::new();
    let at = json!({ "directory": "/project" });
    let input = json!({ "description": "count", "prompt": "Count", "agent": "general" });
    let works = json!({ "sessionID": CHILD, "status": "running" });
    shown.step(SESSION, "msg_1");
    shown.calls(CALL, "subagent", input);
    let created = json!({ "parentID": SESSION, "location": at });
    shown.event_of(CHILD, "session.created", created);
    shown.tool("progress", CALL, json!({ "metadata": works }));
    shown.job("running");
    shown.succeeds(CALL, "It works in the background.", works);
    shown.step(CHILD, "msg_2");
    shown.calls(CHILD_CALL, "shell", json!({ "command": "rm out" }));
    shown
}

#[test]
fn a_sub_agent_works_under_the_call_that_launched_it() {
    let mut shown = with_sub_agent();
    let launch = "ses_a:tool:call_1";
    let agent = "ses_a:tool:call_1:subagent";
    let step = "ses_a:tool:call_1:child:tool:0";
    let job = "ses_a:job:ses_b@1000";
    let launch_id = Some(shown.item(launch).id.clone());

    assert_eq!(shown.status(launch), ItemStatus::Completed);
    match &shown.item(agent).body {
        ItemBody::Subagent {
            child_session_id, ..
        } => assert_eq!(child_session_id.as_deref(), Some(CHILD)),
        other => panic!("not a sub-agent: {other:?}"),
    }
    match &shown.item(job).body {
        ItemBody::BackgroundTask { tool_call, .. } => assert_eq!(*tool_call, launch_id),
        other => panic!("not background work: {other:?}"),
    }
    assert_eq!(shown.item(step).parent_id, launch_id);
    for id in [agent, step, job] {
        assert_eq!(shown.status(id), ItemStatus::InProgress, "{id}");
    }

    // The turn may be over long before it is.
    shown.projector.set_turn(None);
    shown.succeeds(CHILD_CALL, "gone", json!({ "status": "completed" }));
    shown.job("completed");
    let note = json!({
        "text": "<subagent state=\"completed\">\nThree.\n</subagent>",
        "description": "count",
        "metadata": { "source": "subagent", "childID": CHILD, "state": "completed" },
    });
    shown.delivers("msg_3", "synthetic", note);
    for id in [agent, step, job] {
        assert_eq!(shown.status(id), ItemStatus::Completed, "{id}");
    }
    assert_eq!(shown.call(launch).output.as_deref(), Some("Three."));
    let turn_id = Some(TurnId::new("t1"));
    assert!(shown.items.iter().all(|item| item.turn_id == turn_id));
    assert_eq!(shown.items.len(), 4);
}

/// A call a stored message has, which came to `output`.
fn made(id: &str, name: &str, output: &str, metadata: Value) -> Value {
    json!({
        "type": "tool", "id": id, "name": name, "time": { "created": 1_000 },
        "state": {
            "status": "completed", "content": [{ "type": "text", "text": output }],
            "input": { "description": "dig", "prompt": "Dig", "agent": "general" },
            "metadata": metadata,
        },
    })
}

/// The conversation was opened again, and the agent sends a sub-agent it had
/// before on.
fn with_sub_agent_from_before() -> Shown {
    let mut shown = Shown::new();
    let launch: At = (SESSION, "msg_5", "call_5");
    let input = json!({
        "sessionID": CHILD, "description": "count", "prompt": "Go on", "agent": "general",
    });
    let works = json!({ "sessionID": CHILD, "status": "running" });
    shown.step(SESSION, "msg_5");
    shown.calls(launch, "subagent", input);
    shown.tool("progress", launch, json!({ "metadata": works }));
    shown.job("running");
    shown
}

/// What the calls of that sub-agent came to, by their places.
fn places(shown: &Shown) -> Vec<String> {
    let ids = (0..).map(|place| format!("ses_a:tool:call_5:child:tool:{place}"));
    ids.take_while(|id| shown.find(id).is_some())
        .map(|id| shown.call(&id).output.clone().unwrap_or_default())
        .collect()
}

#[test]
fn a_sub_agent_from_before_goes_on_counting_its_calls() {
    let before = json!([
        made("call_2", "shell", "one", json!({ "exit": 0 })),
        // It has no item, and no place.
        made("call_3", "subagent", "It works.", json!({ "sessionID": "ses_c" })),
        made("call_4", "shell", "two", json!({ "exit": 0 })),
    ]);
    let rows = json!([
        { "id": "msg_1", "type": "user", "text": "Count", "time": { "created": 900 } },
        unfinished_row("msg_2", before),
        unfinished_row("msg_6", json!([made("call_6", "shell", "three", json!({ "exit": 0 }))])),
    ]);
    let rows: Vec<SessionMessage> = serde_json::from_value(rows).unwrap();

    let mut shown = with_sub_agent_from_before();
    assert!(shown.projector.unread_sub_agents().is_empty());
    let lists = |shown: &mut Shown, message: &'static str, call: &'static str, output: &str| {
        shown.step(CHILD, message);
        shown.calls((CHILD, message, call), "shell", json!({ "command": "ls" }));
        shown.succeeds((CHILD, message, call), output, json!({ "exit": 0 }));
        let ended = json!({ "assistantMessageID": message, "finish": "tool-calls" });
        shown.event_of(CHILD, "session.step.ended", ended);
    };
    lists(&mut shown, "msg_6", "call_6", "three");
    assert!(places(&shown).is_empty(), "their places aren't known");
    assert_eq!(shown.projector.unread_sub_agents(), [CHILD]);

    let outs = shown.projector.sub_agent_messages(CHILD, &rows);
    shown.show(outs);
    assert_eq!(places(&shown), ["one", "two", "three"]);
    assert!(shown.projector.unread_sub_agents().is_empty());
    lists(&mut shown, "msg_7", "call_7", "four");
    assert_eq!(places(&shown), ["one", "two", "three", "four"]);
    assert!(shown.projector.unread_sub_agents().is_empty());

    // After a break all of it is read again, while the next message is written.
    shown.step(CHILD, "msg_8");
    let mut again = at_work(1_000);
    again.messages.push((CHILD.to_owned(), rows));
    assert_eq!(shown.catches_up(&again), 0);
    lists(&mut shown, "msg_8", "call_8", "five");
    assert_eq!(places(&shown), ["one", "two", "three", "four", "five"]);
}

#[test]
fn a_sub_agents_message_that_begins_anew_goes_on_whenever_the_rest_is_read() {
    let running = json!({
        "type": "tool", "id": "call_6", "name": "shell", "time": { "created": 1_000 },
        "state": { "status": "running", "input": { "command": "ls" }, "metadata": {} },
    });
    let rows = json!([
        unfinished_row("msg_2", json!([made("call_2", "shell", "one", json!({ "exit": 0 }))])),
        unfinished_row("msg_6", json!([running])),
    ]);
    let rows: Vec<SessionMessage> = serde_json::from_value(rows).unwrap();
    let read = |shown: &mut Shown| {
        let outs = shown.projector.sub_agent_messages(CHILD, &rows);
        shown.show(outs);
    };
    for read_first in [true, false] {
        let mut shown = with_sub_agent_from_before();
        // The sub-agent didn't run yet when that was asked for.
        let mut still = at_work(1_000);
        still.running.retain(|session| session != CHILD);
        still.messages.push((CHILD.to_owned(), rows[1..].to_vec()));
        shown.catches_up(&still);
        assert_eq!(shown.projector.unread_sub_agents(), [CHILD]);

        if read_first {
            read(&mut shown);
        }
        shown.step(CHILD, "msg_6");
        if !read_first {
            read(&mut shown);
        }
        let second = "ses_a:tool:call_5:child:tool:1";
        assert_eq!(shown.status(second), ItemStatus::InProgress);
        for (call, output) in [("call_6", "two"), ("call_7", "three")] {
            let at: At = (CHILD, "msg_6", call);
            shown.calls(at, "shell", json!({ "command": "ls" }));
            shown.succeeds(at, output, json!({ "exit": 0 }));
        }
        assert_eq!(places(&shown), ["one", "two", "three"]);
        assert_eq!(shown.status(second), ItemStatus::Completed);
    }
}

#[test]
fn a_sub_agents_call_keeps_its_place_when_its_message_begins_anew() {
    let mut shown = with_sub_agent();
    // The sub-agent didn't run yet when that was asked for.
    let mut still = at_work(1_000);
    still.running.retain(|session| session != CHILD);
    shown.catches_up(&still);
    shown.step(CHILD, "msg_2");
    shown.calls(CHILD_CALL, "shell", json!({ "command": "rm out" }));
    shown.succeeds(CHILD_CALL, "gone", json!({ "exit": 0 }));
    let step = shown.call("ses_a:tool:call_1:child:tool:0");
    assert_eq!(step.output.as_deref(), Some("gone"));
    assert!(shown.find("ses_a:tool:call_1:child:tool:1").is_none());
}

#[test]
fn the_note_on_a_command_is_let_go_of_once_its_call_has_it() {
    let mut shown = Shown::new();
    let started = "It runs in the background.";
    shown.step(SESSION, "msg_1");
    shown.calls(CALL, "shell", json!({ "command": "make" }));
    let runs = json!({ "status": "running", "shellID": "sh_1" });
    shown.succeeds(CALL, started, runs);
    let part = shown.projector.calls[0].stored_part();
    let ended = json!({ "assistantMessageID": "msg_1", "finish": "tool-calls" });
    shown.own("session.step.ended", ended);
    let note = json!({
        "text": "<shell id=\"sh_1\" state=\"completed\" command=\"make\">\nbuilt\n</shell>",
        "description": "make",
        "metadata": {
            "source": "shell", "shellID": "sh_1", "jobID": "sh_1", "state": "completed", "exit": 0,
        },
    });
    shown.delivers("msg_2", "synthetic", note);
    let output = shown.call("ses_a:tool:call_1").output.as_deref();
    assert_eq!(output, Some("built"));
    let read = v2_child_call(&part, &shown.projector.notes).unwrap();
    assert_eq!(read.output_preview.as_deref(), Some(started));
}

#[test]
fn a_sub_agent_that_is_stopped_ends_without_a_note() {
    let mut shown = with_sub_agent();
    shown.job("cancelled");
    shown.event_of(
        CHILD,
        "session.execution.interrupted",
        json!({ "reason": "user" }),
    );
    for id in [
        "ses_a:tool:call_1:subagent",
        "ses_a:tool:call_1:child:tool:0",
        "ses_a:job:ses_b@1000",
    ] {
        assert_eq!(shown.status(id), ItemStatus::Cancelled, "{id}");
    }
}

#[test]
fn a_request_belongs_to_the_call_that_asks() {
    let mut shown = with_sub_agent();
    let own: At = (SESSION, "msg_1", "call_3");
    shown.calls(own, "shell", json!({ "command": "ls" }));
    shown.asks("per_1", own);
    shown.asks("per_2", CHILD_CALL);
    // A sub-agent of the sub-agent, which has no item of its own.
    let nested: At = (CHILD, "msg_2", "call_4");
    let input = json!({ "description": "dig", "prompt": "Dig", "agent": "general" });
    shown.calls(nested, "subagent", input);
    let created = json!({ "parentID": CHILD, "location": { "directory": "/project" } });
    shown.event_of("ses_c", "session.created", created);
    let metadata = json!({ "sessionID": "ses_c" });
    shown.tool("progress", nested, json!({ "metadata": metadata }));
    shown.asks("per_3", ("ses_c", "msg_9", "call_9"));

    let requests = shown.broker.open_requests();
    let belongs: Vec<_> = requests
        .iter()
        .map(|request| {
            let item = request.item_id.as_ref().unwrap().as_str();
            (item, request.outlives_turn, request.turn_id.is_some())
        })
        .collect();
    let of = "s0:opencode:ses_a:tool";
    let [own, child, further] = [
        format!("{of}:call_3"),
        format!("{of}:call_1:child:tool:0"),
        format!("{of}:call_1"),
    ];
    assert_eq!(
        belongs,
        [
            (own.as_str(), false, true),
            (child.as_str(), true, true),
            (further.as_str(), true, true),
        ]
    );

    // The end of its execution takes along what the sub-agent asks.
    shown.event_of(CHILD, "session.execution.succeeded", json!({}));
    assert_eq!(shown.waiting(), ["per_1", "per_3"]);
}

#[test]
fn what_a_sub_agents_own_one_asks_is_shown_though_it_began_in_a_break() {
    let further = "ses_c";
    let launch = json!({
        "type": "tool", "id": "call_3", "name": "subagent", "time": { "created": 1_000 },
        "state": {
            "status": "completed", "content": [{ "type": "text", "text": "It works." }],
            "input": { "description": "dig", "prompt": "Dig", "agent": "general" },
            "metadata": { "sessionID": further, "status": "running" },
        },
    });
    let launched = unfinished_row("msg_3", json!([launch]));
    let job = agent_job(further, CHILD, "running", 2_000);
    // The list of jobs names it, or else the call that launched it.
    for (job, rows) in [(Some(job), json!([])), (None, json!([launched]))] {
        let mut shown = with_sub_agent();
        let mut still = at_work(1_000);
        still.running.push(further.to_owned());
        still.permissions.push(waits("per_1", further));
        still.messages.insert(0, (further.to_owned(), Vec::new()));
        let rows = serde_json::from_value(rows).unwrap();
        still.messages.push((CHILD.to_owned(), rows));
        still.jobs = job.map(|job| {
            let mut jobs = still.jobs.take().unwrap_or_default();
            jobs.push(serde_json::from_value(job).unwrap());
            jobs
        });
        shown.catches_up(&still);
        assert_eq!(shown.waiting(), ["per_1"]);
        assert_eq!(shown.catches_up(&still), 0);

        // It goes with what asks, not with the turn.
        assert!(shown.broker.end_turn(&TurnId::new("t1")).is_empty());
        shown.event_of(further, "session.execution.succeeded", json!({}));
        assert!(shown.waiting().is_empty());
    }
}

#[test]
fn an_mcp_servers_form_waits_whichever_turn_ends() {
    let form = |id: &str| {
        let fields = json!([{ "key": "ok", "type": "boolean" }]);
        json!({ "id": id, "sessionID": GLOBAL_SESSION, "title": "Sign in", "fields": fields })
    };
    let mut shown = with_sub_agent();
    let mut still = at_work(1_000);
    still.forms.push(PlacedForm {
        at: LocationRef::new("/project"),
        form: serde_json::from_value(form("frm_1")).unwrap(),
    });
    shown.catches_up(&still);
    shown.event("form.created", json!({ "form": form("frm_2") }));

    // It may be the sub-agent that needs them.
    assert!(shown.broker.end_turn(&TurnId::new("t1")).is_empty());
    assert_eq!(shown.waiting(), ["frm_1", "frm_2"]);

    // One is answered elsewhere, the other is gone after another break.
    shown.event("form.replied", json!({ "id": "frm_2" }));
    assert_eq!(shown.waiting(), ["frm_1"]);
    shown.catches_up(&at_work(1_000));
    assert!(shown.waiting().is_empty());
}

#[test]
fn a_form_whose_answer_does_not_fit_is_asked_again() {
    let form = json!({
        "id": "frm_1", "sessionID": SESSION, "title": "Deploy",
        "fields": [{ "key": "count", "type": "integer", "required": true }],
    });
    let mut shown = with_sub_agent();
    let mut still = at_work(1_000);
    still.forms.push(PlacedForm {
        at: LocationRef::new("/project"),
        form: serde_json::from_value(form).unwrap(),
    });
    shown.catches_up(&still);
    let count = |value: Value| RequestAnswer::Form {
        values: [("count".to_owned(), value)].into(),
    };
    assert!(shown.answers("frm_1", count(json!("two"))).is_empty());
    assert_eq!(shown.waiting(), ["frm_1:1"]);
    // OpenCode never got it, and what it said is kept nowhere.
    let mut told = shown.host.log().events;
    told.retain(|event| !matches!(event, AgentEvent::RequestOpen { .. }));
    let withdrawn = AgentEvent::RequestWithdrawn {
        request_id: RequestId::new("frm_1"),
        cause: CancelCause::Other,
    };
    assert_eq!(told, [withdrawn]);
    let (first, by) = (RequestId::new("frm_1"), AnswerOrigin::User);
    let late = shown.broker.answer(FENCE, &first, count(json!(2)), by);
    assert!(matches!(late, Err(AnswerError::Withdrawn { .. })), "{late:?}");
    match &shown.broker.open_requests()[0].payload {
        RequestPayload::Form { message, .. } => assert!(message.starts_with("count "), "{message}"),
        other => panic!("not a form: {other:?}"),
    }
    // It is the same form after another break.
    assert_eq!(shown.catches_up(&still), 0);

    let replies = shown.answers("frm_1:1", count(json!(2)));
    match replies.as_slice() {
        [Out::Reply(Reply::Form { form, answer, .. })] => {
            assert_eq!((form.as_str(), &answer.0["count"]), ("frm_1", &json!(2)));
        }
        other => panic!("not the answer: {other:?}"),
    }
    assert!(shown.waiting().is_empty());
}

#[test]
fn other_conversations_are_not_told_of() {
    let mut shown = Shown::new();
    let created = json!({ "parentID": "ses_y", "location": { "directory": "/project" } });
    shown.event_of("ses_z", "session.created", created);
    shown.step("ses_z", "msg_1");
    let call: At = ("ses_z", "msg_1", "call_1");
    shown.calls(call, "shell", json!({ "command": "ls" }));
    assert!(shown.items.is_empty());

    // Nobody would see what it asks: that is declined.
    let mut data = permission("per_1", call.1, call.2);
    data["sessionID"] = json!(call.0);
    let frame = json!({ "id": "evt_1", "created": 1, "type": "permission.asked", "data": data });
    let outs = shown.projector.apply(&Event::read(frame).unwrap());
    let [Out::Reply(Reply::Permission { reply, .. }), Out::Unattended { session, .. }] = &outs[..]
    else {
        panic!("{outs:?}");
    };
    assert_eq!((*reply, session.as_str()), (PermissionReply::Reject, "ses_z"));
}

#[test]
fn a_command_the_user_ran_is_an_item_from_its_start() {
    let mut shown = Shown::new();
    let mut shell = json!({ "id": "sh_1", "status": "running", "command": "ls" });
    shown.own("session.shell.started", json!({ "shell": shell }));
    let id = shown.last_row();
    assert_eq!(shown.status(&id), ItemStatus::InProgress);
    shell["status"] = json!("exited");
    shell["exit"] = json!(0);
    let output = json!({ "output": "a.txt", "cursor": 5, "size": 5, "truncated": false });
    let data = json!({ "shell": shell, "output": output });
    shown.own("session.shell.ended", data);
    assert_eq!(shown.status(&id), ItemStatus::Completed);
    assert_eq!(shown.call(&id).output.as_deref(), Some("a.txt"));
}

#[test]
fn a_compaction_runs_and_ends_or_never_was() {
    let mut shown = Shown::new();
    shown.own("session.compaction.started", json!({ "reason": "auto" }));
    let id = shown.last_row();
    assert_eq!(shown.status(&id), ItemStatus::InProgress);
    let ended = json!({ "reason": "auto", "text": "We built a boat" });
    shown.own("session.compaction.ended", ended);
    assert_eq!(shown.status(&id), ItemStatus::Completed);
    let body = format!("{:?}", shown.item(&id).body);
    assert!(body.contains("We built a boat"), "{body}");

    // One the user asked for goes by what they sent.
    let started = json!({ "reason": "manual", "inputID": "msg_8" });
    shown.own("session.compaction.started", started);
    assert_eq!(shown.status("ses_a:msg_8"), ItemStatus::InProgress);
    let stopped = json!({ "reason": "user" });
    shown.own("session.execution.interrupted", stopped);
    assert!(shown.find("ses_a:msg_8").is_none());

    let error = json!({ "type": "compaction", "message": "nothing to compact" });
    let failed = json!({ "reason": "manual", "inputID": "msg_9", "error": error });
    shown.own("session.compaction.failed", failed);
    assert_eq!(shown.status("ses_a:msg_9"), ItemStatus::Failed);
}

#[test]
fn what_a_rewind_took_says_nothing_more() {
    let mut shown = Shown::new();
    shown.step(SESSION, "msg_1");
    shown.calls(CALL, "shell", json!({ "command": "make" }));
    shown.runs_in(CALL, "sh_1");
    shown.own("session.revert.committed", json!({ "to": "msg_1" }));
    assert!(shown.projector.running_shells().is_empty());
    let before = shown.items.clone();
    shown.succeeds(CALL, "built", json!({ "status": "completed" }));
    shown.writes("text.delta", "msg_1", 0, "Built.");
    assert_eq!(shown.items, before);
}

#[test]
fn a_text_goes_on_after_a_break_in_the_middle_of_it() {
    let text = "ses_a:msg_1:text";
    let pieces = ["Once", " upon a", " time a", " ship", " set out."];
    let first = |count: usize| pieces[..count].concat();
    let row = |count| unfinished_row("msg_1", json!([{ "type": "text", "text": first(count) }]));
    // The stream broke after the first piece, and the message was read with
    // three. The events since go back to before that, or not.
    for from in 1..=3 {
        let mut shown = Shown::new();
        shown.step(SESSION, "msg_1");
        shown.writes("text.delta", "msg_1", 0, pieces[0]);
        shown.catches_up(&standing(&[SESSION], json!([row(3)])));
        for (at, piece) in pieces.iter().enumerate().skip(from) {
            shown.writes("text.delta", "msg_1", 0, piece);
            let so_far = first((at + 1).max(3));
            let there = (so_far.as_str(), ItemStatus::InProgress);
            assert_eq!(shown.text(text), there, "from {from}");
        }
        shown.writes("text.ended", "msg_1", 0, &first(5));
        let ended = json!({ "assistantMessageID": "msg_1", "finish": "stop" });
        shown.own("session.step.ended", ended);

        let stored: SessionMessage = serde_json::from_value(row(5)).unwrap();
        let notes = V2RowNotes::default();
        let mut history = v2_row_items("s0", SESSION, &stored.stored(0), &notes);
        for item in &mut history {
            item.turn_id = Some(TurnId::new("t1"));
        }
        assert_eq!(shown.items, history, "from {from}");
    }
}

#[test]
fn a_text_that_repeats_itself_is_right_at_its_end() {
    let mut shown = Shown::new();
    let text = "ses_a:msg_1:text";
    let row = unfinished_row("msg_1", json!([{ "type": "text", "text": "no no" }]));
    shown.catches_up(&standing(&[SESSION], json!([row])));
    // Whether this one is in what was read can't be told.
    shown.writes("text.delta", "msg_1", 0, " no");
    assert_eq!(shown.text(text), ("no no", ItemStatus::InProgress));
    shown.writes("text.ended", "msg_1", 0, "no no no");
    assert_eq!(shown.text(text), ("no no no", ItemStatus::Completed));
}

#[test]
fn a_text_that_was_not_read_after_a_break_is_whole_at_its_end() {
    let mut shown = Shown::new();
    let text = "ses_a:msg_1:text";
    shown.step(SESSION, "msg_1");
    shown.writes("text.delta", "msg_1", 0, "Hel");
    shown.catches_up(&standing(&[SESSION], json!([])));
    shown.writes("text.delta", "msg_1", 0, " you?");
    assert_eq!(shown.text(text), ("Hel", ItemStatus::InProgress));
    shown.writes("text.ended", "msg_1", 0, "Hello, how are you?");
    let whole = ("Hello, how are you?", ItemStatus::Completed);
    assert_eq!(shown.text(text), whole);

    // So it is when it turned out shorter.
    let mut short = Shown::new();
    short.step(SESSION, "msg_1");
    short.writes("text.delta", "msg_1", 0, "Hello, hello");
    let row = json!([{ "type": "text", "text": "Hello" }, { "type": "text", "text": "" }]);
    short.catches_up(&standing(&[SESSION], json!([unfinished_row("msg_1", row)])));
    assert_eq!(short.text(text), ("Hello", ItemStatus::Completed));

    // One that starts afterwards comes as it is written.
    shown.writes("text.started", "msg_1", 1, "");
    shown.writes("text.delta", "msg_1", 1, "Well");
    let both = "Hello, how are you?\n\nWell";
    assert_eq!(shown.text(text), (both, ItemStatus::InProgress));
}

#[test]
fn a_text_that_ended_in_a_break_is_whole_while_a_call_still_runs() {
    let text = "ses_a:msg_1:text";
    for whole in ["Draft", ""] {
        let mut shown = Shown::new();
        shown.step(SESSION, "msg_1");
        shown.writes("text.delta", "msg_1", 0, "Draft of it");
        shown.calls(CALL, "shell", json!({ "command": "make" }));
        let content = json!([
            { "type": "text", "text": whole },
            {
                "type": "tool", "id": "call_1", "name": "shell",
                "state": { "status": "running", "input": { "command": "make" }, "metadata": {} },
                "time": { "created": 1_001, "ran": 1_002 },
            },
        ]);
        let mut row = unfinished_row("msg_1", content);
        row["time"]["streamed"] = json!(1_003);
        shown.catches_up(&standing(&[SESSION], json!([row])));
        assert_eq!(shown.status("ses_a:tool:call_1"), ItemStatus::InProgress);
        if !whole.is_empty() {
            assert_eq!(shown.text(text), (whole, ItemStatus::Completed));
        }

        shown.succeeds(CALL, "built", json!({ "exit": 0 }));
        let ended = json!({ "assistantMessageID": "msg_1", "finish": "tool-calls" });
        shown.own("session.step.ended", ended);
        if whole.is_empty() {
            assert!(shown.find(text).is_none());
        } else {
            assert_eq!(shown.text(text), (whole, ItemStatus::Completed));
        }
    }
}

#[test]
fn a_reply_that_began_in_a_break_is_shown() {
    let mut shown = Shown::new();
    let content = json!([
        { "type": "reasoning", "text": "", "time": { "created": 1_000 } },
        { "type": "text", "text": "First" },
        { "type": "text", "text": "" },
        {
            "type": "tool", "id": "call_1", "name": "shell",
            "state": { "status": "running", "input": { "command": "make" }, "metadata": {} },
            "time": { "created": 1_001, "ran": 1_002 },
        },
    ]);
    let mut row = unfinished_row("msg_1", content);
    shown.catches_up(&standing(&[SESSION], json!([row])));
    let (text, reasoning) = ("ses_a:msg_1:text", "ses_a:msg_1:reasoning:0");
    assert_eq!(shown.text(text), ("First", ItemStatus::Completed));
    assert_eq!(shown.status("ses_a:tool:call_1"), ItemStatus::InProgress);
    assert_eq!(shown.items.len(), 2);

    // Of a reasoning nothing is stored before it ends.
    shown.writes("reasoning.delta", "msg_1", 0, "but");
    assert_eq!(shown.items.len(), 2);
    shown.writes("reasoning.ended", "msg_1", 0, "All but");
    assert_eq!(shown.text(reasoning), ("All but", ItemStatus::Completed));
    shown.writes("text.delta", "msg_1", 1, "Sec");
    let both = ("First\n\nSec", ItemStatus::InProgress);
    assert_eq!(shown.text(text), both);

    // After another break the command says where it runs.
    row["content"][3]["state"]["metadata"] = json!({ "shellID": "sh_1" });
    shown.catches_up(&standing(&[SESSION], json!([row])));
    let shells = shown.projector.running_shells();
    assert_eq!(shells, [("sh_1".to_owned(), 0)]);
    shown.succeeds(CALL, "built", json!({ "status": "completed" }));
    assert_eq!(shown.status("ses_a:tool:call_1"), ItemStatus::Completed);
}

#[test]
fn a_reply_that_began_while_things_were_read_is_told_from_its_start() {
    let mut shown = Shown::new();
    let row = unfinished_row("msg_1", json!([{ "type": "text", "text": "" }]));
    // The session ran nothing yet when that was asked for.
    shown.catches_up(&standing(&[], json!([row])));
    shown.step(SESSION, "msg_1");
    shown.writes("text.started", "msg_1", 0, "");
    shown.writes("text.delta", "msg_1", 0, "Hello");
    let text = shown.text("ses_a:msg_1:text");
    assert_eq!(text, ("Hello", ItemStatus::InProgress));
}

#[test]
fn an_end_told_again_is_not_the_end_of_what_runs_now() {
    let mut shown = Shown::new();
    let time = json!({ "created": 1_000 });
    let idle = json!({ "id": "msg_end", "type": "idle", "outcome": "succeeded", "time": time });
    let next = unfinished_row("msg_1", json!([{ "type": "text", "text": "Hel" }]));
    shown.catches_up(&standing(&[SESSION], json!([idle, next])));
    // What ended before the messages were read is told only now.
    let ended = json!({
        "id": "evt_end", "created": 1_000, "type": "session.execution.succeeded",
        "data": { "sessionID": SESSION },
    });
    let ended = Event::read(ended).unwrap();
    assert!(shown.projector.apply(&ended).is_empty());
    shown.writes("text.delta", "msg_1", 0, "lo");
    let text = "ses_a:msg_1:text";
    assert_eq!(shown.text(text), ("Hello", ItemStatus::InProgress));
    shown.own("session.execution.succeeded", json!({}));
    assert_eq!(shown.text(text), ("Hello", ItemStatus::Completed));

    // An end no event told of, which the driver found out by asking.
    let reason = InterruptReason::User;
    let body = EventBody::ExecutionInterrupted(ExecutionInterrupted { reason });
    let found_out = Event::told(SESSION, body);
    for (message, call) in [("msg_2", "call_2"), ("msg_3", "call_3")] {
        shown.step(SESSION, message);
        shown.calls((SESSION, message, call), "shell", json!({ "command": "make" }));
        let outs = shown.projector.apply(&found_out);
        shown.show(outs);
        let id = format!("ses_a:tool:{call}");
        assert_eq!(shown.status(&id), ItemStatus::Cancelled);
    }
}

#[test]
fn a_break_leaves_open_only_what_still_is() {
    let mut shown = with_sub_agent();
    let own: At = (SESSION, "msg_1", "call_3");
    shown.calls(own, "shell", json!({ "command": "ls" }));
    shown.asks("per_1", own);
    shown.asks("per_2", CHILD_CALL);

    // The sub-agent goes on, and asks for something else.
    let still = Standing {
        permissions: vec![waits("per_3", CHILD)],
        jobs: None,
        ..standing(&[CHILD], json!([]))
    };
    assert!(shown.catches_up(&still) > 0);
    assert_eq!(shown.waiting(), ["per_3"]);
    assert_eq!(shown.status("ses_a:tool:call_3"), ItemStatus::Cancelled);
    let work = [
        "ses_a:tool:call_1:subagent",
        "ses_a:tool:call_1:child:tool:0",
        "ses_a:job:ses_b@1000",
    ];
    for id in work {
        assert_eq!(shown.status(id), ItemStatus::InProgress, "{id}");
    }
    assert_eq!(shown.catches_up(&still), 0);

    // Then it is done too.
    shown.catches_up(&standing(&[], json!([])));
    assert!(shown.waiting().is_empty());
    let open = [ItemStatus::Pending, ItemStatus::InProgress];
    assert!(shown.items.iter().all(|item| !open.contains(&item.status)));
}

#[test]
fn a_sub_agent_that_ended_and_works_again_since_a_break_is_another_job() {
    let mut shown = with_sub_agent();
    let mut still = at_work(5_000);
    still.permissions.push(waits("per_1", CHILD));
    // What the first run came to was read.
    let note = json!({
        "id": "msg_3", "type": "synthetic", "time": { "created": 4_000 }, "text": "Three.",
        "metadata": { "source": "subagent", "childID": CHILD, "state": "completed" },
    });
    still.messages[0].1.push(serde_json::from_value(note).unwrap());
    shown.catches_up(&still);
    let (first, second) = ("ses_a:job:ses_b@1000", "ses_a:job:ses_b@5000");
    let agent = "ses_a:tool:call_1:subagent";
    let runs = |shown: &Shown| {
        assert_eq!(shown.status(first), ItemStatus::Completed);
        assert_eq!(shown.status(second), ItemStatus::InProgress);
        assert_eq!(shown.status(agent), ItemStatus::InProgress);
        assert_eq!(shown.waiting(), ["per_1"]);
    };
    runs(&shown);
    assert_eq!(shown.catches_up(&still), 0);

    // The end of the first run is told only now.
    shown.job_since(1_000, "completed");
    runs(&shown);
    shown.job_since(5_000, "cancelled");
    assert_eq!(shown.status(second), ItemStatus::Cancelled);
    assert_eq!(shown.status(agent), ItemStatus::Cancelled);

    // It is the first run's still, now that nothing runs.
    shown.job_since(1_000, "completed");
    assert_eq!(shown.status(agent), ItemStatus::Cancelled);
}

#[test]
fn a_run_that_is_missing_is_over_though_the_one_before_is_listed() {
    let mut shown = with_sub_agent();
    shown.catches_up(&at_work(5_000));
    let second = "ses_a:job:ses_b@5000";
    assert_eq!(shown.status(second), ItemStatus::InProgress);

    // The agent has yet to read what the first came to.
    let first = agent_job(CHILD, SESSION, "completed", 1_000);
    let mut still = standing(&[SESSION], json!([]));
    still.jobs = Some(vec![serde_json::from_value(first).unwrap()]);
    shown.catches_up(&still);
    assert_eq!(shown.status(second), ItemStatus::Completed);
    assert!(shown.projector.background().running().next().is_none());
    assert_eq!(shown.catches_up(&still), 0);
}

#[test]
fn a_session_that_is_gone_leaves_nothing_open() {
    let mut shown = with_sub_agent();
    shown.asks("per_1", CHILD_CALL);
    shown.writes("text.delta", "msg_1", 0, "Hel");
    shown.own("session.compaction.started", json!({ "reason": "auto" }));
    let compaction = shown.last_row();
    assert_eq!(shown.status(&compaction), ItemStatus::InProgress);
    let outs = shown.projector.settle(ItemStatus::Cancelled);
    shown.show(outs);
    assert!(shown.waiting().is_empty());
    assert!(shown.projector.background().running().next().is_none());
    let open = [ItemStatus::Pending, ItemStatus::InProgress];
    assert!(shown.items.iter().all(|item| !open.contains(&item.status)));
    // History has nothing of a compaction that never ended.
    assert!(shown.find(&compaction).is_none());
}
