//! Tests of [`Transcript`]: one or more per event type with its edge cases,
//! tool approvals, replay, a Codex rejoin and retry shaped on the A20 item-id
//! proofs (`codeg_history::item_ids::codex`), the snapshot window and its
//! wire budget, and what a client that has a window already is told.

use codeg_history::item_ids::codex::{history_id, live_id, HistoryRef, LiveOrdinals};
use codeg_protocol::agent::{
    IntentAction, IntentScope, OptionIntent, TurnOrigin, TRANSCRIPT_PAGE_TURNS,
};
use serde_json::{json, Value};

use super::*;

// ---- helpers ---------------------------------------------------------------

fn at() -> DateTime<Utc> {
    "2026-12-21T10:00:00Z".parse().expect("timestamp")
}

fn id(value: &str) -> ItemId {
    ItemId::new(value)
}

fn item(value: Value) -> Item {
    serde_json::from_value(value).expect("item")
}

fn event(value: Value) -> AgentEvent {
    serde_json::from_value(value).expect("event")
}

fn text(item_id: &str, turn: Option<&str>, status: ItemStatus, text: &str) -> Item {
    Item {
        id: id(item_id),
        turn_id: turn.map(TurnId::from),
        parent_id: None,
        status,
        at: None,
        body: ItemBody::AssistantText {
            text: text.to_owned(),
        },
    }
}

fn nested_text(item_id: &str, parent: &str, words: &str) -> Item {
    Item {
        parent_id: Some(id(parent)),
        ..text(item_id, None, ItemStatus::Completed, words)
    }
}

fn user(item_id: &str, turn: Option<&str>) -> Item {
    item(json!({
        "id": item_id,
        "turn_id": turn,
        "status": "completed",
        "type": "user_message",
        "source": "prompt",
        "content": [{ "type": "text", "text": "Why does this fail?" }],
    }))
}

fn notice(item_id: &str) -> Item {
    item(json!({
        "id": item_id,
        "status": "completed",
        "type": "notice",
        "severity": "info",
        "text": "Session started",
    }))
}

fn tool_call(item_id: &str, parent: Option<&str>, subagent: Option<&str>) -> Item {
    item(json!({
        "id": item_id,
        "parent_id": parent,
        "status": "in_progress",
        "type": "tool_call",
        "name": "Bash",
        "canonical": "shell",
        "subagent_ref": subagent,
    }))
}

fn subagent(item_id: &str, parent: Option<&str>) -> Item {
    item(json!({
        "id": item_id,
        "parent_id": parent,
        "status": "in_progress",
        "type": "subagent",
        "agent": "Explore",
    }))
}

fn delegation(item_id: &str, parent: &str) -> Item {
    item(json!({
        "id": item_id,
        "parent_id": parent,
        "status": "in_progress",
        "type": "delegation",
        "task_id": "t42",
    }))
}

fn background_task(item_id: &str, started_by: Option<&str>, output_path: Option<&str>) -> Item {
    item(json!({
        "id": item_id,
        "status": "in_progress",
        "type": "background_task",
        "task_id": item_id,
        "kind": "shell",
        "name": "npm test -- --watch",
        "tool_call": started_by,
        "output_path": output_path,
    }))
}

fn approval(request_id: &str, item_id: Option<&str>, title: &str) -> Request {
    serde_json::from_value(json!({
        "request_id": request_id,
        "item_id": item_id,
        "response_route": "live",
        "type": "approval",
        "subject": "tool",
        "title": title,
        "options": [{ "option_id": "accept", "label": "Yes" }],
    }))
    .expect("request")
}

fn upsert(item: Item) -> AgentEvent {
    AgentEvent::ItemUpsert { item }
}

fn delta(item_id: &str, channel: TextChannel, from: u64, text: &str) -> AgentEvent {
    AgentEvent::ItemAppendText {
        item_id: id(item_id),
        channel,
        from,
        text: text.to_owned(),
    }
}

fn output(item_id: &str, text: &str, replace: bool) -> AgentEvent {
    AgentEvent::ItemAppendOutput {
        item_id: id(item_id),
        text: text.to_owned(),
        replace,
    }
}

fn close(item_id: &str, status: ItemStatus) -> AgentEvent {
    AgentEvent::ItemClose {
        item_id: id(item_id),
        status,
    }
}

fn rebind(from: &str, to: &str) -> AgentEvent {
    AgentEvent::ItemRebind {
        from: id(from),
        to: id(to),
    }
}

fn truncate(item_id: &str) -> AgentEvent {
    AgentEvent::ThreadTruncate {
        item_id: id(item_id),
    }
}

fn started(turn: &str) -> AgentEvent {
    AgentEvent::TurnStarted {
        turn_id: TurnId::new(turn),
        attempt: 1,
        origin: TurnOrigin::Prompt,
    }
}

fn completed(turn: &str, stop_reason: StopReason) -> AgentEvent {
    AgentEvent::TurnCompleted {
        turn_id: TurnId::new(turn),
        attempt: 1,
        origin: TurnOrigin::Prompt,
        stop_reason,
        failure: None,
    }
}

fn session_patch(patch: Value) -> AgentEvent {
    event(json!({ "type": "session.patch", "patch": patch }))
}

fn open(request: Request) -> AgentEvent {
    AgentEvent::RequestOpen { request }
}

fn accept() -> RequestAnswer {
    RequestAnswer::Option {
        option_id: "accept".to_owned(),
        feedback: None,
    }
}

fn resolved(request_id: &str) -> AgentEvent {
    AgentEvent::RequestResolved {
        request_id: RequestId::new(request_id),
        answer: accept(),
        origin: Some(AnswerOrigin::User),
    }
}

fn withdrawn(request_id: &str) -> AgentEvent {
    AgentEvent::RequestWithdrawn {
        request_id: RequestId::new(request_id),
        cause: CancelCause::TurnEnded,
    }
}

/// Apply `events` in order, numbering them on from the transcript's `seq`.
fn apply_all(transcript: &mut Transcript, events: &[AgentEvent]) {
    for event in events {
        let seq = transcript.seq() + 1;
        transcript.apply_event(seq, event, at());
    }
}

fn run(events: &[AgentEvent]) -> Transcript {
    let mut transcript = Transcript::new();
    apply_all(&mut transcript, events);
    transcript
}

fn ids(transcript: &Transcript) -> Vec<&str> {
    transcript.items().map(|item| item.id.as_str()).collect()
}

fn ids_of(items: &[Item]) -> Vec<String> {
    items.iter().map(|item| item.id.to_string()).collect()
}

fn turn_ids(transcript: &Transcript) -> Vec<&str> {
    transcript.turns().map(|turn| turn.turn_id.as_str()).collect()
}

fn text_of(transcript: &Transcript, item_id: &str) -> String {
    match &transcript.item(&id(item_id)).expect("text item").body {
        ItemBody::AssistantText { text }
        | ItemBody::Reasoning { text }
        | ItemBody::Plan { text } => text.clone(),
        other => panic!("not a text item: {other:?}"),
    }
}

fn tool<'a>(transcript: &'a Transcript, item_id: &str) -> &'a ToolCall {
    match &transcript.item(&id(item_id)).expect("tool call").body {
        ItemBody::ToolCall(call) => call.as_ref(),
        other => panic!("not a tool call: {other:?}"),
    }
}

fn status_of(transcript: &Transcript, item_id: &str) -> ItemStatus {
    transcript.item(&id(item_id)).expect("item").status
}

/// Everything but `seq`.
fn state(transcript: &Transcript) -> (Vec<Item>, Vec<TurnSummary>, Vec<Request>, SessionView) {
    (
        transcript.items().cloned().collect(),
        transcript.turns().cloned().collect(),
        transcript.open_requests().to_vec(),
        transcript.session().clone(),
    )
}

// ---- item.upsert -----------------------------------------------------------

#[test]
fn upserts_append_new_items_in_order_and_replace_known_ones_in_place() {
    let transcript = run(&[
        upsert(text("a", None, ItemStatus::InProgress, "one")),
        upsert(text("b", None, ItemStatus::InProgress, "two")),
        upsert(text("a", None, ItemStatus::Completed, "one, done")),
    ]);
    assert_eq!(ids(&transcript), ["a", "b"]);
    assert_eq!(text_of(&transcript, "a"), "one, done");
    assert_eq!(status_of(&transcript, "a"), ItemStatus::Completed);
    assert_eq!(transcript.seq(), 3);
}

#[test]
fn a_completion_with_no_earlier_start_is_a_first_sighting() {
    let mut transcript = run(&[upsert(text("a", None, ItemStatus::Completed, "late"))]);
    assert_eq!(ids(&transcript), ["a"]);
    assert_eq!(status_of(&transcript, "a"), ItemStatus::Completed);

    // Deltas, output and closes for an item never upserted have nothing to
    // apply to.
    apply_all(
        &mut transcript,
        &[
            delta("ghost", TextChannel::Text, 0, "boo"),
            output("ghost", "out", false),
            close("ghost", ItemStatus::Completed),
        ],
    );
    assert_eq!(ids(&transcript), ["a"]);
    assert!(!transcript.needs_resync(&id("ghost")));
}

// ---- item.append_text ------------------------------------------------------

#[test]
fn text_deltas_append_at_their_utf8_byte_offset() {
    let transcript = run(&[
        upsert(text("a", None, ItemStatus::InProgress, "")),
        delta("a", TextChannel::Text, 0, "héllo"),
        delta("a", TextChannel::Text, 6, " wörld"),
        upsert(item(json!({
            "id": "r", "status": "in_progress", "type": "reasoning", "text": "Hm",
        }))),
        delta("r", TextChannel::Text, 2, "m."),
        upsert(item(json!({
            "id": "p", "status": "in_progress", "type": "plan", "text": "",
        }))),
        delta("p", TextChannel::Text, 0, "1. Fix"),
        upsert(tool_call("c", None, None)),
        delta("c", TextChannel::Input, 0, "{\"cmd\""),
        delta("c", TextChannel::Input, 6, ":1}"),
    ]);
    assert_eq!(text_of(&transcript, "a"), "héllo wörld");
    assert_eq!(text_of(&transcript, "r"), "Hmm.");
    assert_eq!(text_of(&transcript, "p"), "1. Fix");
    assert_eq!(
        tool(&transcript, "c").input_streaming.as_deref(),
        Some("{\"cmd\":1}")
    );
    for item_id in ["a", "r", "p", "c"] {
        assert!(!transcript.needs_resync(&id(item_id)), "{item_id}");
    }
}

#[test]
fn a_delta_at_the_wrong_offset_is_dropped_until_the_next_upsert() {
    let mut transcript = run(&[
        upsert(text("a", None, ItemStatus::InProgress, "abc")),
        // A missed delta: the copy is 3 bytes, the delta says 2.
        delta("a", TextChannel::Text, 2, "x"),
        // Its offset matches the copy, but the item is out of step: dropped.
        delta("a", TextChannel::Text, 3, "d"),
        // A repeated one.
        delta("a", TextChannel::Text, 0, "abc"),
    ]);
    assert_eq!(text_of(&transcript, "a"), "abc");
    assert!(transcript.needs_resync(&id("a")));

    apply_all(
        &mut transcript,
        &[upsert(text("a", None, ItemStatus::InProgress, "abcdef"))],
    );
    assert_eq!(text_of(&transcript, "a"), "abcdef");
    assert!(!transcript.needs_resync(&id("a")));

    // Back in step: a matching delta appends again.
    apply_all(&mut transcript, &[delta("a", TextChannel::Text, 6, "g")]);
    assert_eq!(text_of(&transcript, "a"), "abcdefg");
    assert!(!transcript.needs_resync(&id("a")));

    // A channel the item doesn't have.
    apply_all(&mut transcript, &[delta("a", TextChannel::Input, 7, "{")]);
    assert_eq!(text_of(&transcript, "a"), "abcdefg");
    assert!(transcript.needs_resync(&id("a")));

    // A tool call's input offset counts from an absent `input_streaming` as 0.
    apply_all(
        &mut transcript,
        &[
            upsert(tool_call("c", None, None)),
            delta("c", TextChannel::Input, 1, "x"),
        ],
    );
    assert_eq!(tool(&transcript, "c").input_streaming, None);
    assert!(transcript.needs_resync(&id("c")));
}

// ---- item.append_output ----------------------------------------------------

#[test]
fn output_chunks_append_or_replace_on_tool_calls_only() {
    let mut transcript = run(&[
        upsert(tool_call("c", None, None)),
        output("c", "line 1\n", false),
        output("c", "line 2\n", false),
    ]);
    assert_eq!(
        tool(&transcript, "c").output.as_deref(),
        Some("line 1\nline 2\n")
    );

    apply_all(&mut transcript, &[output("c", "all of it\n", true)]);
    assert_eq!(tool(&transcript, "c").output.as_deref(), Some("all of it\n"));

    apply_all(
        &mut transcript,
        &[
            upsert(text("a", None, ItemStatus::InProgress, "words")),
            output("a", "not a tool", false),
        ],
    );
    assert_eq!(text_of(&transcript, "a"), "words");
}

// ---- item.close ------------------------------------------------------------

#[test]
fn close_sets_the_status() {
    let transcript = run(&[
        upsert(tool_call("c", None, None)),
        close("c", ItemStatus::Failed),
    ]);
    assert_eq!(status_of(&transcript, "c"), ItemStatus::Failed);
}

