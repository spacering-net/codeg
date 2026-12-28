use codeg_protocol::agent::{FileOp, StopReason, TurnOrigin, UserMessageSource};
use rusqlite::{params, Connection};
use serde_json::json;

use super::stored::read;
use super::*;

const SEGMENT: &str = "s0";
const SESSION: &str = "sess_a";

fn message(id: &str, data: Value, parts: Vec<Value>) -> Message {
    let parts = parts.into_iter().enumerate().map(|(nth, data)| Part {
        id: format!("{id}_{nth}"),
        data,
    });
    Message {
        id: id.to_owned(),
        created_ms: data["time"]["created"].as_i64().unwrap_or(1_000),
        parts: parts.collect(),
        data,
    }
}

fn text(said: &str) -> Value {
    json!({ "type": "text", "text": said })
}

fn user(id: &str, said: &str) -> Message {
    let data = json!({
        "role": "user",
        "semantics": { "origin": "real_user", "kind": "user_message", "uiVisibility": "visible" },
    });
    message(id, data, vec![text(said)])
}

/// A message for the model alone, from `source`.
fn told(id: &str, source: &str, said: &str) -> Message {
    let data = json!({
        "role": "user", "synthetic": true, "visibility": "model-only", "source": source,
        "semantics": { "origin": "agent_runtime", "source": source, "uiVisibility": "hidden" },
    });
    message(id, data, vec![text(said)])
}

fn reply(id: &str, parts: Vec<Value>) -> Message {
    let data = json!({
        "role": "assistant", "modelId": "glm-5", "finish": "stop",
        "time": { "created": 2_000, "completed": 3_000 },
        "tokens": { "input": 100, "output": 7, "cache": { "read": 60, "write": 10 } },
        "semantics": { "origin": "agent_runtime", "uiVisibility": "visible" },
    });
    message(id, data, parts)
}

fn failed(id: &str, error: Value) -> Message {
    let mut message = reply(id, Vec::new());
    message.data["error"] = error;
    message
}

fn call(id: &str, tool: &str, input: Value, state: Value) -> Value {
    let mut part = json!({
        "type": "tool", "callID": id, "tool": tool, "state": { "input": input }, "metadata": {},
    });
    for (key, value) in state.as_object().unwrap() {
        part["state"][key] = value.clone();
    }
    part
}

fn launch(id: &str, child: &str) -> Value {
    let done = json!({ "status": "completed", "output": "it says" });
    let input = json!({ "description": "look", "subagent_type": "Explore" });
    let mut part = call(id, "Agent", input, done);
    part["metadata"]["childSessionId"] = child.into();
    part
}

fn rows_of(messages: &[Message]) -> Conversation {
    read(messages, &[], &|_| None)
}

fn events(read: &Conversation) -> Vec<AgentEvent> {
    events_of(SEGMENT, SESSION, &read.rows, &read.ends)
}

fn items(read: &Conversation) -> Vec<Item> {
    items_in(events(read)).collect()
}

/// What follows the session in the ids of `items`, with their status.
fn names(items: &[Item]) -> Vec<(&str, ItemStatus)> {
    items
        .iter()
        .map(|item| (item.id.as_str().splitn(4, ':').nth(3).unwrap(), item.status))
        .collect()
}

/// The turns of `events`: id, what began it, how it ended.
fn turns(events: &[AgentEvent]) -> Vec<(&str, TurnOrigin, StopReason)> {
    let mut turns = Vec::new();
    for event in events {
        if let AgentEvent::TurnCompleted {
            turn_id,
            origin,
            stop_reason,
            ..
        } = event
        {
            turns.push((turn_id.as_str(), *origin, *stop_reason));
        }
    }
    turns
}

#[test]
fn each_part_of_a_reply_is_an_item_named_after_its_message() {
    let done = json!({ "status": "completed", "output": "a.txt" });
    let read = rows_of(&[
        user("u1", "look"),
        reply(
            "r1",
            vec![
                json!({ "type": "step-start" }),
                json!({ "type": "reasoning", "text": "hm" }),
                text("I look."),
                call("c1", "Bash", json!({ "command": "ls" }), done),
            ],
        ),
        reply("r2", vec![text("One file."), text("That's all.")]),
    ]);
    let items = items(&read);
    let done = ItemStatus::Completed;
    assert_eq!(
        names(&items),
        [
            ("u1", done),
            ("r1:reasoning:0", done),
            ("r1:text:0", done),
            ("tool:c1", done),
            ("r2:text:0", done),
            ("r2:text:1", done),
        ],
    );
    let events = events(&read);
    let ended = [("u1", TurnOrigin::Prompt, StopReason::EndTurn)];
    assert_eq!(turns(&events), ended);
    assert!(items.iter().all(|item| item.turn_id.as_ref().unwrap().as_str() == "u1"));
}

#[test]
fn a_message_sent_into_a_turn_belongs_to_it() {
    let mut guided = user("u2", "and quickly");
    guided.data["metadata"] = json!({ "turnSteerDelivery": "guide" });
    let read = rows_of(&[user("u1", "look"), guided, reply("r1", vec![text("Yes.")])]);
    let events = events(&read);
    assert_eq!(turns(&events).len(), 1);
    let items = items(&read);
    let ItemBody::UserMessage { source, .. } = &items[1].body else {
        panic!("{:?}", items[1]);
    };
    assert_eq!(*source, UserMessageSource::Steer);
}

#[test]
fn a_turn_ends_the_way_its_reply_says() {
    let stopped = json!({
        "name": "Error", "data": { "code": "model_request_cancelled", "turnResult": "cancelled" },
    });
    let refused = json!({
        "name": "AiSdkModelAdapterError",
        "data": {
            "message": "Too many.", "code": "rate_limited",
            "attribution": { "reason": "rate_limited", "statusCode": 429, "retryable": true },
        },
    });
    let mut cut_short = reply("r4", vec![text("I beg")]);
    cut_short.data["time"]["completed"] = Value::Null;
    let read = rows_of(&[
        user("u1", "a"),
        failed("r1", stopped),
        user("u2", "b"),
        failed("r2", refused),
        user("u3", "c"),
        reply("r3", vec![text("Some")]),
        told("i3", "interrupt_marker", "[Request interrupted by user]"),
        user("u4", "d"),
        cut_short,
        user("u5", "e"),
        reply("r5", vec![text("Done.")]),
    ]);
    let events = events(&read);
    let ends: Vec<StopReason> = turns(&events).iter().map(|(_, _, end)| *end).collect();
    assert_eq!(
        ends,
        [
            StopReason::Cancelled,
            StopReason::Error,
            StopReason::Cancelled,
            StopReason::Cancelled,
            StopReason::EndTurn,
        ],
    );
    let items = items(&read);
    let error = items.iter().find_map(|item| match &item.body {
        ItemBody::Error { failure } => Some((item.id.as_str(), failure)),
        _ => None,
    });
    let (id, failure) = error.unwrap();
    assert_eq!(id, "s0:zcode:sess_a:u2:error");
    assert_eq!(failure.message, "Too many.");
    assert_eq!(failure.native_code.as_deref(), Some("rate_limited"));
    assert!(failure.retryable);
}

/// A call the user refused, one that failed, and one the program went in.
#[test]
fn a_call_ends_the_way_the_user_was_shown() {
    let error = |said: &str| json!({ "status": "error", "error": said });
    let read = rows_of(&[
        user("u1", "a"),
        reply(
            "r1",
            vec![
                call("c1", "Bash", json!({}), error("Permission denied for Bash")),
                call("c2", "Bash", json!({}), error("exit code 1")),
                call("c3", "ExitPlanMode", json!({}), error("Make it shorter")),
                call("c4", "Bash", json!({}), json!({ "status": "running" })),
            ],
        ),
    ]);
    let items = items(&read);
    let shown: Vec<_> = items[1..]
        .iter()
        .map(|item| match &item.body {
            ItemBody::ToolCall(call) => (item.status, call.output.as_deref()),
            body => panic!("{body:?}"),
        })
        .collect();
    assert_eq!(
        shown,
        [
            (ItemStatus::Cancelled, None),
            (ItemStatus::Failed, Some("exit code 1")),
            (ItemStatus::Cancelled, None),
            (ItemStatus::Cancelled, None),
        ],
    );
    let ended = [("u1", TurnOrigin::Prompt, StopReason::Cancelled)];
    assert_eq!(turns(&events(&read)), ended);
}

#[test]
fn an_edit_has_the_patch_that_was_made_when_all_of_it_was_kept() {
    let edited = |truncated: bool| {
        let patch = json!({
            "oldStart": 7, "oldLines": 2, "newStart": 7, "newLines": 2,
            "lines": [" a", "-one", "+two"],
        });
        let display = json!({
            "kind": "file_diff", "filePath": "/p/f.txt", "additions": 1, "deletions": 1,
            "structuredPatch": [patch], "truncated": truncated,
        });
        json!({ "status": "completed", "output": "ok", "metadata": { "display": display } })
    };
    let read = rows_of(&[
        user("u1", "a"),
        reply(
            "r1",
            vec![
                call("c1", "Edit", json!({}), edited(false)),
                call("c2", "Edit", json!({}), edited(true)),
            ],
        ),
    ]);
    let items = items(&read);
    let changes = |item: &Item| match &item.body {
        ItemBody::ToolCall(call) => call.changes.clone(),
        body => panic!("{body:?}"),
    };
    let change = &changes(&items[1])[0];
    assert_eq!((change.op, change.path.as_str()), (FileOp::Update, "/p/f.txt"));
    let hunk = &change.hunks[0];
    assert_eq!((hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines), (7, 2, 7, 2));
    assert_eq!(hunk.lines, [" a", "-one", "+two"]);
    assert!(changes(&items[2]).is_empty());
}