#[test]
fn retracting_removes_the_item_and_its_dependents_recursively() {
    let mut transcript = run(&[
        upsert(text("keep", None, ItemStatus::Completed, "kept")),
        // `call` started subagent `sub` (linked only by `subagent_ref`).
        upsert(tool_call("call", None, Some("sub"))),
        upsert(subagent("sub", None)),
        // Inside the subagent: a tool call, text under that call, and a
        // background task it started.
        upsert(tool_call("inner", Some("sub"), None)),
        upsert(nested_text("words", "inner", "deep")),
        upsert(background_task("bg", Some("inner"), None)),
        upsert(text("after", None, ItemStatus::Completed, "also kept")),
        close("call", ItemStatus::Retracted),
    ]);
    assert_eq!(ids(&transcript), ["keep", "after"]);
    for gone in ["call", "sub", "inner", "words", "bg"] {
        assert!(transcript.item(&id(gone)).is_none(), "{gone}");
    }

    // Positions were rebuilt: later events find the right items.
    apply_all(
        &mut transcript,
        &[
            delta("after", TextChannel::Text, 9, "!"),
            upsert(text("new", None, ItemStatus::Completed, "new")),
        ],
    );
    assert_eq!(text_of(&transcript, "after"), "also kept!");
    assert_eq!(ids(&transcript), ["keep", "after", "new"]);

    // Retracting what isn't there changes nothing.
    apply_all(&mut transcript, &[close("call", ItemStatus::Retracted)]);
    assert_eq!(ids(&transcript), ["keep", "after", "new"]);
}

#[test]
fn retracting_an_item_never_seen_still_removes_its_dependents() {
    let transcript = run(&[
        upsert(nested_text("child", "ghost", "under a call never seen")),
        upsert(tool_call("grandchild", Some("child"), None)),
        upsert(background_task("bg", Some("ghost"), None)),
        upsert(text("keep", None, ItemStatus::Completed, "kept")),
        close("ghost", ItemStatus::Retracted),
    ]);
    assert_eq!(ids(&transcript), ["keep"]);
    assert_eq!(text_of(&transcript, "keep"), "kept");
}

#[test]
fn an_upsert_carrying_retracted_retracts() {
    let transcript = run(&[
        upsert(text("a", None, ItemStatus::InProgress, "half")),
        upsert(nested_text("child", "a", "under a")),
        upsert(text("a", None, ItemStatus::Retracted, "half")),
        // Never seen: still not added.
        upsert(text("b", None, ItemStatus::Retracted, "")),
    ]);
    assert!(ids(&transcript).is_empty());
}

// ---- item.rebind -----------------------------------------------------------

#[test]
fn rebind_moves_the_id_and_every_reference() {
    let mut transcript = run(&[
        upsert(text("first", None, ItemStatus::Completed, "first")),
        upsert(text("p", None, ItemStatus::InProgress, "draft")),
        upsert(tool_call("under", Some("p"), None)),
        upsert(tool_call("starter", None, Some("p"))),
        upsert(background_task("bg", Some("p"), None)),
        open(approval("r1", Some("p"), "Run it?")),
        rebind("p", "d"),
    ]);
    assert_eq!(ids(&transcript), ["first", "d", "under", "starter", "bg"]);
    assert!(transcript.item(&id("p")).is_none());
    assert_eq!(text_of(&transcript, "d"), "draft");
    assert_eq!(
        transcript.item(&id("under")).expect("under").parent_id,
        Some(id("d"))
    );
    assert_eq!(tool(&transcript, "starter").subagent_ref, Some(id("d")));
    match &transcript.item(&id("bg")).expect("bg").body {
        ItemBody::BackgroundTask { tool_call, .. } => assert_eq!(*tool_call, Some(id("d"))),
        other => panic!("not a background task: {other:?}"),
    }
    assert_eq!(transcript.open_requests()[0].item_id, Some(id("d")));

    // Later events address the new id.
    apply_all(&mut transcript, &[delta("d", TextChannel::Text, 5, "ed")]);
    assert_eq!(text_of(&transcript, "d"), "drafted");
    assert!(!transcript.needs_resync(&id("d")));
}

#[test]
fn rebinding_an_unknown_id_or_onto_itself_changes_nothing() {
    let mut transcript = run(&[
        upsert(text("a", None, ItemStatus::Completed, "a")),
        upsert(nested_text("b", "a", "b")),
    ]);
    let before = state(&transcript);
    apply_all(&mut transcript, &[rebind("missing", "a"), rebind("a", "a")]);
    assert_eq!(state(&transcript), before);
}

#[test]
fn rebinding_onto_a_present_id_keeps_the_later_content_at_the_earlier_place() {
    // The provisional item came first; the durable id was upserted after it
    // with the newer content (a replay naming it before the rebind).
    let transcript = run(&[
        upsert(text("p", None, ItemStatus::InProgress, "partial")),
        upsert(text("x", None, ItemStatus::Completed, "between")),
        upsert(text("d", None, ItemStatus::Completed, "full reply")),
        rebind("p", "d"),
    ]);
    assert_eq!(ids(&transcript), ["d", "x"]);
    assert_eq!(text_of(&transcript, "d"), "full reply");
    assert_eq!(status_of(&transcript, "d"), ItemStatus::Completed);

    // The provisional item changed last: its content wins.
    let transcript = run(&[
        upsert(text("d", None, ItemStatus::InProgress, "stale")),
        upsert(text("p", None, ItemStatus::InProgress, "")),
        delta("p", TextChannel::Text, 0, "fresh"),
        rebind("p", "d"),
    ]);
    assert_eq!(ids(&transcript), ["d"]);
    assert_eq!(text_of(&transcript, "d"), "fresh");
}

// ---- turn.started / turn.completed -----------------------------------------

#[test]
fn turns_are_kept_in_order_and_the_running_one_is_current() {
    let mut transcript = run(&[started("t1")]);
    assert_eq!(
        transcript.current_turn().map(|turn| turn.turn_id.as_str()),
        Some("t1")
    );

    apply_all(&mut transcript, &[completed("t1", StopReason::EndTurn)]);
    assert!(transcript.current_turn().is_none());

    apply_all(
        &mut transcript,
        &[AgentEvent::TurnStarted {
            turn_id: TurnId::new("t2"),
            attempt: 1,
            origin: TurnOrigin::Agent,
        }],
    );
    assert_eq!(turn_ids(&transcript), ["t1", "t2"]);
    let current = transcript.current_turn().expect("t2 runs");
    assert_eq!(current.origin, TurnOrigin::Agent);
    let first = transcript.turns().next().expect("t1");
    assert_eq!(first.stop_reason, Some(StopReason::EndTurn));
}

#[test]
fn turn_end_completes_its_open_items_but_not_work_that_outlives_it() {
    let transcript = run(&[
        // Names another turn: left alone.
        upsert(text("other", Some("t0"), ItemStatus::InProgress, "")),
        started("t1"),
        upsert(text("a", None, ItemStatus::InProgress, "")),
        upsert(tool_call("call", None, None)),
        upsert(item(json!({
            "id": "plan", "turn_id": "t1", "status": "pending", "type": "plan", "text": "1.",
        }))),
        upsert(background_task("bg", Some("call"), None)),
        upsert(subagent("sub", Some("call"))),
        upsert(delegation("del", "call")),
        upsert(text("failed", None, ItemStatus::Failed, "")),
        completed("t1", StopReason::EndTurn),
    ]);
    for done in ["a", "call", "plan"] {
        assert_eq!(status_of(&transcript, done), ItemStatus::Completed, "{done}");
    }
    for running in ["bg", "sub", "del", "other"] {
        assert_eq!(
            status_of(&transcript, running),
            ItemStatus::InProgress,
            "{running}"
        );
    }
    assert_eq!(status_of(&transcript, "failed"), ItemStatus::Failed);
}

#[test]
fn a_cancelled_or_superseded_turn_cancels_its_open_items() {
    for stop_reason in [StopReason::Cancelled, StopReason::Superseded] {
        let transcript = run(&[
            started("t1"),
            upsert(text("a", None, ItemStatus::InProgress, "")),
            upsert(text("done", None, ItemStatus::Completed, "x")),
            completed("t1", stop_reason),
        ]);
        assert_eq!(
            status_of(&transcript, "a"),
            ItemStatus::Cancelled,
            "{stop_reason:?}"
        );
        assert_eq!(status_of(&transcript, "done"), ItemStatus::Completed);
    }
}

#[test]
fn a_turn_keeps_its_failure_and_a_new_attempt_reopens_it() {
    let mut transcript = run(&[
        started("t1"),
        event(json!({
            "type": "turn.completed",
            "turn_id": "t1",
            "attempt": 1,
            "stop_reason": "error",
            "failure": { "class": "other", "message": "Something went wrong" },
        })),
    ]);
    let turn = transcript.turns().next().expect("t1");
    assert_eq!(turn.stop_reason, Some(StopReason::Error));
    assert_eq!(
        turn.failure.as_ref().map(|failure| failure.message.as_str()),
        Some("Something went wrong")
    );

    // After a stop the same turn goes on with the next attempt.
    apply_all(
        &mut transcript,
        &[AgentEvent::TurnStarted {
            turn_id: TurnId::new("t1"),
            attempt: 2,
            origin: TurnOrigin::Prompt,
        }],
    );
    assert_eq!(turn_ids(&transcript), ["t1"]);
    let turn = transcript.current_turn().expect("t1 runs again");
    assert_eq!(turn.attempt, 2);
    assert_eq!(turn.failure, None);
}

#[test]
fn a_completion_of_an_unknown_turn_records_it() {
    let transcript = run(&[
        upsert(text("a", Some("t1"), ItemStatus::InProgress, "")),
        completed("t1", StopReason::EndTurn),
    ]);
    assert_eq!(turn_ids(&transcript), ["t1"]);
    assert_eq!(status_of(&transcript, "a"), ItemStatus::Completed);
}

#[test]
fn the_first_turn_takes_the_untagged_items_before_it() {
    let transcript = run(&[
        upsert(text("early", None, ItemStatus::InProgress, "Already on it")),
        // Names a turn not known yet: waits for that one.
        upsert(text("elsewhere", Some("t0"), ItemStatus::InProgress, "")),
        started("t1"),
        completed("t1", StopReason::EndTurn),
    ]);
    assert_eq!(status_of(&transcript, "early"), ItemStatus::Completed);
    assert_eq!(status_of(&transcript, "elsewhere"), ItemStatus::InProgress);
    assert_eq!(
        transcript.latest_assistant_text(100).as_deref(),
        Some("Already on it")
    );

    // The same when the first turn appears through its completion.
    let transcript = run(&[
        upsert(text("early", None, ItemStatus::InProgress, "Stopped")),
        completed("t1", StopReason::Cancelled),
    ]);
    assert_eq!(status_of(&transcript, "early"), ItemStatus::Cancelled);
    assert_eq!(
        transcript.latest_assistant_text(100).as_deref(),
        Some("Stopped")
    );
}

// ---- session.patch ---------------------------------------------------------

#[test]
fn session_patches_set_keep_and_clear_fields() {
    let mut transcript = run(&[
        session_patch(json!({
            "session_id": "019a-native",
            "title": "Fix flaky test",
            "context_usage": { "used": 51200, "size": 200000 },
            "prompt_suggestion": "run the tests again",
            "config_stale": true,
        })),
        session_patch(json!({
            "title": "Fix the flaky test",
            "retry": { "attempt": 2, "message": "Overloaded" },
        })),
    ]);
    let view = transcript.session();
    assert_eq!(view.session_id.as_deref(), Some("019a-native"));
    assert_eq!(view.title.as_deref(), Some("Fix the flaky test"));
    assert_eq!(view.context_usage.map(|usage| usage.used), Some(51200));
    assert_eq!(
        view.retry.as_ref().and_then(|retry| retry.attempt),
        Some(2)
    );
    assert_eq!(view.prompt_suggestion.as_deref(), Some("run the tests again"));
    assert!(view.config_stale);

    apply_all(
        &mut transcript,
        &[session_patch(json!({
            "retry": null,
            "prompt_suggestion": null,
            "config_stale": false,
        }))],
    );
    let view = transcript.session();
    assert_eq!(view.retry, None);
    assert_eq!(view.prompt_suggestion, None);
    assert!(!view.config_stale);
    assert_eq!(view.title.as_deref(), Some("Fix the flaky test"));
    assert_eq!(view.session_id.as_deref(), Some("019a-native"));
}

// ---- thread.reset / thread.truncate ----------------------------------------

#[test]
fn reset_drops_items_and_turns_but_keeps_requests_and_the_session() {
    let mut transcript = run(&[
        session_patch(json!({ "title": "Kept" })),
        started("t1"),
        upsert(user("u1", Some("t1"))),
        open(approval("r1", None, "Trust this folder?")),
        AgentEvent::ThreadReset,
    ]);
    assert!(ids(&transcript).is_empty());
    assert!(turn_ids(&transcript).is_empty());
    assert_eq!(transcript.open_requests().len(), 1);
    assert_eq!(transcript.session().title.as_deref(), Some("Kept"));

    // The old ids are free again.
    apply_all(&mut transcript, &[upsert(user("u1", None))]);
    assert_eq!(ids(&transcript), ["u1"]);
}

/// Three turns of a user message and replies.
fn three_turns() -> Vec<AgentEvent> {
    vec![
        started("t1"),
        upsert(user("u1", Some("t1"))),
        upsert(text("a1", Some("t1"), ItemStatus::Completed, "one")),
        completed("t1", StopReason::EndTurn),
        started("t2"),
        upsert(user("u2", Some("t2"))),
        upsert(text("a2", Some("t2"), ItemStatus::Completed, "two")),
        upsert(text("b2", Some("t2"), ItemStatus::Completed, "two more")),
        completed("t2", StopReason::EndTurn),
        started("t3"),
        upsert(user("u3", Some("t3"))),
        upsert(text("a3", Some("t3"), ItemStatus::Completed, "three")),
        completed("t3", StopReason::EndTurn),
    ]
}