#[test]
fn background_work_that_ended_begins_a_turn_and_completes_its_call() {
    let started = json!({ "status": "completed", "output": "Running in the background" });
    let note = "<task-notification>\n<task-id>exec_1</task-id>\n<tool-use-id>c1</tool-use-id>\n\
                <status>failed</status>\n<summary>exit &lt;1&gt;</summary>\n</task-notification>";
    let read = rows_of(&[
        user("u1", "a"),
        reply("r1", vec![call("c1", "Bash", json!({}), started)]),
        told("n1", "background_task", note),
        reply("r2", vec![text("It failed.")]),
    ]);
    let items = items(&read);
    let done = ItemStatus::Completed;
    assert_eq!(
        names(&items),
        [("u1", done), ("tool:c1", ItemStatus::Failed), ("r2:text:0", done)],
    );
    let ItemBody::ToolCall(call) = &items[1].body else {
        panic!("{:?}", items[1]);
    };
    assert_eq!(call.output.as_deref(), Some("exit <1>"));
    assert_eq!(
        turns(&events(&read)),
        [
            ("u1", TurnOrigin::Prompt, StopReason::EndTurn),
            ("n1", TurnOrigin::Agent, StopReason::EndTurn),
        ],
    );
}

/// One text in two replies is one item, and it has the later one's name.
#[test]
fn a_text_the_output_limit_cut_off_goes_on() {
    let mut first = reply("r1", vec![text("One "), text("two ")]);
    first.data["finish"] = "length".into();
    let read = rows_of(&[
        user("u1", "count"),
        first,
        told("m1", "output_limit", "Go on."),
        reply("r2", vec![text("three."), text("Done.")]),
    ]);
    let items = items(&read);
    let done = ItemStatus::Completed;
    assert_eq!(
        names(&items),
        [("u1", done), ("r1:text:0", done), ("r2:text:0", done), ("r2:text:1", done)],
    );
    let ItemBody::AssistantText { text } = &items[2].body else {
        panic!("{:?}", items[2]);
    };
    assert_eq!(text, "two three.");
}

#[test]
fn a_compaction_is_shown_once_and_one_the_user_asked_for_is_a_turn() {
    let part = json!({
        "type": "timeline", "timelineType": "context_compaction", "status": "completed",
        "operationId": "cmp_1", "trigger": "manual", "phase": "standalone_turn",
        "preCompactTokenCount": 900, "truePostCompactTokenCount": 90,
    });
    let again = json!({
        "type": "compaction", "operationId": "cmp_1", "timelineStatus": "completed",
        "trigger": "manual", "preCompactTokenCount": 900, "truePostCompactTokenCount": 90,
    });
    let mut summary = told("s1", "", "This session is being continued");
    summary.data["semantics"]["kind"] = "compact_summary".into();
    let read = rows_of(&[
        user("u1", "a"),
        reply("r1", vec![text("Yes.")]),
        reply("k1", vec![part, again]),
        summary,
    ]);
    let items = items(&read);
    let done = ItemStatus::Completed;
    let shown = [("u1", done), ("r1:text:0", done), ("compact:cmp_1", done)];
    assert_eq!(names(&items), shown);
    assert_eq!(
        turns(&events(&read)),
        [
            ("u1", TurnOrigin::Prompt, StopReason::EndTurn),
            ("k1", TurnOrigin::Prompt, StopReason::EndTurn),
        ],
    );
}

#[test]
fn a_list_of_things_to_do_stands_behind_the_call_that_made_it() {
    let todos = json!({ "todos": [
        { "content": "read", "status": "completed" },
        { "content": "write", "status": "in_progress" },
    ] });
    let done = json!({ "status": "completed", "output": "ok" });
    let read = rows_of(&[
        user("u1", "a"),
        reply("r1", vec![call("c1", "TodoWrite", todos, done)]),
    ]);
    let items = items(&read);
    let list = &items[2];
    assert_eq!(list.id.as_str(), "s0:zcode:sess_a:tool:c1:todo");
    assert_eq!(list.parent_id.as_ref(), Some(&items[1].id));
    let ItemBody::Todo { entries } = &list.body else {
        panic!("{list:?}");
    };
    assert_eq!(entries.len(), 2);
}