#[test]
fn truncate_mid_turn_drops_the_item_everything_after_it_and_later_turns() {
    let transcript = run(&[three_turns(), vec![truncate("a2")]].concat());
    assert_eq!(ids(&transcript), ["u1", "a1", "u2"]);
    assert_eq!(turn_ids(&transcript), ["t1", "t2"]);
}

#[test]
fn truncate_at_a_turns_first_item_drops_that_turn_too() {
    let transcript = run(&[three_turns(), vec![truncate("u2")]].concat());
    assert_eq!(ids(&transcript), ["u1", "a1"]);
    assert_eq!(turn_ids(&transcript), ["t1"]);

    // Before the first turn: nothing is left.
    let transcript = run(&[
        vec![upsert(notice("hello"))],
        three_turns(),
        vec![truncate("hello")],
    ]
    .concat());
    assert!(ids(&transcript).is_empty());
    assert!(turn_ids(&transcript).is_empty());
}

/// `late` belongs to t1 but arrives after t2's message.
fn interleaved() -> Vec<AgentEvent> {
    vec![
        started("t1"),
        upsert(user("u1", Some("t1"))),
        completed("t1", StopReason::EndTurn),
        started("t2"),
        upsert(user("u2", Some("t2"))),
        upsert(text("late", Some("t1"), ItemStatus::Completed, "late reply")),
        completed("t2", StopReason::EndTurn),
    ]
}

#[test]
fn truncate_keeps_the_turns_whose_items_survive() {
    // Cut at `late`: t2's message arrived before it and survives, so t2 stays.
    let transcript = run(&[interleaved(), vec![truncate("late")]].concat());
    assert_eq!(ids(&transcript), ["u1", "u2"]);
    assert_eq!(turn_ids(&transcript), ["t1", "t2"]);

    // Cut at `u2`: `late` goes with it, and t2 is left empty.
    let transcript = run(&[interleaved(), vec![truncate("u2")]].concat());
    assert_eq!(ids(&transcript), ["u1"]);
    assert_eq!(turn_ids(&transcript), ["t1"]);
}

#[test]
fn truncate_at_an_unknown_item_changes_nothing() {
    let mut transcript = run(&three_turns());
    let before = state(&transcript);
    apply_all(&mut transcript, &[truncate("missing")]);
    assert_eq!(state(&transcript), before);
}

// ---- requests --------------------------------------------------------------

#[test]
fn requests_open_resolve_and_withdraw_in_order() {
    let mut transcript = run(&[
        open(approval("r1", None, "One?")),
        open(approval("r2", None, "Two?")),
        open(approval("r3", None, "Three?")),
        // Opened again: replaced where it stands.
        open(approval("r2", None, "Two, reworded?")),
    ]);
    let open_ids = |transcript: &Transcript| -> Vec<String> {
        transcript
            .open_requests()
            .iter()
            .map(|request| request.request_id.to_string())
            .collect()
    };
    assert_eq!(open_ids(&transcript), ["r1", "r2", "r3"]);
    assert_eq!(
        transcript.open_requests()[1],
        approval("r2", None, "Two, reworded?")
    );

    apply_all(&mut transcript, &[resolved("r2"), withdrawn("r1")]);
    assert_eq!(open_ids(&transcript), ["r3"]);
    assert_eq!(
        transcript.resolution(&RequestId::new("r2")),
        Some(&RequestResolution::Resolved {
            answer: accept(),
            origin: Some(AnswerOrigin::User),
        })
    );
    assert_eq!(
        transcript.resolution(&RequestId::new("r1")),
        Some(&RequestResolution::Withdrawn {
            cause: CancelCause::TurnEnded,
        })
    );

    // Unknown or already settled ids are no-ops: nothing removed, nothing
    // logged, an earlier outcome kept.
    apply_all(&mut transcript, &[resolved("nope"), resolved("r1"), withdrawn("r2")]);
    assert_eq!(open_ids(&transcript), ["r3"]);
    assert_eq!(transcript.resolution(&RequestId::new("nope")), None);
    assert!(matches!(
        transcript.resolution(&RequestId::new("r1")),
        Some(RequestResolution::Withdrawn { .. })
    ));
    assert!(matches!(
        transcript.resolution(&RequestId::new("r2")),
        Some(RequestResolution::Resolved { .. })
    ));

    // Opening a settled id again forgets how it ended.
    apply_all(&mut transcript, &[open(approval("r2", None, "Again?"))]);
    assert_eq!(transcript.resolution(&RequestId::new("r2")), None);
    assert_eq!(open_ids(&transcript), ["r3", "r2"]);
}

#[test]
fn the_resolution_log_is_bounded() {
    let mut transcript = Transcript::new();
    for n in 0..MAX_RESOLUTIONS + 6 {
        let request_id = format!("r{n}");
        apply_all(
            &mut transcript,
            &[open(approval(&request_id, None, "?")), resolved(&request_id)],
        );
    }
    assert!(transcript.open_requests().is_empty());
    assert_eq!(transcript.resolution(&RequestId::new("r5")), None);
    assert!(transcript.resolution(&RequestId::new("r6")).is_some());
    let last = format!("r{}", MAX_RESOLUTIONS + 5);
    assert!(transcript.resolution(&RequestId::new(last)).is_some());
}

// ---- tool approvals --------------------------------------------------------

fn approval_request(request_id: &str, item_id: &str) -> Request {
    serde_json::from_value(json!({
        "request_id": request_id,
        "item_id": item_id,
        "response_route": "live",
        "type": "approval",
        "subject": "tool",
        "title": "Run npm test?",
        "options": [
            {
                "option_id": "allow",
                "label": "Allow",
                "intent": { "action": "allow", "scope": "once" },
            },
            {
                "option_id": "deny",
                "label": "Deny",
                "intent": { "action": "reject", "scope": "once" },
            },
        ],
    }))
    .expect("request")
}

fn answered(request_id: &str, option_id: &str) -> AgentEvent {
    AgentEvent::RequestResolved {
        request_id: RequestId::new(request_id),
        answer: RequestAnswer::Option {
            option_id: option_id.to_owned(),
            feedback: None,
        },
        origin: Some(AnswerOrigin::User),
    }
}

fn approval_of<'a>(transcript: &'a Transcript, item_id: &str) -> Option<&'a ToolApproval> {
    tool(transcript, item_id).approval.as_ref()
}

#[test]
fn tool_approvals_project_onto_the_call_and_the_latest_request_owns_it() {
    let mut transcript = run(&[
        upsert(tool_call("call", None, None)),
        open(approval_request("r1", "call")),
    ]);
    assert_eq!(
        approval_of(&transcript, "call"),
        Some(&open_approval(RequestId::new("r1")))
    );

    // Asked again before the first was answered: the newer request owns the
    // approval, and a late answer to the older one leaves it alone.
    apply_all(
        &mut transcript,
        &[open(approval_request("r2", "call")), answered("r1", "allow")],
    );
    assert_eq!(
        approval_of(&transcript, "call"),
        Some(&open_approval(RequestId::new("r2")))
    );

    apply_all(&mut transcript, &[answered("r2", "deny")]);
    assert_eq!(
        approval_of(&transcript, "call"),
        Some(&ToolApproval {
            request_id: RequestId::new("r2"),
            option_id: Some("deny".to_owned()),
            label: Some("Deny".to_owned()),
            intent: Some(OptionIntent {
                action: IntentAction::Reject,
                scope: IntentScope::Once,
            }),
            origin: Some(AnswerOrigin::User),
            at: Some(at()),
        })
    );
    assert!(transcript.open_requests().is_empty());
}

#[test]
fn a_withdrawn_or_declined_approval_records_no_option() {
    let transcript = run(&[
        upsert(tool_call("a", None, None)),
        upsert(tool_call("b", None, None)),
        open(approval_request("ra", "a")),
        open(approval_request("rb", "b")),
        withdrawn("ra"),
        AgentEvent::RequestResolved {
            request_id: RequestId::new("rb"),
            answer: RequestAnswer::Decline { feedback: None },
            origin: Some(AnswerOrigin::User),
        },
    ]);
    assert_eq!(
        approval_of(&transcript, "a"),
        Some(&ToolApproval {
            at: Some(at()),
            ..open_approval(RequestId::new("ra"))
        })
    );
    assert_eq!(
        approval_of(&transcript, "b"),
        Some(&ToolApproval {
            origin: Some(AnswerOrigin::User),
            at: Some(at()),
            ..open_approval(RequestId::new("rb"))
        })
    );
}

/// The durable id of a provisional call, upserted with its whole input and no
/// approval.
fn durable_call() -> Item {
    item(json!({
        "id": "d",
        "status": "in_progress",
        "type": "tool_call",
        "name": "Bash",
        "canonical": "shell",
        "input": { "command": "npm test" },
    }))
}

#[test]
fn a_rebind_merge_keeps_the_newer_content_and_the_approval_whose_request_resolves_it() {
    // Answered after the rebind: the request moved to `d` and still owns the
    // approval carried onto it.
    let mut transcript = run(&[
        upsert(tool_call("p", None, None)),
        open(approval_request("r", "p")),
        upsert(durable_call()),
        rebind("p", "d"),
    ]);
    assert_eq!(ids(&transcript), ["d"]);
    assert_eq!(
        tool(&transcript, "d").input,
        Some(json!({ "command": "npm test" }))
    );
    assert_eq!(
        approval_of(&transcript, "d"),
        Some(&open_approval(RequestId::new("r")))
    );
    assert_eq!(transcript.open_requests()[0].item_id, Some(id("d")));
    apply_all(&mut transcript, &[answered("r", "allow")]);
    assert_eq!(
        approval_of(&transcript, "d").and_then(|approval| approval.option_id.as_deref()),
        Some("allow")
    );

    // Answered before the rebind: the answer is no content change, so `d`'s
    // input still wins, and the answered approval comes along.
    let transcript = run(&[
        upsert(tool_call("p", None, None)),
        open(approval_request("r", "p")),
        upsert(durable_call()),
        answered("r", "allow"),
        rebind("p", "d"),
    ]);
    assert_eq!(ids(&transcript), ["d"]);
    assert_eq!(
        tool(&transcript, "d").input,
        Some(json!({ "command": "npm test" }))
    );
    assert_eq!(
        approval_of(&transcript, "d").and_then(|approval| approval.option_id.as_deref()),
        Some("allow")
    );

    // Each side asked: the newest request's approval survives, and a late
    // answer to the older one leaves it alone.
    let mut transcript = run(&[
        upsert(tool_call("p", None, None)),
        open(approval_request("r1", "p")),
        upsert(durable_call()),
        open(approval_request("r2", "d")),
        rebind("p", "d"),
        answered("r1", "allow"),
    ]);
    assert_eq!(
        approval_of(&transcript, "d"),
        Some(&open_approval(RequestId::new("r2")))
    );
    apply_all(&mut transcript, &[answered("r2", "deny")]);
    assert_eq!(
        approval_of(&transcript, "d").and_then(|approval| approval.option_id.as_deref()),
        Some("deny")
    );
}

#[test]
fn an_upsert_of_the_call_keeps_the_projected_approval_unless_it_carries_one() {
    let mut transcript = run(&[
        upsert(tool_call("call", None, None)),
        open(approval_request("r1", "call")),
        answered("r1", "allow"),
        upsert(tool_call("call", None, None)),
    ]);
    let kept = approval_of(&transcript, "call").expect("approval kept");
    assert_eq!(kept.request_id.as_str(), "r1");
    assert_eq!(kept.option_id.as_deref(), Some("allow"));

    // An upsert carrying an approval replaces the projected one.
    apply_all(
        &mut transcript,
        &[upsert(item(json!({
            "id": "call",
            "status": "completed",
            "type": "tool_call",
            "name": "Bash",
            "canonical": "shell",
            "approval": { "request_id": "native-7", "option_id": "yes" },
        })))],
    );
    let carried = approval_of(&transcript, "call").expect("carried approval");
    assert_eq!(carried.request_id.as_str(), "native-7");

    // A call first seen while its approval is open picks it up.
    apply_all(
        &mut transcript,
        &[
            open(approval_request("r2", "later")),
            upsert(tool_call("later", None, None)),
        ],
    );
    assert_eq!(
        approval_of(&transcript, "later"),
        Some(&open_approval(RequestId::new("r2")))
    );
}

// ---- unknown ---------------------------------------------------------------

#[test]
fn unknown_events_are_ignored() {
    let mut transcript = run(&three_turns());
    let before = state(&transcript);
    let envelope: EventEnvelope = serde_json::from_value(json!({
        "seq": 99,
        "connection_id": "conn-1",
        "type": "thread.compacted",
        "summary": "from a newer build",
    }))
    .expect("envelope");
    assert_eq!(envelope.event, AgentEvent::Unknown);
    transcript.apply(&envelope);
    assert_eq!(transcript.seq(), 99);
    assert_eq!(state(&transcript), before);
}

// ---- derived queries -------------------------------------------------------

#[test]
fn background_work_is_active_while_it_changes_or_writes_output() {
    let window = background_keepalive_max_age();
    let start = at();
    let quiet = start + window + chrono::Duration::seconds(1);
    let mut transcript = Transcript::new();
    transcript.apply_event(1, &upsert(background_task("bg", None, None)), start);
    assert!(transcript.has_active_background_work(start + chrono::Duration::seconds(1)));
    assert!(!transcript.has_active_background_work(quiet));

    // An output file written lately keeps a quiet task active.
    let dir = tempfile::tempdir().expect("temp dir");
    let output = dir.path().join("bg.out");
    std::fs::write(&output, "booting\n").expect("write output");
    let path = output.display().to_string();
    transcript.apply_event(2, &upsert(background_task("bg", None, Some(&path))), start);
    let set_modified = |when: DateTime<Utc>| {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&output)
            .expect("open output")
            .set_modified(when.into())
            .expect("set mtime");
    };
    set_modified(quiet - chrono::Duration::seconds(5));
    assert!(transcript.has_active_background_work(quiet));
    set_modified(quiet - window - chrono::Duration::seconds(1));
    assert!(!transcript.has_active_background_work(quiet));

    // A finished task never counts, however fresh its file.
    set_modified(quiet - chrono::Duration::seconds(5));
    transcript.apply_event(3, &close("bg", ItemStatus::Completed), start);
    assert!(!transcript.has_active_background_work(quiet));
}

#[test]
fn latest_assistant_text_is_the_last_turns_answer_after_its_last_tool_call() {
    let mut transcript = run(&[
        started("t1"),
        upsert(user("u1", Some("t1"))),
        upsert(text("a1", Some("t1"), ItemStatus::Completed, "Let me look.")),
        upsert(tool_call("c1", None, None)),
        upsert(text("a2", Some("t1"), ItemStatus::Completed, "Found it: ")),
        upsert(nested_text("s1", "c1", "a subagent's words")),
        upsert(text("a3", Some("t1"), ItemStatus::Completed, "the path is wrong.")),
        completed("t1", StopReason::EndTurn),
    ]);
    assert_eq!(
        transcript.latest_assistant_text(500).as_deref(),
        Some("Found it: the path is wrong.")
    );
    assert_eq!(
        transcript.latest_assistant_text(5).as_deref(),
        Some("Found…")
    );

    // A turn that ended on a tool call has no answer; the previous turn's
    // isn't handed back.
    apply_all(
        &mut transcript,
        &[
            started("t2"),
            upsert(user("u2", Some("t2"))),
            upsert(tool_call("c2", None, None)),
            completed("t2", StopReason::EndTurn),
        ],
    );
    assert_eq!(transcript.latest_assistant_text(500), None);

    // With no turns, the whole transcript is the turn.
    let transcript = run(&[upsert(text("a", None, ItemStatus::Completed, "hi"))]);
    assert_eq!(transcript.latest_assistant_text(500).as_deref(), Some("hi"));
}

// ---- replay ----------------------------------------------------------------

/// A stream touching every kind of event.
fn mixed_stream() -> Vec<AgentEvent> {
    vec![
        session_patch(json!({ "title": "Fix it" })),
        started("t1"),
        upsert(user("u1", Some("t1"))),
        upsert(text("p", Some("t1"), ItemStatus::InProgress, "")),
        delta("p", TextChannel::Text, 0, "Look"),
        delta("p", TextChannel::Text, 4, "ing"),
        upsert(tool_call("c1", None, None)),
        open(approval("r1", Some("c1"), "Run it?")),
        resolved("r1"),
        output("c1", "ok\n", false),
        close("c1", ItemStatus::Completed),
        rebind("p", "m1"),
        upsert(text("x", Some("t1"), ItemStatus::InProgress, "partial")),
        close("x", ItemStatus::Retracted),
        completed("t1", StopReason::EndTurn),
        started("t2"),
        upsert(user("u2", Some("t2"))),
        open(approval("r2", None, "Continue?")),
        withdrawn("r2"),
        completed("t2", StopReason::Cancelled),
        started("t3"),
        upsert(user("u3", Some("t3"))),
        truncate("u3"),
    ]
}

#[test]
fn the_mixed_stream_reduces_as_expected() {
    let transcript = run(&mixed_stream());
    assert_eq!(ids(&transcript), ["u1", "m1", "c1", "u2"]);
    assert_eq!(turn_ids(&transcript), ["t1", "t2"]);
    assert_eq!(text_of(&transcript, "m1"), "Looking");
    assert_eq!(status_of(&transcript, "m1"), ItemStatus::Completed);
    assert_eq!(tool(&transcript, "c1").output.as_deref(), Some("ok\n"));
    assert!(transcript.open_requests().is_empty());
    assert!(transcript.current_turn().is_none());
    assert_eq!(transcript.session().title.as_deref(), Some("Fix it"));
}

#[test]
fn replaying_a_stream_from_scratch_gives_the_same_state() {
    let once = run(&mixed_stream());
    let again = run(&mixed_stream());
    assert_eq!(
        once.snapshot_with_tail(usize::MAX),
        again.snapshot_with_tail(usize::MAX)
    );
    for request_id in ["r1", "r2"] {
        let request_id = RequestId::new(request_id);
        assert_eq!(once.resolution(&request_id), again.resolution(&request_id));
    }
}

#[test]
fn duplicated_upserts_and_closes_change_nothing() {
    let once = run(&mixed_stream());
    let doubled: Vec<AgentEvent> = mixed_stream()
        .into_iter()
        .flat_map(|event| {
            let times = match event {
                AgentEvent::ItemUpsert { .. } | AgentEvent::ItemClose { .. } => 2,
                _ => 1,
            };
            std::iter::repeat_n(event, times)
        })
        .collect();
    let twice = run(&doubled);
    assert_eq!(state(&twice), state(&once));

    // A rejoin replaying the same items onto the same transcript adds no
    // copies.
    let items_only: Vec<AgentEvent> = (0..3)
        .map(|n| upsert(text(&format!("i{n}"), None, ItemStatus::InProgress, "x")))
        .collect();
    let mut transcript = run(&items_only);
    let before = state(&transcript);
    apply_all(&mut transcript, &items_only);
    assert_eq!(state(&transcript), before);
}

// ---- recorded shapes (Codex, A20 item-id proofs) ---------------------------

fn codex_id(ordinals: &mut LiveOrdinals, item_type: &str, native: &str) -> ItemId {
    live_id("seg", ordinals, "thr", "t", item_type, native)
}

/// Shaped on `item_ids::codex` `a_joined_turn_stays_provisional_until_listed`
/// and the `rejoin-replay` recording: the driver joins turn `t` while it runs;
/// `thread/resume` replays only the unfinished command and reply, so the reply
/// is provisional until a full list of the turn binds it.
#[test]
fn a_codex_rejoin_binds_the_joined_reply_to_its_durable_id() {
    let mut ordinals = LiveOrdinals::new();
    let command = codex_id(&mut ordinals, "commandExecution", "call_1");
    let reply = codex_id(&mut ordinals, "agentMessage", "msg_1");
    assert_eq!(reply.as_str(), "seg:codex:thr:t:p:msg_1");
    assert!(ordinals.awaits_list("thr", "t"));

    let mut transcript = run(&[
        started("t"),
        upsert(tool_call(command.as_str(), None, None)),
        upsert(text(reply.as_str(), Some("t"), ItemStatus::InProgress, "")),
        delta(reply.as_str(), TextChannel::Text, 0, "Tests "),
    ]);

    // `thread/items/list{turnId}` names the turn's messages so far.
    let rebinds = ordinals.turn_listed("seg", "thr", "t", &["msg_0", "msg_1"]);
    assert!(!ordinals.awaits_list("thr", "t"));
    let prompt = codex_id(&mut ordinals, "userMessage", "msg_0");
    apply_all(&mut transcript, &rebinds);
    apply_all(&mut transcript, &[upsert(user(prompt.as_str(), Some("t")))]);
    let durable = history_id("seg", "thr", "t", HistoryRef::Message { ordinal: 1 });
    assert!(transcript.item(&reply).is_none());
    assert_eq!(text_of(&transcript, durable.as_str()), "Tests ");

    // A second resume replays the same unfinished items under the same ids:
    // no copies, and the stream continues where it was.
    let replayed_command = codex_id(&mut ordinals, "commandExecution", "call_1");
    let replayed_reply = codex_id(&mut ordinals, "agentMessage", "msg_1");
    assert_eq!(replayed_command, command);
    assert_eq!(replayed_reply, durable);
    apply_all(
        &mut transcript,
        &[
            upsert(tool_call(replayed_command.as_str(), None, None)),
            upsert(text(
                replayed_reply.as_str(),
                Some("t"),
                ItemStatus::InProgress,
                "Tests ",
            )),
            delta(durable.as_str(), TextChannel::Text, 6, "pass."),
            output(command.as_str(), "ok\n", false),
            close(command.as_str(), ItemStatus::Completed),
            upsert(text(durable.as_str(), Some("t"), ItemStatus::Completed, "Tests pass.")),
            completed("t", StopReason::EndTurn),
        ],
    );

    // Arrival order: the user message was learned last.
    assert_eq!(
        ids(&transcript),
        [command.as_str(), durable.as_str(), prompt.as_str()]
    );
    assert_eq!(text_of(&transcript, durable.as_str()), "Tests pass.");
    assert!(!transcript.needs_resync(&durable));
    assert_eq!(
        command,
        history_id("seg", "thr", "t", HistoryRef::Other { native_id: "call_1" })
    );
    assert!(transcript
        .items()
        .all(|item| !item.id.as_str().contains(":p:") && item.status == ItemStatus::Completed));
}

/// Shaped on `item_ids::codex` `a_retracted_reply_gives_its_number_back`: a
/// `willRetry` drops the partial reply and the retried one takes its number;
/// retracting an earlier message moves the later ones down.
#[test]
fn a_codex_retry_retracts_the_partial_reply_and_renumbers_after_it() {
    let mut ordinals = LiveOrdinals::new();
    ordinals.turn_started("thr", "t");
    let prompt = codex_id(&mut ordinals, "userMessage", "u");
    let partial = codex_id(&mut ordinals, "agentMessage", "partial");
    let mut transcript = run(&[
        started("t"),
        upsert(user(prompt.as_str(), Some("t"))),
        upsert(text(partial.as_str(), Some("t"), ItemStatus::InProgress, "")),
        delta(partial.as_str(), TextChannel::Text, 0, "Half a rep"),
        close(partial.as_str(), ItemStatus::Retracted),
    ]);
    assert!(ordinals.retract("seg", "thr", "t", "partial").is_empty());
    let retry = codex_id(&mut ordinals, "agentMessage", "retry");
    assert_eq!(retry, partial);
    apply_all(
        &mut transcript,
        &[
            upsert(text(retry.as_str(), Some("t"), ItemStatus::InProgress, "")),
            delta(retry.as_str(), TextChannel::Text, 0, "Whole reply"),
        ],
    );
    assert_eq!(ids(&transcript), [prompt.as_str(), retry.as_str()]);
    assert_eq!(text_of(&transcript, retry.as_str()), "Whole reply");
    assert!(!transcript.needs_resync(&retry));

    apply_all(&mut transcript, &[close(prompt.as_str(), ItemStatus::Retracted)]);
    let rebinds = ordinals.retract("seg", "thr", "t", "u");
    apply_all(&mut transcript, &rebinds);
    assert_eq!(ids(&transcript), [prompt.as_str()]);
    assert_eq!(text_of(&transcript, prompt.as_str()), "Whole reply");
}

#[test]
fn items_of_several_segments_and_instances_coexist() {
    let boundary = item(json!({
        "id": "seg1:boundary",
        "status": "completed",
        "type": "segment_boundary",
        "from_instance": "codex",
        "to_instance": "codex@backup",
        "method": "fresh_with_handoff",
        "reason": "switched",
    }));
    let transcript = run(&[
        started("t1"),
        upsert(user("seg0:codex:thr:t1:m:0", Some("t1"))),
        upsert(text("seg0:codex:thr:t1:m:1", Some("t1"), ItemStatus::InProgress, "")),
        upsert(boundary),
        completed("t1", StopReason::Error),
        started("t2"),
        upsert(user("seg1:codex:thr2:t2:m:0", Some("t2"))),
        upsert(text("seg1:codex:thr2:t2:m:1", Some("t2"), ItemStatus::Completed, "Done")),
        completed("t2", StopReason::EndTurn),
    ]);
    let snapshot = transcript.snapshot();
    let snapshot_ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        snapshot_ids,
        [
            "seg0:codex:thr:t1:m:0",
            "seg0:codex:thr:t1:m:1",
            "seg1:boundary",
            "seg1:codex:thr2:t2:m:0",
            "seg1:codex:thr2:t2:m:1",
        ]
    );
    assert!(matches!(
        transcript.item(&id("seg1:boundary")).expect("boundary").body,
        ItemBody::SegmentBoundary { .. }
    ));
    assert_eq!(status_of(&transcript, "seg0:codex:thr:t1:m:1"), ItemStatus::Completed);
}

// ---- snapshot window -------------------------------------------------------

/// A notice from before the first turn, then `count` turns `turn-<n>`, each a
/// user message `u<n>` and a reply `a<n>`.
fn long_transcript(count: usize) -> Transcript {
    run(&long_stream(count))
}

fn long_stream(count: usize) -> Vec<AgentEvent> {
    let mut events = vec![upsert(notice("pre"))];
    for n in 0..count {
        let turn = format!("turn-{n}");
        events.push(started(&turn));
        events.push(upsert(user(&format!("u{n}"), Some(&turn))));
        events.push(upsert(text(
            &format!("a{n}"),
            Some(&turn),
            ItemStatus::Completed,
            "ok",
        )));
        events.push(completed(&turn, StopReason::EndTurn));
    }
    events
}