/// The cards of a goal: set, sent on by a check, reached at the second.
#[test]
fn a_goal_is_told_of_by_its_cards() {
    let mut set = user("u1", "/goal tidy up");
    set.data["metadata"] = json!({ "inputIntent": { "kind": "sendGoalCommand" } });
    let check = |round: u64, passed: bool, anchor: &str| {
        json!({
            "targetId": "t1", "verificationId": format!("v{round}"), "goalIteration": round,
            "status": "completed", "anchorAssistantMessageId": anchor,
            "verification": { "passed": passed, "reason": "I looked" },
        })
    };
    let messages = [
        set,
        told("g1", "goal-continuation", "Go on."),
        reply("r1", vec![text("Some.")]),
        told("g2", "goal-continuation", "Go on."),
        reply("r2", vec![text("All.")]),
    ];
    let checks = [check(1, false, "r1"), check(2, true, "r2")];
    let mut read = read(&messages, &checks, &|_| None);
    read.rows = with_goal_cards(read.rows, Some("complete"));
    let items = items(&read);
    let done = ItemStatus::Completed;
    assert_eq!(
        names(&items),
        [
            ("u1", done),
            ("goal:u1", done),
            ("r1:text:0", done),
            ("goal:t1_1", done),
            ("r2:text:0", done),
            ("goal:t1_2", done),
        ],
    );
    assert_eq!(
        turns(&events(&read)),
        [
            ("u1", TurnOrigin::Prompt, StopReason::EndTurn),
            ("g1", TurnOrigin::Agent, StopReason::EndTurn),
            ("g2", TurnOrigin::Agent, StopReason::EndTurn),
        ],
    );
}

/// The program went while it checked, and the round was over by then.
#[test]
fn a_check_that_never_ended_stops_no_round() {
    let mut check = reply("k1", vec![json!({
        "type": "timeline", "timelineType": "goal_verification", "status": "started",
        "targetId": "t1", "verificationId": "v1", "goalIteration": 1, "anchorMessageId": "r1",
    })]);
    check.data["time"] = json!({ "created": 2_000 });
    let read = rows_of(&[
        user("u1", "a"),
        told("g1", "goal-continuation", "Go on."),
        reply("r1", vec![text("Some.")]),
        check,
    ]);
    assert_eq!(
        turns(&events(&read)),
        [
            ("u1", TurnOrigin::Prompt, StopReason::EndTurn),
            ("g1", TurnOrigin::Agent, StopReason::EndTurn),
        ],
    );
}

/// The user stopped it, and had it go on later: the card closes and opens again.
#[test]
fn a_goal_that_was_paused_closes_its_card() {
    let mut set = user("u1", "/goal tidy up");
    set.data["metadata"] = json!({ "inputIntent": { "kind": "sendGoalCommand" } });
    let messages = [
        set,
        told("g1", "goal-continuation", "Go on."),
        reply("r1", vec![text("Some.")]),
        told("g2", "goal-continuation", "Go on."),
        reply("r2", vec![text("More.")]),
    ];
    let read = rows_of(&messages);
    let cards = |over: Option<&str>| -> Vec<String> {
        let rows = with_goal_cards(read.rows.clone(), over);
        let ids = rows.iter().filter_map(|row| match &row.shows {
            Shows::Goal(goal) => Some(goal.card.clone()),
            _ => None,
        });
        ids.collect()
    };
    assert_eq!(cards(None), ["u1", "g1:end", "g2"]);
    assert_eq!(cards(Some("paused")), ["u1", "g1:end", "g2", "g2:end"]);
}

/// Messages of ZCode's older versions say in other ways who they are of.
#[test]
fn messages_of_older_versions_are_told_apart() {
    let old = |id: &str, role: &str, parts: Vec<Value>| {
        let time = json!({ "created": 1_000, "completed": 1_000 });
        message(id, json!({ "role": role, "time": time }), parts)
    };
    let hidden = json!({ "type": "text", "text": "Rules", "synthetic": true });
    let read = rows_of(&[
        old("h1", "user", vec![hidden]),
        old("u1", "user", vec![text("hello")]),
        old("r1", "assistant", vec![text("Hi.")]),
        old("n1", "user", vec![text("<task-notification></task-notification>")]),
        old("r2", "assistant", vec![text("It ended.")]),
    ]);
    let done = ItemStatus::Completed;
    let shown = [("u1", done), ("r1:text:0", done), ("r2:text:0", done)];
    assert_eq!(names(&items(&read)), shown);
    let events = events(&read);
    let ids: Vec<_> = turns(&events).iter().map(|(id, ..)| *id).collect();
    assert_eq!(ids, ["u1", "n1"]);
}

#[test]
fn a_picture_is_read_from_where_zcode_keeps_it() {
    let file = |url: &str| json!({ "type": "file", "mime": "image/png", "url": url });
    let mut said = user("u1", "look");
    said.parts.extend(
        [
            file("data:image/png;base64,QUJD"),
            file("zcode-artifact://sess_a/1"),
            file("zcode-artifact://sess_a/gone"),
        ]
        .map(|data| Part {
            id: String::new(),
            data,
        }),
    );
    let kept = |address: &str| {
        let known = address == "zcode-artifact://sess_a/1";
        known.then(|| "data:image/jpeg;base64,REVG".to_owned())
    };
    let read = read(&[said], &[], &kept);
    let Shows::User(user) = &read.rows[0].shows else {
        panic!("{:?}", read.rows);
    };
    let pictures: Vec<_> = user
        .images
        .iter()
        .map(|image| (image.mime_type.as_str(), image.data.as_str()))
        .collect();
    assert_eq!(pictures, [("image/png", "QUJD"), ("image/jpeg", "REVG")]);
}