#[test]
fn the_snapshot_carries_the_last_120_turns() {
    let transcript = long_transcript(130);
    let snapshot = transcript.snapshot();
    assert_eq!(snapshot.seq, transcript.seq());
    assert_eq!(snapshot.turns.len(), TRANSCRIPT_TAIL_TURNS);
    assert_eq!(snapshot.turns[0].turn_id.as_str(), "turn-10");
    assert_eq!(snapshot.items.len(), 2 * TRANSCRIPT_TAIL_TURNS);
    assert_eq!(snapshot.items[0].id.as_str(), "u10");
    assert_eq!(snapshot.older.as_ref().map(|older| older.before), Some(10));
}

#[test]
fn older_pages_walk_back_without_gaps() {
    let transcript = long_transcript(130);
    let snapshot = transcript.snapshot();
    let cursor = snapshot.older.clone().expect("older turns");

    let page = transcript.older_page(&cursor, 4).expect("fresh cursor");
    let page_turns: Vec<&str> = page.turns.iter().map(|turn| turn.turn_id.as_str()).collect();
    assert_eq!(page_turns, ["turn-6", "turn-7", "turn-8", "turn-9"]);
    assert_eq!(page.items.len(), 8);
    assert_eq!(page.items[0].id.as_str(), "u6");
    let next = page.older.clone().expect("more turns");
    assert_eq!(next.before, 6);

    // The first page holds the items from before the first turn.
    let first = transcript
        .older_page(&next, TRANSCRIPT_PAGE_TURNS)
        .expect("fresh cursor");
    assert_eq!(first.turns.len(), 6);
    assert_eq!(first.items[0].id.as_str(), "pre");
    assert_eq!(first.items.len(), 13);
    assert_eq!(first.older, None);

    // Pages and window together are the whole transcript, in order.
    let mut items = first.items;
    items.extend(page.items);
    items.extend(snapshot.items);
    assert_eq!(items, transcript.items().cloned().collect::<Vec<_>>());
    let mut turns = first.turns;
    turns.extend(page.turns);
    turns.extend(snapshot.turns);
    assert_eq!(turns, transcript.turns().cloned().collect::<Vec<_>>());

    // Page sizes are clamped to at least one turn.
    let one = transcript.older_page(&cursor, 0).expect("fresh cursor");
    assert_eq!(one.turns.len(), 1);
    assert_eq!(one.turns[0].turn_id.as_str(), "turn-9");
}

/// Turns `t<n>` with as many of the agent's items each as `counts` says.
fn turns_of(counts: &[usize]) -> Transcript {
    let mut events = Vec::new();
    for (n, &count) in counts.iter().enumerate() {
        let turn = format!("t{n}");
        events.push(started(&turn));
        for step in 0..count {
            events.push(said(&format!("{turn}-{step}"), Some(&turn), "ok"));
        }
        events.push(completed(&turn, StopReason::EndTurn));
    }
    run(&events)
}

fn ids_of_turns(turns: &[TurnSummary]) -> Vec<&str> {
    turns.iter().map(|turn| turn.turn_id.as_str()).collect()
}

/// A turn is a prompt with all that was done for it: a few long ones fill a
/// window, and a page asked for without a number.
#[test]
fn a_window_and_a_page_end_at_a_number_of_steps() {
    let mut transcript = turns_of(&[1, 250, 250, 20]);
    let snapshot = transcript.snapshot();
    assert_eq!(ids_of_turns(&snapshot.turns), ["t2", "t3"]);
    assert_eq!(snapshot.items.len(), 270);
    let cursor = snapshot.older.expect("older turns");
    assert_eq!(cursor.before, 2);
    let page = transcript.previous_page(&cursor).expect("a fresh cursor");
    assert_eq!(ids_of_turns(&page.turns), ["t0", "t1"]);
    assert_eq!(page.items.len(), 251);
    assert_eq!(page.older, None);
    // Asked for a number of turns, it has those.
    let page = transcript.older_page(&cursor, 1).expect("a fresh cursor");
    assert_eq!(ids_of_turns(&page.turns), ["t1"]);

    // What a sub-agent did is one step of the conversation's.
    let nested: Vec<AgentEvent> = (0..500)
        .map(|n| upsert(nested_text(&format!("sub-{n}"), "t3-0", "ok")))
        .collect();
    apply_all(&mut transcript, &nested);
    assert_eq!(transcript.snapshot().turns.len(), 2);

    // The last turn is whole, however long it is.
    let long = turns_of(&[1, 1, 900]).snapshot();
    assert_eq!(ids_of_turns(&long.turns), ["t2"]);
    assert_eq!(long.items.len(), 900);

    // So is the last one of a page.
    let long = turns_of(&[1, 900, 1]);
    let cursor = long.snapshot().older.expect("older turns");
    let page = long.previous_page(&cursor).expect("a fresh cursor");
    assert_eq!(ids_of_turns(&page.turns), ["t1"]);
    assert_eq!(page.items.len(), 900);
}

#[test]
fn a_window_ends_at_an_amount_with_its_pictures() {
    let picture = "A".repeat(1536 * 1024);
    let mut transcript = Transcript::new();
    for n in 0..5 {
        let turn = format!("t{n}");
        let id = format!("u{n}");
        // Pasted by the user, or what a tool gave back.
        let shown = if n % 2 == 0 {
            item(json!({
                "id": id,
                "turn_id": &turn,
                "status": "completed",
                "type": "user_message",
                "source": "prompt",
                "content": [{ "type": "image", "data": &picture, "mime_type": "image/png" }],
            }))
        } else {
            item(json!({
                "id": id,
                "turn_id": &turn,
                "status": "completed",
                "type": "tool_call",
                "name": "screenshot",
                "canonical": "other",
                "images": [{ "mime_type": "image/png", "data": &picture }],
            }))
        };
        apply_all(
            &mut transcript,
            &[
                started(&turn),
                upsert(shown),
                completed(&turn, StopReason::EndTurn),
            ],
        );
    }
    let snapshot = transcript.snapshot();
    assert_eq!(ids_of_turns(&snapshot.turns), ["t3", "t4"]);
    let cursor = snapshot.older.expect("older turns");
    let page = transcript.previous_page(&cursor).expect("a fresh cursor");
    assert_eq!(ids_of_turns(&page.turns), ["t1", "t2"]);

    // The last turn is whole, whatever it weighs.
    let more: Vec<AgentEvent> = (0..4)
        .map(|n| {
            upsert(item(json!({
                "id": format!("more-{n}"),
                "turn_id": "t4",
                "status": "completed",
                "type": "image_generation",
                "images": [{ "mime_type": "image/png", "data": &picture }],
            })))
        })
        .collect();
    apply_all(&mut transcript, &more);
    let snapshot = transcript.snapshot();
    assert_eq!(ids_of_turns(&snapshot.turns), ["t4"]);
    assert_eq!(snapshot.items.len(), 5);
}

/// A client that shows the history when the agent comes up keeps the turns it
/// has of it, and goes on from the oldest.
#[test]
fn a_cursor_of_the_history_is_good_in_a_transcript_that_starts_with_it() {
    let history = long_transcript(5);
    let cursor = history.snapshot_with_tail(2).older.expect("older turns");
    let page = history.older_page(&cursor, 2).expect("a fresh cursor");
    let mut live = Transcript::new();
    live.seed(history, 0);
    apply_all(&mut live, &[started("turn-5")]);
    let same = live.older_page(&cursor, 2).expect("a fresh cursor");
    assert_eq!(same.items, page.items);
    assert_eq!(same.older, page.older);
}

#[test]
fn a_cursor_from_before_a_truncate_or_reset_is_stale() {
    let mut transcript = long_transcript(5);
    let cursor = transcript.snapshot_with_tail(2).older.expect("older turns");
    assert_eq!(cursor.before, 3);

    // Turns after the window don't move it.
    apply_all(&mut transcript, &[started("turn-5")]);
    assert!(transcript.older_page(&cursor, 10).is_ok());

    // Cut back into the paged turns and run new ones: as many turns as the
    // cursor names, but not the same ones.
    apply_all(
        &mut transcript,
        &[truncate("u2"), started("turn-x"), started("turn-y")],
    );
    assert_eq!(turn_ids(&transcript), ["turn-0", "turn-1", "turn-x", "turn-y"]);
    assert_eq!(
        transcript.older_page(&cursor, 10),
        Err(StaleCursor { before: 3 })
    );

    apply_all(&mut transcript, &[AgentEvent::ThreadReset]);
    assert_eq!(
        transcript.older_page(&cursor, 10),
        Err(StaleCursor { before: 3 })
    );
}

#[test]
fn a_cursor_from_before_a_rewrite_inside_its_turns_is_stale() {
    // A truncation inside the cursor's last turn keeps every turn id.
    let mut transcript = long_transcript(5);
    let cursor = transcript.snapshot_with_tail(2).older.expect("older turns");
    apply_all(&mut transcript, &[truncate("a2"), started("turn-x")]);
    assert_eq!(
        turn_ids(&transcript),
        ["turn-0", "turn-1", "turn-2", "turn-x"]
    );
    assert_eq!(
        transcript.older_page(&cursor, 10),
        Err(StaleCursor { before: 3 })
    );

    // A reset rebuilt with the same turn ids.
    let mut transcript = long_transcript(5);
    let cursor = transcript.snapshot_with_tail(2).older.expect("older turns");
    apply_all(&mut transcript, &[AgentEvent::ThreadReset]);
    apply_all(&mut transcript, &long_stream(5));
    assert_eq!(
        turn_ids(&transcript),
        ["turn-0", "turn-1", "turn-2", "turn-3", "turn-4"]
    );
    assert_eq!(
        transcript.older_page(&cursor, 10),
        Err(StaleCursor { before: 3 })
    );

    // A truncation after the cursor's turns leaves it valid.
    let mut transcript = long_transcript(5);
    let cursor = transcript.snapshot_with_tail(2).older.expect("older turns");
    apply_all(&mut transcript, &[truncate("a4")]);
    assert!(transcript.older_page(&cursor, 10).is_ok());
}

#[test]
fn the_window_follows_turn_membership_not_arrival() {
    let transcript = run(&interleaved());
    let snapshot = transcript.snapshot_with_tail(1);
    assert_eq!(ids_of(&snapshot.items), ["u2"]);
    let page = transcript
        .older_page(snapshot.older.as_ref().expect("older turns"), 10)
        .expect("fresh cursor");
    assert_eq!(ids_of(&page.items), ["u1", "late"]);
}

#[test]
fn snapshots_and_pages_trim_the_oldest_finished_tool_output_past_the_budget() {
    let mib = "x".repeat(1024 * 1024);
    let mut events = vec![started("t1")];
    for n in 0..3 {
        let call = format!("c{n}");
        events.push(upsert(tool_call(&call, None, None)));
        events.push(output(&call, &mib, false));
        events.push(close(&call, ItemStatus::Completed));
    }
    // Still running: counted against the budget, never trimmed.
    events.push(upsert(tool_call("running", None, None)));
    events.push(output("running", &mib, false));
    let mut transcript = run(&events);

    let output_len = |items: &[Item], item_id: &str| -> Option<usize> {
        let item = items.iter().find(|item| item.id.as_str() == item_id)?;
        match &item.body {
            ItemBody::ToolCall(call) => call.output.as_deref().map(str::len),
            _ => None,
        }
    };
    let snapshot = transcript.snapshot();
    // Newest first: `running` and `c2` spend the budget, the older two go.
    assert_eq!(snapshot.trimmed, [id("c0"), id("c1")]);
    assert_eq!(output_len(&snapshot.items, "c0"), None);
    assert_eq!(output_len(&snapshot.items, "c1"), None);
    assert_eq!(output_len(&snapshot.items, "c2"), Some(mib.len()));
    assert_eq!(output_len(&snapshot.items, "running"), Some(mib.len()));
    assert_eq!(snapshot.items.len(), 4);
    // The reducer keeps everything.
    assert_eq!(
        tool(&transcript, "c0").output.as_deref().map(str::len),
        Some(mib.len())
    );

    // The same budget applies to an older page.
    apply_all(
        &mut transcript,
        &[
            completed("t1", StopReason::EndTurn),
            started("t2"),
            upsert(user("u2", Some("t2"))),
        ],
    );
    let window = transcript.snapshot_with_tail(1);
    assert!(window.trimmed.is_empty());
    let page = transcript
        .older_page(window.older.as_ref().expect("older turns"), 10)
        .expect("fresh cursor");
    assert_eq!(page.trimmed, [id("c0"), id("c1")]);
    assert_eq!(output_len(&page.items, "c2"), Some(mib.len()));

    // Under the budget nothing is trimmed.
    assert!(long_transcript(3).snapshot().trimmed.is_empty());
}

/// A sub-agent's big steps lose their payload before any call of the
/// conversation's own does, and a page keeps them with their card.
#[test]
fn a_subagents_calls_are_trimmed_before_the_conversations_own() {
    let mib = "x".repeat(1024 * 1024);
    let mut events = vec![started("t1")];
    let mut call = |call: &str, parent: Option<&str>| {
        let mut item = tool_call(call, parent, None);
        item.turn_id = Some(TurnId::from("t1"));
        events.push(upsert(item));
        events.push(output(call, &mib, false));
        events.push(close(call, ItemStatus::Completed));
    };
    call("early", None);
    call("launch", None);
    call("step-0", Some("launch"));
    call("step-1", Some("launch"));
    events.push(completed("t1", StopReason::EndTurn));
    let mut transcript = run(&events);
    assert_eq!(transcript.snapshot().trimmed, [id("step-0"), id("step-1")]);

    apply_all(
        &mut transcript,
        &[started("t2"), upsert(user("u2", Some("t2")))],
    );
    let window = transcript.snapshot_with_tail(1);
    assert_eq!(window.items.len(), 1);
    let page = transcript
        .older_page(window.older.as_ref().expect("older turns"), 1)
        .expect("fresh cursor");
    let ids: Vec<&str> = page.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, ["early", "launch", "step-0", "step-1"]);
    assert_eq!(page.trimmed, [id("step-0"), id("step-1")]);
}

/// The message navigator lists the window's messages from what the client
/// loaded, and those above it from the outline: a round's files and
/// sub-agents, and their line counts, must be the same in both.
#[test]
fn a_cut_call_keeps_what_the_navigator_lists_of_it() {
    let edited = |item_id: &str, call: Value| -> Item {
        let mut value = json!({
            "id": item_id,
            "turn_id": "t1",
            "status": "completed",
            "type": "tool_call",
            "name": item_id,
            "output": "done",
        });
        value
            .as_object_mut()
            .expect("an object")
            .extend(call.as_object().expect("an object").clone());
        item(value)
    };
    let mib = "x".repeat(1024 * 1024);
    let spend = |item_id: &str| edited(item_id, json!({ "canonical": "shell", "output": &mib }));
    let mut transcript = run(&[
        started("t1"),
        upsert(edited(
            "changes",
            json!({
                "canonical": "edit",
                "input": { "path": "a.rs" },
                "changes": [{
                    "op": "update", "path": "a.rs", "old": "1", "new": "2",
                    "unified": "@@ -1 +1 @@\n-1\n+2",
                }],
            }),
        )),
        upsert(edited(
            "arguments",
            json!({ "canonical": "write", "input": { "path": "b.rs", "content": "3" } }),
        )),
        upsert(edited(
            "printed",
            json!({ "canonical": "edit", "output": "@@ -1 +1 @@\n-1\n+2" }),
        )),
        upsert(edited(
            "delegates",
            json!({ "canonical": "other", "input": { "task": "review it" } }),
        )),
        upsert(delegation("delegated", "delegates")),
        upsert(edited(
            "runs",
            json!({ "canonical": "shell", "input": { "cmd": "ls" } }),
        )),
        // A sub-agent's, which it lists nothing of.
        upsert(edited(
            "nested",
            json!({ "canonical": "write", "parent_id": "runs", "input": { "path": "c.rs" } }),
        )),
        upsert(spend("big-0")),
        upsert(spend("big-1")),
        completed("t1", StopReason::EndTurn),
    ]);
    let window = transcript.snapshot();
    let cut = ["changes", "arguments", "printed", "delegates", "runs", "nested"];
    assert_eq!(window.trimmed, cut.map(ItemId::new));

    apply_all(&mut transcript, &[started("t2")]);
    let cursor = transcript.snapshot_with_tail(1).older.expect("older turns");
    let outline = transcript.outline(&cursor).expect("a fresh cursor");
    let read = |items: &[Item], item_id: &str| {
        let item = items.iter().find(|item| item.id.as_str() == item_id)?;
        match &item.body {
            ItemBody::ToolCall(call) => Some((
                call.input.clone(),
                call.output.clone(),
                call.changes.clone(),
            )),
            _ => None,
        }
    };
    for item_id in &cut[..4] {
        let kept = read(&window.items, item_id);
        assert!(kept.is_some(), "{item_id}");
        assert_eq!(kept, read(&outline.items, item_id), "{item_id}");
    }
    for item_id in &cut[4..] {
        assert_eq!(read(&outline.items, item_id), None, "{item_id}");
        let kept = read(&window.items, item_id);
        assert_eq!(kept, Some((None, None, Vec::new())), "{item_id}");
    }
}

#[test]
fn items_are_read_whole_by_id_as_many_as_the_budget_has_room_for() {
    let mib = "x".repeat(1024 * 1024);
    let mut events = vec![started("t1")];
    for n in 0..5 {
        let call = format!("c{n}");
        events.push(upsert(tool_call(&call, None, None)));
        events.push(output(&call, &mib, false));
        events.push(close(&call, ItemStatus::Completed));
    }
    let transcript = run(&events);
    let trimmed = transcript.snapshot().trimmed;
    assert_eq!(trimmed, [id("c0"), id("c1"), id("c2")]);

    // In the order asked; one that isn't there is in neither list.
    let asked = [id("c2"), id("nope"), id("c1"), id("c0")];
    let answer = transcript.whole_items(&asked);
    assert_eq!(ids_of(&answer.items), ["c2", "c1"]);
    assert_eq!(answer.items[0], *transcript.item(&id("c2")).expect("the call"));
    assert_eq!(answer.rest, [id("c0")]);
    let answer = transcript.whole_items(&answer.rest);
    assert_eq!(ids_of(&answer.items), ["c0"]);
    assert!(answer.rest.is_empty());

    // One that is more than the budget by itself comes all the same.
    let mut transcript = transcript;
    apply_all(&mut transcript, &[output("c0", &mib.repeat(3), false)]);
    let answer = transcript.whole_items(&[id("c0"), id("c1")]);
    assert_eq!(ids_of(&answer.items), ["c0"]);
    assert_eq!(answer.rest, [id("c1")]);
    assert_eq!(transcript.whole_items(&[]), TranscriptItems::default());
}

/// The budget as it was cut before: every item copied first, then trimmed.
fn copied_then_trimmed(mut items: Vec<Item>) -> (Vec<Item>, Vec<ItemId>) {
    let total = items
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::ToolCall(call) => Some(tool_payload_bytes(call) + images_bytes(&call.images)),
            _ => None,
        })
        .fold(0usize, usize::saturating_add);
    if total <= MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES {
        return (items, Vec::new());
    }
    let (nested, own): (Vec<usize>, Vec<usize>) = (0..items.len())
        .rev()
        .partition(|&index| items[index].parent_id.is_some());
    let mut spent = 0usize;
    let mut cut = Vec::new();
    for index in own.into_iter().chain(nested) {
        let item = &mut items[index];
        let finished = !matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress);
        let ItemBody::ToolCall(call) = &mut item.body else {
            continue;
        };
        let kept = images_bytes(&call.images);
        if finished && spent >= MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES {
            call.input = None;
            call.input_streaming = None;
            call.output = None;
            // Its changes stay, in the one form they have, for the navigator.
            if item.parent_id.is_some() {
                call.changes.clear();
            }
            call.locations.clear();
            call.extra = None;
            cut.push(index);
            spent = spent.saturating_add(kept);
            continue;
        }
        spent = spent
            .saturating_add(tool_payload_bytes(call))
            .saturating_add(kept);
    }
    cut.sort_unstable();
    let trimmed = cut
        .into_iter()
        .map(|index| items[index].id.clone())
        .collect();
    (items, trimmed)
}

/// Deciding what stays before anything is copied gives the same answer, byte
/// for byte, on both sides of every limit.
#[test]
fn the_budget_result_is_unchanged() {
    const LIMIT: usize = MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES;
    // A call that costs the budget `bytes`, with something in every field.
    let call = |item_id: &str, parent: Option<&str>, status: &str, bytes: usize| -> Item {
        let mut call = item(json!({
            "id": item_id,
            "turn_id": "t1",
            "parent_id": parent,
            "status": status,
            "at": "2026-12-21T10:00:00Z",
            "type": "tool_call",
            "name": "Edit",
            "canonical": "edit",
            "title": "Edit \"main.rs\"",
            "kind": "edit",
            "input": { "path": "src/main.rs" },
            "input_streaming": "{\"path\":",
            "output": "",
            "images": [{ "mime_type": "image/png", "data": "AAAA" }],
            "exit_code": 0,
            "changes": [{ "op": "update", "path": "src/main.rs", "unified": "@@ -1 +1 @@" }],
            "terminal_ref": "term-1",
            "locations": [{ "path": "src/main.rs" }],
            "approval": { "request_id": "r1", "at": "2026-12-21T10:00:01Z" },
            "subagent_ref": "sub-1",
            "extra": { "driver": true },
        }));
        let ItemBody::ToolCall(body) = &mut call.body else {
            unreachable!("built as a tool call");
        };
        let without_output = tool_payload_bytes(body) + images_bytes(&body.images);
        body.output = Some("x".repeat(bytes - without_output));
        call
    };
    let small = 1024;
    let mut cases = vec![Vec::new(), vec![user("u1", Some("t1"))]];
    for limit in [LIMIT - 1, LIMIT, LIMIT + 1] {
        // All of them together reach the limit.
        cases.push(vec![
            call("c1", None, "completed", limit / 2),
            text("a1", Some("t1"), ItemStatus::Completed, "Edited."),
            call("c2", None, "failed", limit - limit / 2),
        ]);
        // The newest alone does; a running one is never cut; the nested ones
        // get what is left.
        cases.push(vec![
            call("c1", None, "completed", small),
            call("c2", None, "in_progress", small),
            call("n1", Some("c2"), "completed", small),
            user("u2", Some("t1")),
            call("c3", None, "cancelled", limit),
            call("n2", Some("c3"), "in_progress", small),
        ]);
        // The nested ones alone do.
        cases.push(vec![
            call("c1", None, "completed", small),
            call("n1", Some("c1"), "completed", small),
            call("n2", Some("c1"), "completed", limit),
        ]);
    }

    let mut cuts = 0;
    for items in cases {
        let now = within_budget(items.iter().collect());
        let before = copied_then_trimmed(items);
        cuts += usize::from(!now.1.is_empty());
        assert_eq!(
            serde_json::to_string(&now).expect("json"),
            serde_json::to_string(&before).expect("json")
        );
    }
    assert!(cuts > 0, "nothing reached the limit");
}

// ---- outline ---------------------------------------------------------------

/// The vector `src/lib/adapters/timeline-turns.test.ts` also reads: there,
/// the outline is checked to list exactly like the whole items; here, that
/// the reduction makes that outline.
#[test]
fn the_outline_matches_the_shared_vector() {
    let vector: Value =
        serde_json::from_str(include_str!("outline_vector.json")).expect("the vector");
    let full: TranscriptPage = serde_json::from_value(vector["full"].clone()).expect("a page");
    let mut events: Vec<AgentEvent> = Vec::new();
    for turn in &full.turns {
        events.push(started(turn.turn_id.as_str()));
        let items = full.items.iter().filter(|item| item.turn_id.as_ref() == Some(&turn.turn_id));
        events.extend(items.cloned().map(upsert));
        events.push(completed(turn.turn_id.as_str(), StopReason::EndTurn));
    }
    events.push(started("window"));
    let transcript = run(&events);

    let cursor = transcript.snapshot_with_tail(1).older.expect("older turns");
    assert_eq!(json!(cursor.user_messages), vector["user_messages"]);
    let outline = transcript.outline(&cursor).expect("a fresh cursor");
    assert_eq!(outline.turns, full.turns);
    let expected: Vec<Item> =
        serde_json::from_value(vector["outline"].clone()).expect("the outline's items");
    assert_eq!(outline.items, expected);
    assert!(outline.trimmed.is_empty());
    assert_eq!(outline.older, None);
}

#[test]
fn the_outline_covers_every_turn_before_the_cursor() {
    let mut transcript = long_transcript(130);
    let cursor = transcript.snapshot().older.expect("older turns");
    assert_eq!((cursor.before, cursor.user_messages), (10, 10));
    let outline = transcript.outline(&cursor).expect("a fresh cursor");
    assert_eq!(outline.turns.len(), 10);
    let prompts: Vec<String> = (0..10).map(|n| format!("u{n}")).collect();
    assert_eq!(ids_of(&outline.items), prompts);

    // A page moves the cursor up: fewer messages are left above.
    let older = transcript.older_page(&cursor, 4).expect("a fresh cursor").older;
    let older = older.expect("older turns");
    assert_eq!((older.before, older.user_messages), (6, 6));
    assert_eq!(transcript.outline(&older).expect("a fresh cursor").turns.len(), 6);

    // Cut back into those turns, or cleared: like a page, it is stale.
    apply_all(&mut transcript, &[truncate("u8")]);
    assert_eq!(transcript.outline(&cursor), Err(StaleCursor { before: 10 }));
    assert!(transcript.outline(&older).is_ok());
    apply_all(&mut transcript, &[AgentEvent::ThreadReset]);
    assert_eq!(transcript.outline(&older), Err(StaleCursor { before: 6 }));
}

/// Which agent a round started is read off the answer, `run_id` and all.
#[test]
fn the_outline_keeps_the_calls_that_started_agents() {
    let call = |id: &str, name: &str| {
        upsert(item(json!({
            "id": id,
            "status": "completed",
            "type": "tool_call",
            "name": name,
            "canonical": "codeg",
            "title": "codeg",
            "input": { "name": "ui" },
            "output": "{\"name\":\"ui\",\"run_id\":\"r1\",\"status\":\"started\"}",
        })))
    };
    let transcript = run(&[
        started("t1"),
        upsert(user("u1", None)),
        call("c1", "mcp__codeg-mcp__start_agent"),
        call("c2", "mcp__codeg-mcp__list_agents"),
        call("c3", "mcp__codeg-mcp__restart_agent"),
        completed("t1", StopReason::EndTurn),
        started("t2"),
    ]);
    let cursor = transcript.snapshot_with_tail(1).older.expect("older turns");
    let outline = transcript.outline(&cursor).expect("a fresh cursor");
    assert_eq!(ids_of(&outline.items), ["u1", "c1"]);
    let ItemBody::ToolCall(kept) = &outline.items[1].body else {
        panic!("{:?}", outline.items[1]);
    };
    assert_eq!(kept.input, Some(json!({ "name": "ui" })));
    assert!(kept.output.as_deref().is_some_and(|output| output.contains("r1")));
    assert_eq!(kept.title, None);
}