/// ZCode compacts a conversation that has become too long, and asks again.
#[test]
fn an_error_zcode_got_over_ends_no_turn() {
    let too_long = json!({
        "name": "AiSdkModelAdapterError",
        "data": { "message": "It is too long.", "code": "model_context_exceeded" },
    });
    let compacted = |status: &str| {
        let part = json!({
            "type": "timeline", "timelineType": "context_compaction", "status": status,
            "operationId": format!("cmp_{status}"), "trigger": "reactive",
        });
        reply(status, vec![part])
    };
    let read = rows_of(&[
        user("u1", "a"),
        failed("r1", too_long.clone()),
        compacted("completed"),
        reply("r2", vec![text("Done.")]),
        user("u2", "b"),
        failed("r3", too_long),
        compacted("failed"),
    ]);
    let events = events(&read);
    let ends: Vec<StopReason> = turns(&events).iter().map(|(_, _, end)| *end).collect();
    assert_eq!(ends, [StopReason::EndTurn, StopReason::Error]);
}

/// What a rewind left is what the user goes on from, whichever version wrote it.
#[test]
fn what_was_taken_back_is_no_part_of_the_conversation() {
    let left = |revert: Value| -> String {
        let ids = ["a", "b", "c", "d", "e"];
        let messages = ids.map(|id| message(id, json!({}), Vec::new()));
        let left = active(messages.into(), &revert);
        left.into_iter().map(|message| message.id).collect()
    };
    assert_eq!(left(Value::Null), "abcde");
    assert_eq!(left(json!({ "targetMessageID": "c" })), "ab");
    assert_eq!(left(json!({ "targetMessageID": "gone" })), "abcde");
    assert_eq!(
        left(json!({ "targetMessageID": "b", "createdMessageID": "e" })),
        "ae",
    );
    assert_eq!(
        left(json!({
            "targetMessageID": "b", "keptMessageIDs": ["a"], "branchCutAfterMessageID": "c",
        })),
        "ade",
    );
    assert_eq!(
        left(json!({
            "targetMessageID": "b", "keptMessageIDs": ["a"], "branchCutAfterMessageID": "gone",
        })),
        "a",
    );
}

/// A database of ZCode's in a folder of its own.
struct Store {
    dir: tempfile::TempDir,
    db: Connection,
}

impl Store {
    fn new() -> Self {
        Self::with_tables(
            "CREATE TABLE session (id text primary key, parent_id text, directory text not null, \
             title text not null, revert text, time_created integer not null, \
             time_updated integer not null, task_type text not null default 'interactive', \
             time_deleted integer);
             CREATE TABLE message (id text primary key, session_id text not null, \
             time_created integer not null, data text not null, sequence integer);
             CREATE TABLE part (id text primary key, message_id text not null, \
             session_id text not null, time_created integer not null, data text not null, \
             sequence integer);
             CREATE TABLE session_entry (id text primary key, session_id text not null, \
             type text not null, time_created integer not null, data text not null);
             CREATE TABLE session_target (session_id text primary key, status text not null);",
        )
    }

    fn with_tables(tables: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli/db")).unwrap();
        let db = Connection::open(dir.path().join("cli/db/db.sqlite")).unwrap();
        db.execute_batch(tables).unwrap();
        Self { dir, db }
    }

    fn session(&self, id: &str, title: &str, messages: &[Message]) {
        self.db
            .execute(
                "INSERT INTO session (id, directory, title, time_created, time_updated) \
                 VALUES (?1, '/work/app', ?2, 500, 9000)",
                params![id, title],
            )
            .unwrap();
        for (message, second) in messages.iter().zip(1..) {
            let key = format!("{id}/{}", message.id);
            let created: i64 = second * 1_000;
            self.db
                .execute(
                    "INSERT INTO message (id, session_id, time_created, data) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![key, id, created, message.data.to_string()],
                )
                .unwrap();
            for part in &message.parts {
                self.db
                    .execute(
                        "INSERT INTO part (id, message_id, session_id, time_created, data) \
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            format!("{id}/{}", part.id),
                            key,
                            id,
                            created,
                            part.data.to_string(),
                        ],
                    )
                    .unwrap();
            }
        }
    }

    /// `child` is `parent`'s, as `kind`.
    fn child(&self, child: &str, parent: &str, kind: &str) {
        self.db
            .execute(
                "UPDATE session SET parent_id = ?2, task_type = ?3 WHERE id = ?1",
                [child, parent, kind],
            )
            .unwrap();
    }

    fn parser(&self) -> ZCodeParser {
        ZCodeParser::with_base_dir(self.dir.path().to_owned())
    }
}

#[test]
fn no_database_is_no_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let parser = ZCodeParser::with_base_dir(dir.path().to_owned());
    assert!(parser.list_conversations().unwrap().is_empty());
    let missing = parser.get_conversation(SESSION);
    assert!(matches!(missing, Err(ParseError::ConversationNotFound(_))));
    assert_eq!(parser.own_record_contains(SESSION, "op"), None);
}