/// An item that names no turn counts with the one it arrived in, which the
/// outline names.
#[test]
fn an_outlined_item_names_the_turn_it_counts_with() {
    let transcript = run(&[
        upsert(user("before", None)),
        started("t1"),
        upsert(user("u1", None)),
        completed("t1", StopReason::EndTurn),
        started("t2"),
    ]);
    let cursor = transcript.snapshot_with_tail(1).older.expect("older turns");
    assert_eq!(cursor.user_messages, 2);
    let outline = transcript.outline(&cursor).expect("a fresh cursor");
    let turns: Vec<Option<&str>> = outline
        .items
        .iter()
        .map(|item| item.turn_id.as_ref().map(TurnId::as_str))
        .collect();
    assert_eq!(turns, [Some("t1"), Some("t1")]);
}

#[test]
fn a_short_transcript_has_no_older_cursor() {
    let snapshot = long_transcript(3).snapshot();
    assert_eq!(snapshot.turns.len(), 3);
    assert_eq!(snapshot.items.len(), 7);
    assert_eq!(snapshot.older, None);

    // Items with no turns at all are all in the window.
    let snapshot = run(&[upsert(notice("n0")), upsert(notice("n1"))]).snapshot();
    assert!(snapshot.turns.is_empty());
    assert_eq!(snapshot.items.len(), 2);
    assert_eq!(snapshot.older, None);
}

#[test]
fn snapshots_and_pages_round_trip_through_json() {
    let mut transcript = long_transcript(4);
    apply_all(
        &mut transcript,
        &[
            open(approval("r1", Some("a3"), "Run it?")),
            session_patch(json!({ "title": "Round trip", "config_stale": true })),
        ],
    );
    let snapshot = transcript.snapshot_with_tail(2);
    let value = serde_json::to_value(&snapshot).expect("serialize snapshot");
    let back: TranscriptSnapshot = serde_json::from_value(value).expect("parse snapshot");
    assert_eq!(back, snapshot);

    let page = transcript
        .older_page(snapshot.older.as_ref().expect("older turns"), 1)
        .expect("fresh cursor");
    let value = serde_json::to_value(&page).expect("serialize page");
    let back: TranscriptPage = serde_json::from_value(value).expect("parse page");
    assert_eq!(back, page);
}

// ---- seeding ---------------------------------------------------------------

#[test]
fn seeding_replaces_items_and_turns_and_takes_one_seq() {
    let mut live = Transcript::new();
    let live_events = [
        event(json!({"type": "session.patch", "patch": {"session_id": "native-1"}})),
        event(json!({"type": "turn.started", "turn_id": "old", "attempt": 1})),
        upsert(user("old-user", Some("old"))),
        event(json!({"type": "turn.started", "turn_id": "older", "attempt": 1})),
        upsert(user("older-user", Some("older"))),
        AgentEvent::RequestOpen {
            request: approval("req-1", Some("call"), "Run it?"),
        },
    ];
    for (seq, event) in (1u64..).zip(&live_events) {
        live.apply_event(seq, event, at());
    }
    let cursor = live.snapshot_with_tail(1).older.expect("one older turn");

    let mut history = Transcript::new();
    let mut call = tool_call("call", None, None);
    call.turn_id = Some(TurnId::from("t0"));
    let history_events = [
        event(json!({"type": "turn.started", "turn_id": "old", "attempt": 1})),
        upsert(user("s0:user", Some("old"))),
        event(json!({"type": "turn.started", "turn_id": "t0", "attempt": 1})),
        upsert(call),
        upsert(background_task("watch", None, None)),
        event(json!({
            "type": "turn.completed", "turn_id": "t0", "attempt": 1, "stop_reason": "end_turn",
        })),
    ];
    for (seq, event) in (1u64..).zip(&history_events) {
        history.apply_event(seq, event, Utc::now());
    }
    let since = live.seq();
    live.seed(history, since);

    assert_eq!(live.seq(), live_events.len() as u64 + 1);
    let ids: Vec<&str> = live.items().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["s0:user", "call", "watch"]);
    assert_eq!(live.item(&id("old-user")), None);
    assert_eq!(live.session().session_id.as_deref(), Some("native-1"));
    assert_eq!(live.open_requests().len(), 1);
    let ItemBody::ToolCall(call) = &live.item(&id("call")).expect("the call").body else {
        panic!("a tool call");
    };
    let approval = call.approval.as_ref().expect("the open approval shows again");
    assert_eq!(approval.request_id.as_str(), "req-1");
    // Saved long ago (no time at all here): it keeps no connection alive.
    assert!(!live.has_active_background_work(Utc::now()));
    // The same first turn id, but another turn.
    assert!(live.older_page(&cursor, 1).is_err());

    // What comes next counts with a turn of its own.
    let next = live.seq() + 1;
    let started = event(json!({"type": "turn.started", "turn_id": "new", "attempt": 1}));
    live.apply_event(next, &started, at());
    live.apply_event(next + 1, &upsert(user("new-user", Some("new"))), at());
    let tail = live.snapshot_with_tail(1);
    assert_eq!(tail.items.len(), 1);
    assert_eq!(tail.older.expect("two older turns").before, 2);
}

fn said(item_id: &str, turn: Option<&str>, words: &str) -> AgentEvent {
    upsert(text(item_id, turn, ItemStatus::Completed, words))
}

/// The same two ended turns, under the turn ids `first` and `second`: the
/// live stream's are not the ones history gives them.
fn two_turns(first: &str, second: &str) -> Transcript {
    run(&[
        started(first),
        upsert(user("u1", Some(first))),
        said("a1", Some(first), "one"),
        completed(first, StopReason::EndTurn),
        started(second),
        upsert(user("u2", Some(second))),
        said("a2", Some(second), "two"),
        completed(second, StopReason::EndTurn),
    ])
}

#[test]
fn items_changed_since_the_read_win_over_the_seeded_history() {
    let mut live = two_turns("live-1", "live-2");
    apply_all(&mut live, &[said("before", Some("live-1"), "live only")]);
    let since = live.seq();
    apply_all(
        &mut live,
        &[
            said("a1", Some("live-1"), "one, and done"),
            said("late", Some("live-1"), "of the first turn"),
            close("a2", ItemStatus::Retracted),
        ],
    );
    live.seed(two_turns("t0", "t1"), since);

    // Known up to `since` and not in the history: gone. Removed since: too.
    assert_eq!(ids(&live), ["u1", "a1", "u2", "late"]);
    assert_eq!(turn_ids(&live), ["t0", "t1"]);
    assert_eq!(text_of(&live, "a1"), "one, and done");
    // Both are in the history's version of their turn.
    for item_id in ["a1", "late"] {
        let item = live.item(&id(item_id)).expect("item");
        assert_eq!(item.turn_id, Some(TurnId::new("t0")), "{item_id}");
    }
    let tail = live.snapshot_with_tail(1);
    assert_eq!(tail.items.len(), 1, "only u2 is of the last turn");

    // None of it outlives a seed from a later read.
    let since = live.seq();
    live.seed(two_turns("t0", "t1"), since);
    assert_eq!(ids(&live), ["u1", "a1", "u2", "a2"]);
    assert_eq!(text_of(&live, "a1"), "one");
}

#[test]
fn turns_changed_since_the_read_win_or_are_added() {
    let mut live = two_turns("live-1", "live-2");
    let since = live.seq();
    apply_all(
        &mut live,
        &[
            // The last turn goes on and ends otherwise, then a new one runs.
            started("live-2"),
            completed("live-2", StopReason::Cancelled),
            started("live-3"),
            said("a3", Some("live-3"), "three"),
        ],
    );
    live.seed(two_turns("t0", "t1"), since);

    assert_eq!(turn_ids(&live), ["t0", "live-2", "live-3"], "no turn twice");
    let second = live.turns().nth(1).expect("the second turn");
    assert_eq!(second.stop_reason, Some(StopReason::Cancelled));
    let prompt = live.item(&id("u2")).expect("the seeded prompt");
    assert_eq!(prompt.turn_id, Some(TurnId::new("live-2")), "as its turn");
    let running = live.current_turn().expect("a turn runs");
    assert_eq!(running.turn_id, TurnId::new("live-3"));
    let tail = live.snapshot_with_tail(1);
    assert_eq!(tail.items.len(), 1);
    assert_eq!(tail.items[0].id, id("a3"));
}

#[test]
fn what_a_reset_removed_since_the_read_stays_out() {
    let mut live = two_turns("live-1", "live-2");
    let since = live.seq();
    let cleared = [AgentEvent::ThreadReset, upsert(notice("cleared"))];
    apply_all(&mut live, &cleared);
    live.seed(two_turns("t0", "t1"), since);
    assert_eq!(ids(&live), ["cleared"]);
    assert_eq!(turn_ids(&live).len(), 0);
}

#[test]
fn a_kept_change_is_newer_than_the_history_when_its_id_is_rebound() {
    // The history counted more changes than the live side has.
    let mut history = two_turns("t0", "t1");
    let settled = [
        upsert(tool_call("call", None, None)),
        open(approval("r-old", Some("call"), "Run the old one?")),
        resolved("r-old"),
    ];
    apply_all(&mut history, &settled);
    let mut live = Transcript::new();
    let since = live.seq();
    let meanwhile = [
        said("draft", None, "two, and done"),
        upsert(tool_call("live-call", None, None)),
        open(approval("r-new", Some("live-call"), "Run the new one?")),
    ];
    apply_all(&mut live, &meanwhile);
    live.seed(history, since);

    let rebinds = [rebind("draft", "a2"), rebind("live-call", "call")];
    apply_all(&mut live, &rebinds);
    assert_eq!(ids(&live), ["u1", "a1", "u2", "a2", "call"]);
    assert_eq!(text_of(&live, "a2"), "two, and done");
    let approval = tool(&live, "call").approval.as_ref().expect("an approval");
    assert_eq!(approval.request_id, RequestId::new("r-new"));

    // What comes after the seed is newer still.
    let after = [said("later", None, "three"), rebind("later", "a2")];
    apply_all(&mut live, &after);
    assert_eq!(text_of(&live, "a2"), "three");
}

// ---- what changed since ----------------------------------------------------

/// The client that shows `held` and applied nothing after it.
fn since(held: &TranscriptSnapshot) -> SnapshotSince {
    SnapshotSince {
        seq: held.seq,
        older: held.older.clone(),
    }
}

/// `answer` put into `held`, as the client does it (`mergeChanges` in
/// `src/stores/conversation-runtime/transcript.ts`); `None` when they don't
/// fit, and it loads the whole window.
fn merged(held: &TranscriptSnapshot, answer: &TranscriptSnapshot) -> Option<TranscriptSnapshot> {
    let changes = answer.changes.as_ref()?;
    let left: HashSet<&ItemId> = changes
        .removed
        .iter()
        .chain(answer.items.iter().map(|item| &item.id))
        .collect();
    let mut kept = held.items.iter().filter(|item| !left.contains(&item.id));
    let mut changed = changes.at.iter().zip(&answer.items).peekable();
    let mut items = Vec::new();
    for place in 0..changes.items {
        let item = match changed.next_if(|(at, _)| **at == place) {
            Some((_, item)) => item,
            None => kept.next()?,
        };
        items.push(item.clone());
    }
    let mut turns = held.turns.clone();
    for turn in &answer.turns {
        match turns.iter().position(|known| known.turn_id == turn.turn_id) {
            Some(index) => turns[index] = turn.clone(),
            None => turns.push(turn.clone()),
        }
    }
    let fits = kept.next().is_none()
        && changed.next().is_none()
        && turns.len() == changes.turns as usize;
    if !fits {
        return None;
    }
    let trimmed = held
        .trimmed
        .iter()
        .filter(|id| !left.contains(*id))
        .chain(&answer.trimmed)
        .cloned()
        .collect();
    Some(TranscriptSnapshot {
        turns,
        items,
        trimmed,
        changes: None,
        ..answer.clone()
    })
}

/// The whole window of a client that has `held`, as it is now.
fn window_now(transcript: &Transcript, held: &TranscriptSnapshot) -> TranscriptSnapshot {
    let before = held.older.as_ref().map_or(0, |older| older.before as usize);
    transcript.snapshot_with_tail(transcript.turns.len() - before)
}

/// The numbers a test runs on: the same ones for the same start.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }
}

/// An event of any kind but a reset or a truncation, on a few ids, in or out
/// of place.
fn any_event(dice: &mut Dice, transcript: &Transcript) -> AgentEvent {
    let item_id = format!("i{}", dice.roll(16));
    let other_id = format!("i{}", dice.roll(16));
    let request_id = format!("r{}", dice.roll(3));
    let words = format!("said after {}", transcript.seq());
    let new_turn = format!("t{}", transcript.seq());
    let turns = turn_ids(transcript);
    let turn = match turns.len() {
        0 => None,
        count => Some(turns[dice.roll(count as u64) as usize]),
    };
    match dice.roll(26) {
        0..=2 => started(&new_turn),
        3 => started(turn.unwrap_or(&new_turn)),
        4 => completed(turn.unwrap_or(&new_turn), StopReason::EndTurn),
        5 => completed(turn.unwrap_or(&new_turn), StopReason::Cancelled),
        6..=8 => upsert(text(&item_id, turn, ItemStatus::InProgress, &words)),
        9 | 10 => upsert(text(&item_id, None, ItemStatus::Completed, &words)),
        11 | 12 => upsert(tool_call(&item_id, None, Some(&other_id))),
        13 => upsert(nested_text(&item_id, &other_id, &words)),
        14 => upsert(background_task(&item_id, Some(&other_id), None)),
        15 | 16 => {
            let from = match transcript.item(&id(&item_id)).map(|item| &item.body) {
                Some(ItemBody::AssistantText { text }) => text.len() as u64,
                _ => 0,
            };
            delta(&item_id, TextChannel::Text, from, "more")
        }
        17 => delta(&item_id, TextChannel::Text, 1, "out of step"),
        18 => output(&item_id, "out", false),
        19 => close(&item_id, ItemStatus::Completed),
        20 => close(&item_id, ItemStatus::Retracted),
        21 | 22 => rebind(&item_id, &other_id),
        23 => open(approval(&request_id, Some(&item_id), "Run it?")),
        24 if dice.roll(2) == 0 => withdrawn(&request_id),
        24 => resolved(&request_id),
        _ => session_patch(json!({ "title": words })),
    }
}