#[test]
fn the_list_has_every_conversation_and_tells_a_sub_agents() {
    let store = Store::new();
    let talk = [user("u1", "fix the roof"), reply("r1", vec![text("Done.")])];
    store.session("sess_named", "Roof", &talk);
    store.session("sess_new", "New session", &talk);
    store.session("sess_fork", "Roof(2)", &talk);
    store.child("sess_fork", "sess_named", "fork");
    store.session("sess_child", "look", &talk);
    store.child("sess_child", "sess_named", "subagent_child");
    store.session("sess_empty", "New session", &[]);
    store.session("sess_gone", "Gone", &talk);
    let deleted = "UPDATE session SET time_deleted = 1 WHERE id = 'sess_gone'";
    store.db.execute(deleted, []).unwrap();

    let mut list = store.parser().list_conversations().unwrap();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    let list: Vec<_> = list
        .iter()
        .map(|known| (known.id.as_str(), known.title.as_deref(), known.parent_id.as_deref()))
        .collect();
    assert_eq!(
        list,
        [
            ("sess_child", Some("look"), Some("sess_named")),
            ("sess_fork", Some("Roof(2)"), None),
            ("sess_named", Some("Roof"), None),
            ("sess_new", Some("fix the roof"), None),
        ],
    );
}

#[test]
fn messages_stand_in_the_order_zcode_numbered_them() {
    let store = Store::new();
    let messages = [
        user("u1", "hello"),
        reply("r2", vec![text("Bye.")]),
        reply("r1", vec![text("Hi.")]),
    ];
    store.session(SESSION, "Hello", &messages);
    let number = "UPDATE message SET sequence = ?2 WHERE id = ?1";
    for (id, sequence) in [("sess_a/u1", 0), ("sess_a/r1", 1), ("sess_a/r2", 2)] {
        store.db.execute(number, params![id, sequence]).unwrap();
    }
    let events = store.parser().read_events(SESSION, SEGMENT).unwrap();
    let items: Vec<Item> = items_in(events).collect();
    let names: Vec<&str> = names(&items).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["sess_a/u1", "sess_a/r1:text:0", "sess_a/r2:text:0"]);
}

/// The mark names only what the last rewind went back to, which may have been said
/// after another one.
#[test]
fn a_message_that_was_taken_back_stays_out_after_the_next_rewind() {
    let store = Store::new();
    store.session(SESSION, "Roof", &["a", "b", "c"].map(|id| user(id, "hello")));
    let database = store.dir.path().join("cli/db/db.sqlite");
    let out = |revert: Value| -> String {
        let mark = "UPDATE session SET revert = ?1";
        store.db.execute(mark, [revert.to_string()]).unwrap();
        let is_out = |id: &&str| {
            let message = format!("{SESSION}/{id}");
            is_rewound(&database, SESSION, &message).unwrap()
        };
        ["a", "b", "c", "d"].into_iter().filter(is_out).collect()
    };
    assert_eq!(out(Value::Null), "");
    assert_eq!(out(json!({ "targetMessageID": "sess_a/b" })), "bc");
    let to_c = |kept: &[&str]| {
        json!({
            "targetMessageID": "sess_a/c", "keptMessageIDs": kept,
            "branchCutAfterMessageID": "sess_a/c",
        })
    };
    assert_eq!(out(to_c(&["sess_a/a", "sess_a/b"])), "c");
    assert_eq!(out(to_c(&["sess_a/a"])), "bc");
    assert!(!is_rewound(&database, "sess_b", "sess_a/c").unwrap());
}

/// The driver asks for it when it has missed one.
#[test]
fn the_error_of_a_turn_is_the_last_one_its_replies_have() {
    let store = Store::new();
    let in_turn = |turn: &str, mut reply: Message| {
        reply.data["parentID"] = format!("{SESSION}/{turn}").into();
        reply
    };
    let error = |name: &str, said: &str| {
        let data = json!({
            "message": said, "code": "model_request_failed",
            "attribution": { "statusCode": 500 },
        });
        json!({ "name": name, "data": data })
    };
    let stopped = json!({ "name": "AbortError", "data": { "message": "Stopped." } });
    let messages = [
        user("u1", "a"),
        in_turn("u1", failed("r1", error("ModelError", "It is too long."))),
        in_turn("u1", failed("r2", error("ModelError", "It broke."))),
        in_turn("u1", failed("r3", error("StreamRecoveryDiscarded", "It broke off."))),
        user("u2", "b"),
        in_turn("u2", failed("r4", stopped)),
        user("u3", "c"),
        in_turn("u3", failed("r5", json!({ "name": "TypeError" }))),
    ];
    store.session(SESSION, "Roof", &messages);
    let database = store.dir.path().join("cli/db/db.sqlite");
    let error_of = |turn: &str| {
        let turn = format!("{SESSION}/{turn}");
        error_of_turn(&database, SESSION, &turn).unwrap()
    };
    let broke = json!({
        "code": "model_request_failed", "message": "It broke.",
        "attribution": { "statusCode": 500 },
    });
    assert_eq!(error_of("u1"), Some(broke));
    assert_eq!(error_of("u2"), None);
    let unnamed = json!({ "code": "TypeError", "message": "TypeError", "attribution": null });
    assert_eq!(error_of("u3"), Some(unnamed));
    assert_eq!(error_of("u4"), None);
}

/// What the replies say they used, whoever shows them: a sub-agent's count as well,
/// what a fork was given doesn't.
#[test]
fn a_conversation_counts_what_it_paid_for() {
    let store = Store::new();
    let mut given = reply("r0", vec![text("Given.")]);
    given.data["forkOrigin"] = json!({ "sessionId": "sess_other", "messageId": "r0" });
    let messages = [
        user("u0", "before"),
        given,
        user("u1", "look"),
        reply("r1", vec![launch("c1", "sess_child")]),
    ];
    store.session(SESSION, "Look", &messages);
    let child = [user("u1", "look"), reply("r1", vec![text("Nothing.")])];
    store.session("sess_child", "look", &child);
    store.child("sess_child", SESSION, "subagent_child");

    let detail = store.parser().get_conversation(SESSION).unwrap();
    let stats = detail.session_stats.unwrap();
    let usage = stats.total_usage.unwrap();
    // Two replies: 100 of input, of which the cache had 60 and was given 10.
    let counts = (usage.input_tokens, usage.output_tokens, usage.cache_read_input_tokens);
    assert_eq!(counts, (60, 14, 120));
    assert_eq!(stats.context_window_used_tokens, Some(100));
    assert_eq!(detail.summary.model.as_deref(), Some("glm-5"));
    let mut blocks = detail.turns.iter().flat_map(|turn| &turn.blocks);
    let card = blocks.find_map(|block| match block {
        ContentBlock::ToolResult { agent_stats, .. } => agent_stats.as_ref(),
        _ => None,
    });
    let said = card.unwrap().timeline[0].text.as_deref();
    assert_eq!(said, Some("Nothing."));
}

/// Each sub-agent's items stand under the call that launched it, in the turn of
/// the first one.
#[test]
fn a_sub_agent_of_a_sub_agent_is_shown_where_it_was_launched() {
    let store = Store::new();
    let messages = [
        user("u1", "look"),
        reply("r1", vec![launch("c1", "sess_child")]),
        reply("r2", vec![text("Done.")]),
    ];
    store.session(SESSION, "Look", &messages);
    // It knows itself too, which mustn't matter.
    let launches = vec![launch("c1", "sess_grandchild"), launch("c2", SESSION)];
    let child = [user("u1", "look"), reply("r1", launches)];
    store.session("sess_child", "look", &child);
    let grandchild = [user("u1", "look"), reply("r1", vec![text("Nothing.")])];
    store.session("sess_grandchild", "look", &grandchild);

    let events = store.parser().read_events(SESSION, SEGMENT).unwrap();
    let items: Vec<Item> = items_in(events).collect();
    let shown: Vec<_> = items
        .iter()
        .map(|item| (item.id.as_str(), item.parent_id.as_ref().map(|id| id.as_str())))
        .collect();
    assert_eq!(
        shown,
        [
            ("s0:zcode:sess_a:sess_a/u1", None),
            ("s0:zcode:sess_a:tool:c1", None),
            ("s0:zcode:sess_a:tool:c1:subagent", Some("s0:zcode:sess_a:tool:c1")),
            ("s0:zcode:sess_child:tool:c1", Some("s0:zcode:sess_a:tool:c1")),
            (
                "s0:zcode:sess_child:tool:c1:subagent",
                Some("s0:zcode:sess_child:tool:c1"),
            ),
            (
                "s0:zcode:sess_grandchild:sess_grandchild/r1:text:0",
                Some("s0:zcode:sess_child:tool:c1"),
            ),
            ("s0:zcode:sess_child:tool:c2", Some("s0:zcode:sess_a:tool:c1")),
            (
                "s0:zcode:sess_child:tool:c2:subagent",
                Some("s0:zcode:sess_child:tool:c2"),
            ),
            ("s0:zcode:sess_a:sess_a/r2:text:0", None),
        ],
    );
    let turn = items[0].turn_id.clone();
    assert!(items.iter().all(|item| item.turn_id == turn));
}