/// A turn's start and end only look at the items kept for them, which are all
/// they may concern, whatever happened before.
#[test]
fn what_a_turn_may_close_or_take_in_is_kept_track_of() {
    let (mut were_open, mut were_early) = (0, 0);
    for start in 0..40 {
        let mut dice = Dice(start);
        let mut transcript = Transcript::new();
        for _ in 0..150 {
            let next = transcript.seq() + 1 + dice.roll(4);
            let item_id = format!("i{}", dice.roll(16));
            let event = match dice.roll(60) {
                0 => AgentEvent::ThreadReset,
                1 => truncate(&item_id),
                2 => {
                    let read_at = transcript.seq().saturating_sub(dice.roll(5));
                    transcript.seed(long_transcript(dice.roll(4) as usize), read_at);
                    continue;
                }
                // Names a turn that may start later.
                3..=8 => {
                    let turn = format!("t{next}");
                    upsert(text(&item_id, Some(&turn), ItemStatus::InProgress, "early"))
                }
                _ => any_event(&mut dice, &transcript),
            };
            apply_all(&mut transcript, &[event]);

            let turns = turn_ids(&transcript);
            for entry in &transcript.items {
                let item = &entry.item;
                let open = ends_with_turn(item);
                let named = item.turn_id.as_ref();
                let early = named.is_some_and(|turn| !turns.contains(&turn.as_str()));
                assert_eq!(transcript.open.contains(&item.id), open, "{item:?}");
                assert_eq!(transcript.early.contains(&item.id), early, "{item:?}");
                // A turn that is here has all that name it.
                if let Some(turn) = named.and_then(|turn| transcript.turn_index(turn)) {
                    assert_eq!(entry.turn, Some(transcript.turns[turn].no), "{item:?}");
                }
                were_open += usize::from(open);
                were_early += usize::from(early);
            }
        }
    }
    assert!(were_open > 0 && were_early > 0);
}

/// Whatever happens after a window was loaded, what changed since, put into
/// it, is that window as it is now; past a seed, a reset or a truncation the
/// most recent window comes whole.
#[test]
fn what_changed_put_into_an_earlier_window_makes_the_window_of_now() {
    let mut made = 0;
    for start in 0..40 {
        let mut dice = Dice(start);
        let mut transcript = Transcript::new();
        let mut held: Vec<TranscriptSnapshot> = Vec::new();
        let mut rebuilt_at = 0;
        for _ in 0..100 {
            let cut = ids(&transcript).get(dice.roll(16) as usize).map(|id| truncate(id));
            match (dice.roll(50), cut) {
                (0, _) => {
                    let read_at = transcript.seq().saturating_sub(dice.roll(5));
                    transcript.seed(long_transcript(dice.roll(4) as usize), read_at);
                    rebuilt_at = transcript.seq();
                }
                (1, _) => {
                    apply_all(&mut transcript, &[AgentEvent::ThreadReset]);
                    rebuilt_at = transcript.seq();
                }
                (2, Some(cut)) => {
                    apply_all(&mut transcript, &[cut]);
                    rebuilt_at = transcript.seq();
                }
                _ => {
                    let event = any_event(&mut dice, &transcript);
                    apply_all(&mut transcript, &[event]);
                }
            }
            for held in &held {
                let answer = transcript.snapshot_since(&since(held));
                if held.seq < rebuilt_at {
                    assert_eq!(answer, transcript.snapshot(), "start {start}");
                    continue;
                }
                assert_eq!(
                    merged(held, &answer),
                    Some(window_now(&transcript, held)),
                    "start {start}, from {} to {}: {answer:?}",
                    held.seq,
                    answer.seq
                );
                made += 1;
            }
            if dice.roll(8) == 0 {
                held.push(transcript.snapshot_with_tail(1 + dice.roll(4) as usize));
            }
        }
    }
    assert!(made > 0);
}

#[test]
fn a_client_that_has_the_window_is_told_what_changed() {
    let mut transcript = long_transcript(3);
    let running = [
        started("t"),
        upsert(user("u", Some("t"))),
        // Open when the client lost touch, one of them only half said.
        upsert(text("draft", Some("t"), ItemStatus::InProgress, "Look")),
        upsert(tool_call("call", None, None)),
        upsert(notice("hint")),
    ];
    apply_all(&mut transcript, &running);
    let held = transcript.snapshot_with_tail(2);
    let meanwhile = [
        delta("draft", TextChannel::Text, 4, "ing"),
        rebind("draft", "a"),
        close("a", ItemStatus::Completed),
        open(approval("r", Some("call"), "Run it?")),
        close("hint", ItemStatus::Retracted),
        completed("t", StopReason::EndTurn),
        started("t'"),
        upsert(user("u'", Some("t'"))),
    ];
    apply_all(&mut transcript, &meanwhile);

    let answer = transcript.snapshot_since(&since(&held));
    assert_eq!(answer.seq, transcript.seq());
    assert_eq!(answer.older, held.older);
    assert_eq!(ids_of(&answer.items), ["a", "call", "u'"]);
    let turns: Vec<&str> = answer.turns.iter().map(|turn| turn.turn_id.as_str()).collect();
    assert_eq!(turns, ["t", "t'"]);
    assert_eq!(answer.open_requests.len(), 1);
    let changes = answer.changes.as_ref().expect("only what changed");
    // u2 a2 u [a] [call] [u']
    assert_eq!(changes.at, [3, 4, 5]);
    assert_eq!((changes.items, changes.turns), (6, 3));
    let removed: HashSet<&str> = changes.removed.iter().map(ItemId::as_str).collect();
    assert_eq!(removed, HashSet::from(["draft", "hint"]));
    assert_eq!(merged(&held, &answer), Some(window_now(&transcript, &held)));

    // A client that is up to date is told nothing.
    let now = window_now(&transcript, &held);
    let answer = transcript.snapshot_since(&since(&now));
    assert!(answer.items.is_empty() && answer.turns.is_empty());
    assert_eq!(merged(&now, &answer), Some(now));
}

/// The vector the client reads too (`transcript.test.ts`), so both put an
/// answer in the same way.
#[test]
fn the_shared_answer_makes_the_shared_window() {
    let read = |case: &str| -> TranscriptSnapshot {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codeg-protocol/tests/fixtures/agent-contract")
            .join(format!("transcript_snapshot.since_{case}.json"));
        let text = std::fs::read_to_string(&path).expect("a fixture");
        serde_json::from_str(&text).expect("a snapshot")
    };
    assert_eq!(merged(&read("base"), &read("answer")), Some(read("result")));
}

#[test]
fn a_switch_since_is_told_like_anything_else() {
    let mut transcript = two_turns("t1", "t2");
    let before = transcript.snapshot();
    let switch = [
        upsert(item(json!({
            "id": "seg1:boundary",
            "status": "completed",
            "type": "segment_boundary",
            "from_instance": "codex",
            "to_instance": "claude_code",
            "method": "fresh_with_handoff",
            "reason": "switched",
        }))),
        session_patch(json!({ "instance": "claude_code" })),
        started("s1:t1"),
        upsert(user("s1:u1", Some("s1:t1"))),
    ];
    apply_all(&mut transcript, &switch);
    let answer = transcript.snapshot_since(&since(&before));
    assert_eq!(ids_of(&answer.items), ["seg1:boundary", "s1:u1"]);
    let after = merged(&before, &answer).expect("a window");
    assert_eq!(after, transcript.snapshot());

    apply_all(&mut transcript, &[said("s1:a1", Some("s1:t1"), "Hello")]);
    let answer = transcript.snapshot_since(&since(&after));
    assert_eq!(ids_of(&answer.items), ["s1:a1"]);
    assert_eq!(merged(&after, &answer), Some(transcript.snapshot()));
}

#[test]
fn the_window_comes_whole_when_what_changed_cannot_be_told() {
    // Each of these on its own.
    let rebuilds: [fn(&mut Transcript); 3] = [
        |transcript| apply_all(transcript, &[truncate("a4"), started("new")]),
        |transcript| apply_all(transcript, &[AgentEvent::ThreadReset]),
        |transcript| {
            let read_at = transcript.seq();
            transcript.seed(long_transcript(5), read_at);
        },
    ];
    for rebuild in rebuilds {
        let mut transcript = long_transcript(5);
        let held = transcript.snapshot_with_tail(2);
        rebuild(&mut transcript);
        let answer = transcript.snapshot_since(&since(&held));
        assert_eq!(answer.changes, None);
        assert_eq!(answer, transcript.snapshot());
        // From there on it can be.
        apply_all(&mut transcript, &[started("next"), said("n", None, "next")]);
        let next = transcript.snapshot_since(&since(&answer));
        assert_eq!(ids_of(&next.items), ["n"]);
        assert_eq!(merged(&answer, &next), Some(transcript.snapshot()));
    }

    // Cut at an item it doesn't have, nothing happened.
    let mut transcript = long_transcript(5);
    let held = transcript.snapshot_with_tail(2);
    apply_all(&mut transcript, &[truncate("nope")]);
    assert!(transcript.snapshot_since(&since(&held)).changes.is_some());

    // A client of another transcript: further on, or with other turns before
    // its window.
    let ahead = SnapshotSince {
        seq: transcript.seq() + 1,
        ..since(&held)
    };
    assert_eq!(transcript.snapshot_since(&ahead), transcript.snapshot());
    let mut elsewhere = since(&held);
    elsewhere.older.as_mut().expect("older turns").prefix_hash = "0".repeat(16);
    assert_eq!(transcript.snapshot_since(&elsewhere), transcript.snapshot());

    // More than a window.
    let held = long_transcript(1).snapshot();
    let window = long_transcript(1 + TRANSCRIPT_TAIL_TURNS);
    assert!(window.snapshot_since(&since(&held)).changes.is_some());
    let more = long_transcript(2 + TRANSCRIPT_TAIL_TURNS);
    assert_eq!(more.snapshot_since(&since(&held)), more.snapshot());
}

/// Pages above the window, or a conversation that grew on the page: all of it
/// stays, and is told about.
#[test]
fn a_client_with_more_than_a_window_keeps_all_of_it() {
    let mut transcript = long_transcript(130);
    let window = transcript.snapshot();
    let page = transcript
        .older_page(window.older.as_ref().expect("older turns"), 4)
        .expect("fresh cursor");
    let held = TranscriptSnapshot {
        turns: [page.turns, window.turns.clone()].concat(),
        items: [page.items, window.items.clone()].concat(),
        older: page.older,
        ..window.clone()
    };
    let more = [said("a7", Some("turn-7"), "paged in"), started("turn-130")];
    apply_all(&mut transcript, &more);

    let answer = transcript.snapshot_since(&since(&held));
    let changes = answer.changes.as_ref().expect("only what changed");
    assert_eq!((changes.items, changes.turns), (2 * 124, 125));
    // u6 a6 u7 [a7] …
    assert_eq!(changes.at, [3]);
    assert_eq!(merged(&held, &answer), Some(window_now(&transcript, &held)));

    // For the window alone, that reply is out of sight.
    let answer = transcript.snapshot_since(&since(&window));
    assert!(answer.items.is_empty());
    assert_eq!(merged(&window, &answer), Some(window_now(&transcript, &window)));
}

#[test]
fn only_what_changed_is_judged_by_the_budget() {
    let mib = "x".repeat(1024 * 1024);
    let ran = |call: &str| {
        [
            upsert(tool_call(call, None, None)),
            output(call, &mib, false),
            close(call, ItemStatus::Completed),
        ]
    };
    let mut transcript = run(&[started("t")]);
    for call in ["c0", "c1", "c2"] {
        apply_all(&mut transcript, &ran(call));
    }
    let held = transcript.snapshot();
    assert_eq!(held.trimmed, [id("c0")]);

    // What the client has stays with it, cut or whole.
    apply_all(&mut transcript, &ran("c3"));
    let answer = transcript.snapshot_since(&since(&held));
    assert_eq!(ids_of(&answer.items), ["c3"]);
    let now = merged(&held, &answer).expect("a window");
    assert_eq!(now.trimmed, [id("c0")]);

    // A cut one that changed comes as the budget has room for it.
    apply_all(&mut transcript, &[output("c0", "end", false)]);
    let answer = transcript.snapshot_since(&since(&now));
    assert_eq!(ids_of(&answer.items), ["c0"]);
    assert!(merged(&now, &answer).expect("a window").trimmed.is_empty());
}

/// An item that counted with an earlier turn until the one it names came: the
/// client can't know, so its count is what tells it to load the window.
#[test]
fn an_item_that_joins_the_window_unchanged_makes_the_count_disagree() {
    let mut transcript = long_transcript(3);
    apply_all(&mut transcript, &[said("early", Some("later"), "too soon")]);
    apply_all(&mut transcript, &[started("turn-3"), started("turn-4")]);
    let held = transcript.snapshot_with_tail(1);
    assert!(held.items.is_empty());
    apply_all(&mut transcript, &[started("later")]);
    let answer = transcript.snapshot_since(&since(&held));
    assert!(answer.items.is_empty());
    assert_eq!(merged(&held, &answer), None);
}