/// What was taken back is no more in the count, nor what answered it.
#[test]
fn the_list_counts_what_a_rewind_left() {
    let store = Store::new();
    let mut other = reply("r2", vec![text("Slate.")]);
    other.data["modelId"] = "glm-5-air".into();
    let talk = [
        user("u1", "fix the roof"),
        reply("r1", vec![text("Tiles or slate?")]),
        user("u2", "slate"),
        other,
    ];
    store.session(SESSION, "Roof", &talk);
    let known = || store.parser().list_conversations().unwrap().remove(0);
    assert_eq!(known().message_count, 4);
    assert_eq!(known().model.as_deref(), Some("glm-5-air"));
    let revert = json!({ "targetMessageID": "sess_a/u2" }).to_string();
    let rewound = "UPDATE session SET revert = ?1";
    store.db.execute(rewound, [revert]).unwrap();
    assert_eq!(known().message_count, 2);
    assert_eq!(known().model.as_deref(), Some("glm-5"));
}

#[test]
fn a_broken_row_costs_no_other() {
    let store = Store::new();
    let talk = [user("u1", "hello"), reply("r1", vec![text("Hi."), text("Well?")])];
    store.session(SESSION, "New session", &talk);
    store.session("sess_b", "Other", &talk);
    let broken = [
        "INSERT INTO message (id, session_id, time_created, data) VALUES ('x', 'sess_a', 0, '{')",
        "UPDATE part SET data = 'null' WHERE id = 'sess_a/r1_0'",
        "INSERT INTO session_entry VALUES \
         ('e1', 'sess_a', 'target_completion_verification', 0, '5')",
        "UPDATE session SET revert = '{' WHERE id = 'sess_b'",
        "INSERT INTO session (id, directory, title, time_created, time_updated) \
         VALUES ('sess_c', '/work/app', 'Roof', 'long ago', 0)",
    ];
    for broken in broken {
        store.db.execute(broken, []).unwrap();
    }
    let mut list = store.parser().list_conversations().unwrap();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    let list: Vec<_> = list
        .iter()
        .map(|known| (known.id.as_str(), known.title.as_deref(), known.message_count))
        .collect();
    assert_eq!(list, [("sess_a", Some("hello"), 2), ("sess_b", Some("Other"), 2)]);
    let events = store.parser().read_events(SESSION, SEGMENT).unwrap();
    let items: Vec<Item> = items_in(events).collect();
    let names: Vec<&str> = names(&items).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["sess_a/u1", "sess_a/r1:text:0"]);
}

/// The tables as they were before ZCode numbered its messages, had goals and
/// deleted sessions.
#[test]
fn a_database_of_an_older_version_is_read() {
    let store = Store::with_tables(
        "CREATE TABLE session (id text primary key, parent_id text, directory text not null, \
         title text not null, revert text, time_created integer not null, \
         time_updated integer not null);
         CREATE TABLE message (id text primary key, session_id text not null, \
         time_created integer not null, data text not null);
         CREATE TABLE part (id text primary key, message_id text not null, \
         session_id text not null, time_created integer not null, data text not null);",
    );
    let messages = [user("u1", "hello op-42"), reply("r1", vec![text("Hi.")])];
    store.session(SESSION, "Hello", &messages);
    let parser = store.parser();
    assert_eq!(parser.list_conversations().unwrap().len(), 1);
    assert_eq!(parser.get_conversation(SESSION).unwrap().turns.len(), 2);
    assert_eq!(parser.own_record_contains(SESSION, "op-42"), Some(true));
    assert_eq!(parser.own_record_contains(SESSION, "op-43"), Some(false));
}

#[test]
fn the_bridges_list_says_which_session_is_which() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(bridged_sessions(dir.path()), HashMap::new());
    std::fs::create_dir(dir.path().join("v2")).unwrap();
    let list = json!({ "b1": { "cwd": "/work", "zcodeSid": "sess_1" }, "b2": { "cwd": "/work" } });
    let file = dir.path().join("v2/acp-lazy-sessions.json");
    std::fs::write(file, list.to_string()).unwrap();
    let known = HashMap::from([("b1".to_owned(), "sess_1".to_owned())]);
    assert_eq!(bridged_sessions(dir.path()), known);
}

#[test]
fn the_sessions_are_in_the_users_home_wherever_the_rest_is() {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let parser = |set: &[(&str, &str)]| {
        let all = [(home, "/homes/me"), ("ZCODE_STORAGE_DIR", "")];
        let env = all.iter().chain(set);
        let env = env.map(|(name, value)| (name.to_string(), value.to_string()));
        ZCodeParser::for_env(&AgentEnv::from_overrides(env.collect()))
    };
    let moved = [
        ("ZCODE_STORAGE_DIR", " /store "),
        ("ZCODE_DATA_BASE_DIR", "/data"),
        ("ZCODE_HOME", "/data/zcode"),
    ];
    for (set, artifacts) in [
        (&moved[..0], "/homes/me/.zcode/cli/artifacts"),
        (&moved[..], "/store/cli/artifacts"),
    ] {
        let parser = parser(set);
        let database = "/homes/me/.zcode/cli/db/db.sqlite";
        assert_eq!(parser.database, Some(PathBuf::from(database)));
        assert_eq!(parser.artifacts, Some(PathBuf::from(artifacts)));
    }
}
