//! Stitching segments into one stream, the post-passes, and the commands
//! over fixture stores (temp dirs, never a real home).

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Duration, SecondsFormat, TimeZone};
use codeg_history::history_events::NATIVE_CALL_ID_KEY;
use codeg_history::segments::{last_item, Boundary, Stretch};
use codeg_protocol::agent::{
    AnswerOrigin, IntentAction, IntentScope, MoveMethod, MoveReason, OptionIntent, RequestId,
    StopReason, ToolApproval, ToolCall, ToolCanonical, TurnOrigin, UserBlock, UserMessageSource,
};
use sea_orm::{ActiveModelTrait, ActiveValue::NotSet, IntoActiveModel, Set, TransactionTrait};
use serde_json::{json, Value};

use super::*;
use crate::acp::connection::ConnectionCommand;
use crate::acp::delegation::link::DelegationLink;
use crate::acp::rewind::{reply_before, resolve_rewind_cursor, MessagePlace};
use crate::app_error::AppErrorCode;
use crate::commands::conversation_ops::conversation_detail;
use crate::commands::token_usage::facts_from_detail;
use crate::db::entities::conversation::{self, ConversationKind};
use crate::db::service::agent_instance_service::{self, NewInstance};
use crate::db::service::token_usage_service::TimeSpan;
use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
use crate::driver::shell::testing::{
    eventually, every_capability, host_launch, session_state, FakeFactory,
};
use crate::driver::shell::{ConnectionShell, SessionTarget};
use crate::models::DbConversationDetail;
use crate::web::event_bridge::EventEmitter;

// ── Hand-built streams ──────────────────────────────────────────────────

fn started(turn: &str) -> AgentEvent {
    AgentEvent::TurnStarted {
        turn_id: TurnId::from(turn),
        attempt: 1,
        origin: TurnOrigin::Prompt,
    }
}

fn completed(turn: &str) -> AgentEvent {
    AgentEvent::TurnCompleted {
        turn_id: TurnId::from(turn),
        attempt: 1,
        origin: TurnOrigin::Prompt,
        stop_reason: StopReason::EndTurn,
        failure: None,
    }
}

fn text(id: &str, turn: Option<&str>) -> AgentEvent {
    AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::from(id),
            turn_id: turn.map(TurnId::from),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::AssistantText {
                text: id.to_owned(),
            },
        },
    }
}

/// Turn `turn` holding one text item `<label>:<turn>`.
fn turn(label: &str, turn: &str) -> Vec<AgentEvent> {
    vec![
        started(turn),
        text(&format!("{label}:{turn}"), Some(turn)),
        completed(turn),
    ]
}

fn instance(raw: &str) -> AgentInstanceId {
    raw.parse().expect("a valid instance id")
}

fn boundary(seq: i32, method: MoveMethod, anchor: Option<&str>) -> Boundary {
    Boundary {
        seq,
        from_instance: instance("codex"),
        to_instance: instance("codex@b"),
        method,
        reason: MoveReason::Manual,
        because: None,
        window: None,
        model: None,
        anchor_item: anchor.map(str::to_owned),
        began: Utc.with_ymd_and_hms(2026, 12, 22, 8, 59, 57).unwrap(),
        at: Utc.with_ymd_and_hms(2026, 12, 22, 9, 0, 0).unwrap(),
    }
}

fn segment(label: &str, before: Option<Boundary>, inner: Vec<Boundary>) -> Segment {
    Segment {
        label: label.to_owned(),
        instance: instance("codex@b"),
        kind: AgentType::Codex,
        external_id: Some("thread".to_owned()),
        store: None,
        stretch: Stretch::default(),
        opened_at: None,
        boundary_before: before,
        inner_boundaries: inner,
    }
}

/// `start:<turn>`, `item:<id>@<turn>` (`-` for none), `done:<turn>`.
fn shape(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            AgentEvent::TurnStarted { turn_id, .. } => format!("start:{turn_id}"),
            AgentEvent::TurnCompleted { turn_id, .. } => format!("done:{turn_id}"),
            AgentEvent::ItemUpsert { item } => format!(
                "item:{}@{}",
                item.id,
                item.turn_id.as_ref().map_or("-", TurnId::as_str)
            ),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn an_inner_boundary_follows_the_turn_holding_its_anchor() {
    let mut events = turn("s0", "t0");
    // The anchor names no turn: it is in the turn open when it arrives.
    events.extend([started("t1"), text("s0:anchor", None), completed("t1")]);
    events.extend(turn("s0", "t2"));
    let inner = vec![
        boundary(1, MoveMethod::ResumeInGroup, Some("s0:anchor")),
        boundary(2, MoveMethod::ResumeInGroup, Some("not-in-this-segment")),
        boundary(3, MoveMethod::ResumeInGroup, None),
    ];
    let stitched = stitch(vec![(segment("s0", None, inner), events)]);
    assert_eq!(
        shape(&stitched),
        vec![
            "start:t0",
            "item:s0:t0@t0",
            "done:t0",
            "start:t1",
            "item:s0:anchor@-",
            "done:t1",
            "item:s0:move:1@-",
            "start:t2",
            "item:s0:t2@t2",
            "done:t2",
            // No anchor here: after the segment's last event.
            "item:s0:move:2@-",
            "item:s0:move:3@-",
        ]
    );
    let transcript = replay(stitched);
    let boundary = transcript
        .item(&ItemId::from("s0:move:1"))
        .expect("the boundary item");
    assert!(matches!(
        boundary.body,
        ItemBody::SegmentBoundary {
            method: MoveMethod::ResumeInGroup,
            ..
        }
    ));
}

/// Nobody had the conversation open, or the anchor goes by another id here.
#[test]
fn an_inner_boundary_without_its_anchor_comes_before_what_was_written_since() {
    let at = |hour, minute, second| {
        Utc.with_ymd_and_hms(2026, 12, 22, hour, minute, second)
            .unwrap()
    };
    let asked = |id: &str, turn: &str, at: DateTime<Utc>| AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::from(id),
            turn_id: Some(TurnId::from(turn)),
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(at),
            body: ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: id.to_owned(),
                }],
                op_id: None,
            },
        },
    };
    let mut events = Vec::new();
    for (turn, at) in [
        ("t0", at(8, 0, 0)),
        // Sent as soon as the move was done, by a clock of whole seconds.
        ("t1", at(8, 59, 59)),
        ("t2", at(10, 0, 0)),
    ] {
        let said = asked(&format!("s0:u{turn}"), turn, at);
        events.extend([started(turn), said, completed(turn)]);
    }
    // One the running turn took in.
    events.insert(events.len() - 1, asked("s0:steer", "t2", at(12, 0, 0)));
    let later = |seq, began| Boundary {
        began,
        ..boundary(seq, MoveMethod::ResumeInGroup, None)
    };
    let inner = vec![
        boundary(1, MoveMethod::ResumeInGroup, Some("live:t0:3")),
        later(2, at(9, 30, 0)),
        later(3, at(11, 0, 0)),
        later(4, at(13, 0, 0)),
    ];
    assert_eq!(
        shape(&stitch(vec![(segment("s0", None, inner), events)])),
        vec![
            "start:t0",
            "item:s0:ut0@t0",
            "done:t0",
            "item:s0:move:1@-",
            "start:t1",
            "item:s0:ut1@t1",
            "done:t1",
            "item:s0:move:2@-",
            "start:t2",
            "item:s0:ut2@t2",
            "item:s0:move:3@-",
            "item:s0:steer@t2",
            "done:t2",
            // Nothing was written since.
            "item:s0:move:4@-",
        ]
    );
}

#[test]
fn a_fresh_segment_opens_with_its_boundary_and_keeps_its_turns_apart() {
    let mut first = turn("s0", "t0");
    first.extend(turn("s0", "t1"));
    let mut second = turn("s4", "t0");
    second.extend(turn("s4", "t1"));
    let stitched = stitch(vec![
        (segment("s0", None, Vec::new()), first),
        (
            segment(
                "s4",
                Some(boundary(4, MoveMethod::FreshWithHandoff, None)),
                Vec::new(),
            ),
            second,
        ),
    ]);
    assert_eq!(
        shape(&stitched),
        vec![
            "start:t0",
            "item:s0:t0@t0",
            "done:t0",
            "start:t1",
            "item:s0:t1@t1",
            "done:t1",
            "item:s4:move:4@-",
            "start:s4:t0",
            "item:s4:t0@s4:t0",
            "done:s4:t0",
            "start:s4:t1",
            "item:s4:t1@s4:t1",
            "done:s4:t1",
        ]
    );
    let transcript = replay(stitched);
    let turns: Vec<&str> = transcript.turns().map(|t| t.turn_id.as_str()).collect();
    assert_eq!(turns, vec!["t0", "t1", "s4:t0", "s4:t1"]);
}

#[test]
fn a_segment_that_read_nothing_still_shows_its_boundary() {
    let stitched = stitch(vec![
        (segment("s0", None, Vec::new()), Vec::new()),
        (
            segment(
                "s1",
                Some(boundary(1, MoveMethod::FreshWithHandoff, None)),
                Vec::new(),
            ),
            turn("s1", "t0"),
        ),
    ]);
    assert_eq!(
        shape(&stitched),
        vec!["item:s1:move:1@-", "start:t0", "item:s1:t0@t0", "done:t0"]
    );
}

/// Nobody answered the message, and a new session began with it.
#[test]
fn a_message_said_again_in_the_next_segment_shows_there_only() {
    let said = |id: &str, turn: &str, message: &str| AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::from(id),
            turn_id: Some(TurnId::from(turn)),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: message.to_owned(),
                }],
                op_id: None,
            },
        },
    };
    let shown = |again: &str| -> Vec<String> {
        let mut first = turn("s0", "t0");
        first.extend([
            started("t1"),
            said("s0:u1", "t1", "and the tests"),
            completed("t1"),
        ]);
        let mut second = turn("s1", "t0");
        second.insert(1, said("s1:u0", "t0", again));
        let fresh = boundary(1, MoveMethod::FreshWithHandoff, None);
        let stitched = stitch(vec![
            (segment("s0", None, Vec::new()), first),
            (segment("s1", Some(fresh), Vec::new()), second),
        ]);
        replay(stitched)
            .items()
            .filter(|item| item.status != ItemStatus::Retracted)
            .filter(|item| matches!(item.body, ItemBody::UserMessage { .. }))
            .map(|item| item.id.to_string())
            .collect()
    };
    assert_eq!(shown("and the tests"), ["s1:u0"]);
    assert_eq!(shown("another one"), ["s0:u1", "s1:u0"]);
}

/// A tool call item `id`, its native call id recorded as the history
/// converter records it.
fn tool_call(
    id: &str,
    native: Option<&str>,
    name: &str,
    input: Option<Value>,
    output: Option<&str>,
) -> AgentEvent {
    AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::from(id),
            turn_id: Some(TurnId::from("t0")),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::ToolCall(Box::new(ToolCall {
                name: name.to_owned(),
                canonical: ToolCanonical::Codeg,
                title: None,
                kind: None,
                input,
                input_streaming: None,
                output: output.map(str::to_owned),
                images: Vec::new(),
                exit_code: None,
                changes: Vec::new(),
                terminal_ref: None,
                locations: Vec::new(),
                approval: None,
                subagent_ref: None,
                extra: native.map(|native| json!({ NATIVE_CALL_ID_KEY: native })),
            })),
        },
    }
}

fn child(
    id: i32,
    parent_tool_use_id: Option<&str>,
    task_id: &str,
    status: &str,
) -> DbConversationSummary {
    let now = Utc::now();
    DbConversationSummary {
        id,
        folder_id: 1,
        title: Some(format!("  task {id}  ")),
        title_locked: false,
        agent_type: AgentType::Codex,
        status: status.into(),
        kind: ConversationKind::Delegate,
        model: None,
        git_branch: None,
        external_id: None,
        message_count: 0,
        child_count: 0,
        created_at: now,
        updated_at: now,
        pinned_at: None,
        turn_ended_at: None,
        read_through_at: None,
        cut_off_at: None,
        turn_failed: false,
        background_work: Vec::new(),
        parent_id: Some(1),
        parent_tool_use_id: parent_tool_use_id.map(str::to_owned),
        delegation_call_id: Some(task_id.to_owned()),
        origin_cwd: None,
        assistant_id: None,
        source: None,
        assistant_name: Some("Reviewer".into()),
        bot_uid: None,
        agent_instance: None,
        tag_ids: Vec::new(),
    }
}

fn delegation_of<'e>(events: &'e [AgentEvent], call: &str) -> Option<(usize, &'e Item)> {
    let id = format!("{call}:delegation");
    events.iter().enumerate().find_map(|(index, event)| match event {
        AgentEvent::ItemUpsert { item } if item.id.as_str() == id => Some((index, item)),
        _ => None,
    })
}

#[test]
fn delegation_calls_get_their_child_conversation() {
    let mut events = vec![
        started("t0"),
        // By its native id.
        tool_call(
            "s0:claude:x:t:toolu_1",
            Some("toolu_1"),
            "mcp__codeg-mcp__delegate_to_agent",
            Some(json!({"agent": "codex", "task": "review"})),
            None,
        ),
        // No native id recorded: by the task id its result announces.
        tool_call(
            "s0:pi:p:e1:2",
            None,
            "delegate_to_agent",
            None,
            Some("Delegation successful. task_id=task-2. Call get_delegation_status"),
        ),
        // A resume names its task in its arguments.
        tool_call(
            "s0:claude:x:t:toolu_3",
            Some("toolu_3"),
            "mcp__codeg-mcp__resume_delegation",
            Some(json!({"task_id": "task-1", "reason": "more"})),
            None,
        ),
        // Not a delegation, though its native id is a child's tool use.
        tool_call("s0:claude:x:t:toolu_9", Some("toolu_9"), "Bash", None, None),
        // Cline keys a call by its message: the native id isn't in the item
        // id, and the item id's last part (`1`) is no call id.
        tool_call(
            "s0:cline:s1:m:msg_2:1",
            Some("call_1"),
            "delegate_to_agent",
            None,
            None,
        ),
        completed("t0"),
    ];
    let children = vec![
        child(11, Some("toolu_1"), "task-1", "pending_review"),
        child(12, None, "task-2", "cancelled"),
        child(13, Some("toolu_9"), "task-9", "in_progress"),
        child(14, Some("call_1"), "task-4", "completed"),
        child(15, Some("1"), "task-5", "completed"),
    ];
    attach_delegations(&mut events, &children);

    let (at, delegation) = delegation_of(&events, "s0:claude:x:t:toolu_1").expect("toolu_1");
    assert_eq!(at, 2, "right after its call");
    assert_eq!(
        delegation.parent_id.as_ref().map(ItemId::as_str),
        Some("s0:claude:x:t:toolu_1")
    );
    assert_eq!(delegation.turn_id.as_ref().map(TurnId::as_str), Some("t0"));
    assert_eq!(delegation.status, ItemStatus::Completed);
    assert_eq!(
        delegation.body,
        ItemBody::Delegation {
            task_id: "task-1".into(),
            child_conversation_id: Some(11),
            child_connection_id: None,
            agent: Some(instance("codex")),
            preview: Some("task 11".into()),
            assistant_id: None,
            // Only with an assistant on the row.
            assistant_name: None,
        }
    );
    let (_, pi) = delegation_of(&events, "s0:pi:p:e1:2").expect("the pi call");
    assert_eq!(pi.status, ItemStatus::Failed);
    assert!(matches!(
        pi.body,
        ItemBody::Delegation {
            child_conversation_id: Some(12),
            ..
        }
    ));
    let (_, resumed) = delegation_of(&events, "s0:claude:x:t:toolu_3").expect("the resume");
    assert!(matches!(
        resumed.body,
        ItemBody::Delegation {
            child_conversation_id: Some(11),
            ..
        }
    ));
    assert!(delegation_of(&events, "s0:claude:x:t:toolu_9").is_none());
    let (_, cline) = delegation_of(&events, "s0:cline:s1:m:msg_2:1").expect("the cline call");
    assert!(matches!(
        cline.body,
        ItemBody::Delegation {
            child_conversation_id: Some(14),
            ..
        }
    ));

    // A transcript that already has the delegation keeps its own.
    let before = events.len();
    attach_delegations(&mut events, &children);
    assert_eq!(events.len(), before);
}

#[test]
fn approval_records_land_on_their_calls() {
    let mut events = vec![
        tool_call("s0:claude:x:t:toolu_1", Some("toolu_1"), "Bash", None, None),
        tool_call("s0:opencode:o:tool:call:7", Some("call:7"), "bash", None, None),
        tool_call("s0:claude:x:t:toolu_2", Some("toolu_2"), "Bash", None, None),
        tool_call("s0:cline:s1:m:msg_2:1", Some("call_1"), "execute_command", None, None),
        // Its id ends in `:1`, but it recorded no native id.
        tool_call("s0:gemini:g:p:3:1", None, "run_shell_command", None, None),
    ];
    let decided_at = Utc.with_ymd_and_hms(2026, 12, 22, 9, 30, 0).unwrap();
    let record = |tool_call_id: &str, option_kind: &str, origin: &str| ToolApprovalInfo {
        tool_call_id: tool_call_id.into(),
        option_kind: option_kind.into(),
        option_name: "Always Allow".into(),
        origin: origin.into(),
        decided_at,
    };
    attach_approvals(
        &mut events,
        &[
            record("toolu_1", "allow_always", "user"),
            // A native id with a `:` in it.
            record("call:7", "reject_once", "cli_policy"),
            record("call_1", "allow_once", "auto_review"),
            record("1", "reject_always", "user"),
        ],
    );
    let approval = |index: usize| match &events[index] {
        AgentEvent::ItemUpsert { item } => match &item.body {
            ItemBody::ToolCall(call) => call.approval.clone(),
            _ => None,
        },
        _ => None,
    };
    assert_eq!(
        approval(0),
        Some(ToolApproval {
            request_id: RequestId::from("approval:toolu_1"),
            option_id: None,
            label: Some("Always Allow".into()),
            intent: Some(OptionIntent {
                action: IntentAction::Allow,
                scope: IntentScope::Always,
            }),
            origin: Some(AnswerOrigin::User),
            at: Some(decided_at),
        })
    );
    let rejected = approval(1).expect("the opencode call");
    assert_eq!(
        rejected.intent,
        Some(OptionIntent {
            action: IntentAction::Reject,
            scope: IntentScope::Once,
        })
    );
    // A CLI run's id isn't kept on the record.
    assert_eq!(rejected.origin, Some(AnswerOrigin::Other));
    assert_eq!(approval(2), None);
    // Matched on the native id alone, never on a part of the item id.
    let cline = approval(3).expect("the cline call");
    assert_eq!(cline.request_id, RequestId::from("approval:call_1"));
    assert_eq!(cline.origin, Some(AnswerOrigin::AutoReview));
    assert_eq!(
        cline.intent,
        Some(OptionIntent {
            action: IntentAction::Allow,
            scope: IntentScope::Once,
        })
    );
    assert_eq!(approval(4), None);
}

#[test]
fn a_page_of_a_number_of_turns_is_never_more_than_the_cap() {
    assert_eq!(page_limit(0), 1);
    assert_eq!(page_limit(10), 10);
    assert_eq!(page_limit(10_000), MAX_PAGE_TURNS as usize);
}

#[test]
fn segment_stores_read_every_root_the_launch_resolves() {
    for record in crate::agents::catalog::all() {
        let roots: Vec<&str> = record
            .home_vars
            .iter()
            .filter_map(|vars| vars.first())
            .map(String::as_str)
            .collect();
        assert_eq!(
            SegmentStore::home_keys(record.kind),
            roots,
            "{:?}: SegmentStore reads other roots than ResolvedLaunch.home holds",
            record.kind
        );
        let vars = SegmentStore::vars(record.kind);
        for var in &record.store_vars {
            // Not where history is: Codex reads its rollouts under
            // `CODEX_HOME` (`CODEX_SQLITE_HOME` moves its state database),
            // Anthropic's folder, Kiro's database and Antigravity's file have
            // the sign-in, and Qoder's `QODER_CONFIG_DIR` already has its name
            // applied.
            let unread = matches!(
                (record.kind, var.as_str()),
                (AgentType::Codex, "CODEX_SQLITE_HOME")
                    | (AgentType::ClaudeCode, "ANTHROPIC_CONFIG_DIR")
                    | (AgentType::Antigravity, "AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
                    | (AgentType::Kiro, "KIRO_TEST_DB_PATH")
                    | (AgentType::Qoder, "QODER_CONFIG_DIR_NAME")
            );
            assert!(
                unread || vars.contains(&var.as_str()),
                "{:?}: {var} is missing from SegmentStore::vars",
                record.kind
            );
        }
    }
}

#[test]
fn a_fallback_session_that_fails_to_parse_fails_the_read() {
    let found = Some("1789527685000");
    // A legacy Cline task with a corrupt `api_conversation_history.json`.
    let corrupt = |_: &str| Err(ParseError::InvalidData("api_conversation_history.json".into()));
    let error = read_fallback(found, corrupt).expect_err("not an empty history");
    assert!(matches!(error, ParseError::InvalidData(_)), "{error:?}");

    // Missing too, or no fallback at all: the segment is skipped.
    let missing = |id: &str| Err(ParseError::ConversationNotFound(id.to_owned()));
    assert!(matches!(read_fallback(found, missing), Ok(None)));
    assert!(matches!(read_fallback(None, corrupt), Ok(None)));
}

// ── Fixture stores ──────────────────────────────────────────────────────

fn stamp(second: i64) -> String {
    (Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap() + Duration::seconds(second))
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn prompt(session: &str, uuid: &str, second: i64) -> Value {
    json!({"type": "user", "uuid": uuid, "sessionId": session, "timestamp": stamp(second),
           "message": {"role": "user", "content": format!("prompt {uuid}")}})
}

fn reply(session: &str, uuid: &str, second: i64, content: Value) -> Value {
    json!({"type": "assistant", "uuid": uuid, "sessionId": session, "timestamp": stamp(second),
           "message": {"id": format!("msg_{uuid}"), "role": "assistant",
                       "model": "claude-opus-5-5", "content": content}})
}

fn tool_result(
    session: &str,
    uuid: &str,
    second: i64,
    tool_use_id: &str,
    output: &str,
) -> Value {
    json!({"type": "user", "uuid": uuid, "sessionId": session, "timestamp": stamp(second),
           "message": {"role": "user", "content": [
               {"type": "tool_result", "tool_use_id": tool_use_id, "content": output,
                "is_error": false}]}})
}

/// `turns` prompt-and-answer turns of `session`: `<session>u<n>` answered
/// by `<session>a<n>`, from 1.
pub(crate) fn plain_turns(session: &str, turns: usize) -> Vec<Value> {
    (1..=turns)
        .flat_map(|n| {
            let second = (n * 10) as i64;
            [
                prompt(session, &format!("{session}u{n}"), second),
                reply(
                    session,
                    &format!("{session}a{n}"),
                    second + 1,
                    json!([{"type": "text", "text": format!("answer {n}")}]),
                ),
            ]
        })
        .collect()
}

/// [`plain_turns`], each answer costing 3 tokens in and `output` out.
fn counted_turns(session: &str, turns: usize, output: u64) -> Vec<Value> {
    let mut records = plain_turns(session, turns);
    for record in &mut records {
        if record["type"] == "assistant" {
            record["message"]["usage"] = json!({"input_tokens": 3, "output_tokens": output});
        }
    }
    records
}

/// A Claude config dir holding `session`'s transcript.
pub(crate) fn write_session(config_dir: &Path, session: &str, records: &[Value]) {
    let project = config_dir.join("projects").join("-Users-test-proj");
    std::fs::create_dir_all(&project).expect("project dir");
    let lines: Vec<String> = records.iter().map(Value::to_string).collect();
    std::fs::write(
        project.join(format!("{session}.jsonl")),
        lines.join("\n") + "\n",
    )
    .expect("write transcript");
}

fn store_json(config_dir: &Path) -> String {
    SegmentStore::from_home(
        AgentType::ClaudeCode,
        &BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), config_dir.to_path_buf())]),
        &BTreeMap::new(),
        &[],
    )
    .expect("a store")
    .to_json()
}

/// A Claude conversation on `instance` holding session `external_id`, and
/// its folder.
async fn moved_conversation(db: &AppDatabase, external_id: &str, instance: &str) -> (i32, i32) {
    let folder_id = seed_folder(db, "/tmp/codeg-a24-history").await;
    let row = conversation_service::create(
        &db.conn,
        folder_id,
        AgentType::ClaudeCode,
        Some("moved".into()),
        None,
    )
    .await
    .expect("create conversation");
    conversation_service::bind_external_id(&db.conn, row.id, external_id, &[])
        .await
        .expect("bind session");
    let row = conversation::Entity::find_by_id(row.id)
        .one(&db.conn)
        .await
        .expect("read conversation")
        .expect("the conversation");
    let id = row.id;
    let mut row = row.into_active_model();
    row.agent_instance = Set(Some(instance.to_owned()));
    row.update(&db.conn).await.expect("set the instance");
    (id, folder_id)
}

struct Move<'a> {
    seq: i32,
    method: &'a str,
    instances: (&'a str, &'a str),
    external_ids: (&'a str, &'a str),
    stores: (&'a Path, &'a Path),
    anchor: Option<&'a str>,
    status: MoveStatus,
}

async fn record_move(db: &AppDatabase, conversation_id: i32, m: Move<'_>) {
    let created_at = Utc.with_ymd_and_hms(2026, 12, 22, 8, 0, m.seq as u32).unwrap();
    conversation_instance_move::ActiveModel {
        id: NotSet,
        conversation_id: Set(conversation_id),
        seq: Set(m.seq),
        from_instance: Set(m.instances.0.to_owned()),
        to_instance: Set(m.instances.1.to_owned()),
        from_external_id: Set(Some(m.external_ids.0.to_owned())),
        to_external_id: Set(Some(m.external_ids.1.to_owned())),
        from_store: Set(Some(store_json(m.stores.0))),
        to_store: Set(Some(store_json(m.stores.1))),
        from_route: Set(None),
        method: Set(m.method.to_owned()),
        reason: Set("manual".to_owned()),
        actor: Set("interactive".to_owned()),
        status: Set(m.status),
        anchor_item: Set(m.anchor.map(str::to_owned)),
        failure_code: Set(None),
        window_id: Set(None),
        resets_at: Set(None),
        created_at: Set(created_at),
        committed_at: Set((m.status == MoveStatus::Committed).then_some(created_at)),
        rolled_back_at: Set(None),
        from_model: Set(None),
        to_model: Set(None),
        carried: Set(None),
        from_selection: Set(None),
        to_selection: Set(None),
        from_end: Set(None),
        to_start: Set(None),
        first_message: Set(None),
        first_message_id: Set(None),
        first_written: Set(None),
    }
    .insert(&db.conn)
    .await
    .expect("record the move");
}

/// A Claude conversation on session `external_id`, whose recorded store is
/// `config_dir`: read from there, never from a real home.
pub(crate) async fn conversation_in(
    db: &AppDatabase,
    config_dir: &Path,
    external_id: &str,
) -> i32 {
    let (id, _) = moved_conversation(db, external_id, "claude_code@b").await;
    record_move(
        db,
        id,
        Move {
            seq: 1,
            method: "resume_in_group",
            instances: ("claude_code", "claude_code@b"),
            external_ids: (external_id, external_id),
            stores: (config_dir, config_dir),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;
    id
}

fn item<'s>(items: &'s [Item], id: &str) -> &'s Item {
    items
        .iter()
        .find(|item| item.id.as_str() == id)
        .unwrap_or_else(|| panic!("no item {id}"))
}

/// `A:x → the same session on B → Fresh C:y` (and a rolled-back move to D): x is
/// read once from the folder A and B share, y from C, with both boundaries, the tail window and
/// one older page.
#[tokio::test]
async fn a_moved_conversation_reads_each_segment_once_from_its_own_store() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_b = homes.path().join("b");
    let store_c = homes.path().join("c");
    let store_d = homes.path().join("d");
    write_session(&store_b, "x", &plain_turns("x", 3));
    // D holds a y of its own that history must never read.
    write_session(&store_d, "y", &plain_turns("y", 1));
    let mut y = plain_turns("y", 124);
    y.extend([
        prompt("y", "yu125", 5000),
        reply(
            "y",
            "ya125",
            5001,
            json!([{"type": "tool_use", "id": "toolu_del",
                    "name": "mcp__codeg-mcp__delegate_to_agent",
                    "input": {"agent": "codex", "task": "review it"}}]),
        ),
        tool_result(
            "y",
            "yr125",
            5002,
            "toolu_del",
            "Delegation successful. task_id=task-1.",
        ),
        reply(
            "y",
            "yb125",
            5003,
            json!([{"type": "text", "text": "delegated"}]),
        ),
    ]);
    write_session(&store_c, "y", &y);

    let db = fresh_in_memory_db().await;
    let (id, folder_id) = moved_conversation(&db, "y", "claude_code@c").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "resume_in_group",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "x"),
            stores: (&store_b, &store_b),
            anchor: Some("s0:claude:x:a:xa2:0"),
            status: MoveStatus::Committed,
        },
    )
    .await;
    record_move(
        &db,
        id,
        Move {
            seq: 2,
            method: "fresh_with_handoff",
            instances: ("claude_code@b", "claude_code@c"),
            external_ids: ("x", "y"),
            stores: (&store_b, &store_c),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;
    record_move(
        &db,
        id,
        Move {
            seq: 3,
            method: "resume_in_group",
            instances: ("claude_code@c", "claude_code@d"),
            external_ids: ("y", "y"),
            stores: (&store_c, &store_d),
            anchor: None,
            status: MoveStatus::RolledBack,
        },
    )
    .await;
    let child = conversation_service::create_with_delegation(
        &db.conn,
        folder_id,
        AgentType::Codex,
        Some("review it".into()),
        None,
        Some(DelegationLink {
            parent_conversation_id: id,
            parent_tool_use_id: "toolu_del".into(),
            delegation_call_id: "task-1".into(),
            assistant: None,
            agent_instance: None,
        }),
    )
    .await
    .expect("the delegated child");
    tool_approval_service::record(
        &db.conn,
        id,
        &ToolApprovalInfo {
            tool_call_id: "toolu_del".into(),
            option_kind: "allow_always".into(),
            option_name: "Always Allow".into(),
            origin: "user".into(),
            decided_at: Utc.with_ymd_and_hms(2026, 12, 21, 11, 0, 0).unwrap(),
        },
    )
    .await
    .expect("record the approval");

    let data_dir = homes.path().join("data");
    let snapshot = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the history");
    // 3 turns of x and 125 of y: the window holds the last 120.
    assert_eq!(snapshot.turns.len(), TRANSCRIPT_TAIL_TURNS);
    assert_eq!(snapshot.turns[0].turn_id.as_str(), "yu6");
    let cursor = snapshot.older.clone().expect("older turns");
    assert_eq!((cursor.before, cursor.user_messages), (8, 8));
    let page = conversation_history_transcript_page_core(&db, &data_dir, id, cursor.clone(), None)
        .await
        .expect("the older page");
    // The navigator's outline of the same turns: their prompts, by the ids
    // the page gives them.
    let outline = conversation_history_transcript_outline_core(&db, &data_dir, id, cursor)
        .await
        .expect("the outline");
    assert_eq!(outline.turns, page.turns);
    let prompts: Vec<&ItemId> = page
        .items
        .iter()
        .filter(|item| matches!(item.body, ItemBody::UserMessage { .. }))
        .map(|item| &item.id)
        .collect();
    let outlined: Vec<&ItemId> = outline.items.iter().map(|item| &item.id).collect();
    assert_eq!(outlined, prompts);
    assert!(page.older.is_none());
    let turns: Vec<&str> = page.turns.iter().map(|t| t.turn_id.as_str()).collect();
    assert_eq!(turns, vec!["xu1", "xu2", "xu3", "yu1", "yu2", "yu3", "yu4", "yu5"]);

    let items: Vec<Item> = page
        .items
        .iter()
        .chain(&snapshot.items)
        .cloned()
        .collect();
    let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    let unique: HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len(), "an item twice: {ids:?}");
    for id in &ids {
        assert!(
            id.starts_with("s0:claude:x:")
                || id.starts_with("s2:claude:y:")
                || ["s0:move:1", "s2:move:2"].contains(id),
            "{id} is from no segment"
        );
    }
    assert_eq!(
        &ids[..9],
        &[
            "s0:claude:x:u:xu1",
            "s0:claude:x:a:xa1:0",
            "s0:claude:x:u:xu2",
            "s0:claude:x:a:xa2:0",
            // The move to B, after the turn of its anchor.
            "s0:move:1",
            "s0:claude:x:u:xu3",
            "s0:claude:x:a:xa3:0",
            // The Fresh move opens y's segment.
            "s2:move:2",
            "s2:claude:y:u:yu1",
        ]
    );
    assert_eq!(
        item(&items, "s0:move:1").body,
        ItemBody::SegmentBoundary {
            from_instance: instance("claude_code"),
            to_instance: instance("claude_code@b"),
            method: MoveMethod::ResumeInGroup,
            reason: MoveReason::Manual,
            because: None,
            window: None,
            model: None,
        }
    );
    assert_eq!(
        item(&items, "s2:move:2").body,
        ItemBody::SegmentBoundary {
            from_instance: instance("claude_code@b"),
            to_instance: instance("claude_code@c"),
            method: MoveMethod::FreshWithHandoff,
            reason: MoveReason::Manual,
            because: None,
            window: None,
            model: None,
        }
    );
    // y has 125 turns in C (D's single-turn y was never read).
    assert!(ids.contains(&"s2:claude:y:u:yu124"));

    // The post-passes, on the current segment's delegation.
    let call = item(&items, "s2:claude:y:t:toolu_del");
    let ItemBody::ToolCall(tool) = &call.body else {
        panic!("not a tool call: {call:?}");
    };
    let approval = tool.approval.as_ref().expect("the kept approval");
    assert_eq!(approval.label.as_deref(), Some("Always Allow"));
    assert_eq!(approval.origin, Some(AnswerOrigin::User));
    let delegation = item(&items, "s2:claude:y:t:toolu_del:delegation");
    assert_eq!(delegation.parent_id.as_ref(), Some(&call.id));
    assert!(matches!(
        &delegation.body,
        ItemBody::Delegation { task_id, child_conversation_id: Some(child_id), .. }
            if task_id == "task-1" && *child_id == child.id
    ));

    assert_eq!(snapshot.session.session_id.as_deref(), Some("y"));
    assert_eq!(snapshot.session.instance, Some(instance("claude_code@c")));

    // A cursor from another transcript is stale.
    let other = OlderCursor {
        before: 8,
        prefix_hash: "0000000000000000".into(),
        user_messages: 8,
    };
    let page =
        conversation_history_transcript_page_core(&db, &data_dir, id, other.clone(), None).await;
    let outline = conversation_history_transcript_outline_core(&db, &data_dir, id, other).await;
    for stale in [page, outline] {
        let stale = stale.expect_err("a stale cursor");
        assert!(matches!(stale.code, AppErrorCode::InvalidInput), "{stale:?}");
        assert_eq!(stale.i18n_key.as_deref(), Some(STALE_CURSOR_I18N_KEY));
    }
}

/// What B wrote stays under the divider when the conversation is read again,
/// though its anchor isn't in the session.
#[tokio::test]
async fn a_move_inside_a_session_stays_where_it_happened() {
    let homes = tempfile::tempdir().expect("tempdir");
    let home = homes.path().join("both");
    let mut x = plain_turns("x", 1);
    // The day after, when the move was a few hours old.
    x.extend([
        prompt("x", "xu2", 86_400),
        reply("x", "xa2", 86_401, json!([{"type": "text", "text": "on B"}])),
    ]);
    write_session(&home, "x", &x);
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "x", "claude_code@b").await;
    let within = Move {
        seq: 1,
        method: "resume_in_group",
        instances: ("claude_code", "claude_code@b"),
        external_ids: ("x", "x"),
        stores: (&home, &home),
        anchor: Some("s0:claude:forked:a:xa1:0"),
        status: MoveStatus::Committed,
    };
    record_move(&db, id, within).await;

    let snapshot = conversation_history_transcript_core(&db, &homes.path().join("data"), id)
        .await
        .expect("the history");
    let ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "s0:claude:x:u:xu1",
            "s0:claude:x:a:xa1:0",
            "s0:move:1",
            "s0:claude:x:u:xu2",
            "s0:claude:x:a:xa2:0",
        ]
    );
}

#[tokio::test]
async fn a_segment_whose_store_is_gone_is_skipped_and_said_to_be() {
    let homes = tempfile::tempdir().expect("tempdir");
    let gone = homes.path().join("gone");
    let store_b = homes.path().join("b");
    write_session(&store_b, "y", &plain_turns("y", 2));

    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "y"),
            stores: (&gone, &store_b),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;

    let snapshot = conversation_history_transcript_core(&db, &homes.path().join("data"), id)
        .await
        .expect("the rest still loads");
    let ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "s0:gap",
            "s1:move:1",
            "s1:claude:y:u:yu1",
            "s1:claude:y:a:ya1:0",
            "s1:claude:y:u:yu2",
            "s1:claude:y:a:ya2:0",
        ]
    );
    assert!(matches!(
        snapshot.items[0].body,
        ItemBody::Notice {
            code: Some(NoticeCode::HistoryUnreadable),
            ..
        }
    ));
    assert_eq!(snapshot.turns.len(), 2);
    assert!(snapshot.older.is_none());

    // The search has only what was said.
    let read = saved_transcript(&db, &homes.path().join("data"), id)
        .await
        .expect("the rest still loads");
    let first = read.transcript.items().next().expect("the move");
    assert_eq!(first.id.as_str(), "s1:move:1");

    // The session it is in now may not have been written yet.
    std::fs::remove_dir_all(&store_b).expect("drop B's folder");
    let snapshot = conversation_history_transcript_core(&db, &homes.path().join("data"), id)
        .await
        .expect("nothing of it loads");
    let ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["s0:gap", "s1:move:1"]);
}

/// `A:x → Fresh B:y`: each reply's own numbers, whichever segment it is in,
/// named by its item.
#[tokio::test]
async fn every_reply_of_a_moved_conversation_gets_what_it_cost() {
    let counted = |session: &str| {
        let mut records = plain_turns(session, 2);
        for (n, record) in records.iter_mut().enumerate() {
            if record["type"] == "assistant" {
                record["message"]["usage"] = json!({"input_tokens": 3, "output_tokens": 10 + n});
            }
        }
        records
    };
    let homes = tempfile::tempdir().expect("tempdir");
    let store_a = homes.path().join("a");
    let store_b = homes.path().join("b");
    write_session(&store_a, "x", &counted("x"));
    write_session(&store_b, "y", &counted("y"));
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "y"),
            stores: (&store_a, &store_b),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;

    let manager = ConnectionManager::new();
    let data_dir = homes.path().join("data");
    let replies = conversation_reply_stats_core(&manager, &db, &data_dir, id, None)
        .await
        .expect("the numbers");
    let got: Vec<(&str, u64)> = replies
        .iter()
        .map(|reply| {
            let usage = reply.usage.as_ref().expect("its usage");
            (reply.item_id.as_str(), usage.output_tokens)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("s0:claude:x:a:xa1:0", 11),
            ("s0:claude:x:a:xa2:0", 13),
            ("s1:claude:y:a:ya1:0", 11),
            ("s1:claude:y:a:ya2:0", 13),
        ]
    );
    assert!(replies
        .iter()
        .all(|reply| reply.models == ["claude-opus-5-5"]));
}

// ── The conversation detail over the same segments ──────────────────────

/// The segments of `id` as the app's installed source gives them.
async fn segments_at(db: &AppDatabase, data_dir: &Path, id: i32) -> ConversationSegments {
    StoredSegments::new(data_dir)
        .of(&db.conn, id)
        .await
        .expect("the segments")
}

async fn detail_at(db: &AppDatabase, data_dir: &Path, id: i32) -> DbConversationDetail {
    let segments = segments_at(db, data_dir, id).await;
    conversation_detail(&db.conn, segments)
        .await
        .expect("the detail")
        .detail
}

/// The output tokens of the turns, and of the whole.
fn output_of(detail: &DbConversationDetail) -> (Vec<u64>, Option<u64>) {
    let turns = detail.turns.iter().filter_map(|turn| turn.usage.as_ref());
    let whole = detail.session_stats.as_ref();
    (
        turns.map(|usage| usage.output_tokens).collect(),
        whole
            .and_then(|stats| stats.total_usage.as_ref())
            .map(|usage| usage.output_tokens),
    )
}

/// The output tokens of each agent of a conversation of several.
fn output_by_agent(detail: &DbConversationDetail) -> Vec<(AgentType, u64)> {
    detail
        .agent_stats
        .iter()
        .map(|of| {
            let usage = of.stats.as_ref().expect("stats").total_usage.as_ref();
            (of.agent_type, usage.expect("its usage").output_tokens)
        })
        .collect()
}

/// `A:x → Fresh B:y` (move 1), committed.
async fn move_afresh(db: &AppDatabase, id: i32, stores: (&Path, &Path)) {
    record_move(
        db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "y"),
            stores,
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;
}

#[tokio::test]
async fn detail_reads_the_accounts_own_store() {
    let homes = tempfile::tempdir().expect("tempdir");
    let default_home = homes.path().join("default");
    let work_home = homes.path().join("work");
    // The default account's folder has sessions by the same names.
    write_session(&default_home, "x", &counted_turns("x", 1, 1));
    write_session(&default_home, "z", &counted_turns("z", 1, 1));
    write_session(&work_home, "x", &counted_turns("x", 3, 10));
    let db = fresh_in_memory_db().await;
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[agent_setting_service::AgentDefaultInput {
            agent_type: AgentType::ClaudeCode,
            registry_id: "claude-code".into(),
            default_sort_order: 0,
        }],
    )
    .await
    .expect("the agent's row");
    agent_setting_service::update_preferences(
        &db.conn,
        AgentType::ClaudeCode,
        true,
        Some(json!({ "CLAUDE_CONFIG_DIR": default_home }).to_string()),
    )
    .await
    .expect("its folder");
    agent_instance_service::create(
        &db.conn,
        NewInstance {
            home_dir: Some(work_home.to_str().expect("a UTF-8 temp dir").to_owned()),
            ..NewInstance::login(AgentType::ClaudeCode, "work")
        },
    )
    .await
    .expect("the account");
    let data_dir = homes.path().join("data");

    let (id, folder_id) = moved_conversation(&db, "x", "claude_code@work").await;
    let detail = detail_at(&db, &data_dir, id).await;
    assert_eq!(output_of(&detail), (vec![10, 10, 10], Some(30)));
    assert!(!detail.incomplete);

    // Deleted, its folder left behind: read all the same.
    agent_instance_service::tombstone(&db.conn, &instance("claude_code@work"))
        .await
        .expect("delete the account");
    let detail = detail_at(&db, &data_dir, id).await;
    assert_eq!(output_of(&detail), (vec![10, 10, 10], Some(30)));
    assert!(!detail.incomplete);

    // An account nothing knows the folder of: not the default account's.
    let (lost, _) = moved_conversation(&db, "z", "claude_code@nobody").await;
    let detail = detail_at(&db, &data_dir, lost).await;
    assert!(detail.turns.is_empty());
    assert!(detail.incomplete);

    // The default account's own conversation reads as it always did.
    let own = conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
        .await
        .expect("a conversation of the default account");
    conversation_service::bind_external_id(&db.conn, own.id, "own", &[])
        .await
        .expect("bind session");
    write_session(&default_home, "own", &counted_turns("own", 2, 5));
    let detail = detail_at(&db, &data_dir, own.id).await;
    assert_eq!(output_of(&detail), (vec![5, 5], Some(10)));
    assert!(!detail.incomplete);
}

/// `A:x → Fresh B:y`: both sessions' turns in order and their usage added up,
/// everything about now from y. With A's folder gone it is incomplete, though
/// y alone has more turns than what was counted before the move.
#[tokio::test]
async fn a_moved_conversation_counts_every_segment() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_a = homes.path().join("a");
    let store_b = homes.path().join("b");
    let mut x = counted_turns("x", 2, 1000);
    for record in &mut x {
        if record["type"] == "assistant" {
            record["message"]["model"] = json!("claude-sonnet-4-5");
        }
    }
    write_session(&store_a, "x", &x);
    write_session(&store_b, "y", &counted_turns("y", 3, 10));
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    move_afresh(&db, id, (&store_a, &store_b)).await;
    let data_dir = homes.path().join("data");

    let detail = detail_at(&db, &data_dir, id).await;
    assert_eq!(
        output_of(&detail),
        (vec![1000, 1000, 10, 10, 10], Some(2030))
    );
    assert!(!detail.incomplete);
    assert!(detail.agent_stats.is_empty(), "it has been on one agent");
    assert!(detail.turn_agents.is_empty());
    let ids: HashSet<&str> = detail.turns.iter().map(|turn| turn.id.as_str()).collect();
    assert_eq!(ids.len(), 10, "each turn has an id of its own");
    let models: Vec<&str> = detail
        .turns
        .iter()
        .filter(|turn| turn.usage.is_some())
        .filter_map(|turn| turn.model.as_deref())
        .collect();
    assert_eq!(
        models,
        [
            "claude-sonnet-4-5",
            "claude-sonnet-4-5",
            "claude-opus-5-5",
            "claude-opus-5-5",
            "claude-opus-5-5",
        ]
    );
    assert_eq!(detail.summary.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(detail.summary.external_id.as_deref(), Some("y"));
    // The context window is what y holds, whatever x held.
    let y_alone = conversation_detail(
        &db.conn,
        segments_at(&db, &data_dir, id).await.current_only(),
    )
    .await
    .expect("y alone")
    .detail;
    let window = |detail: &DbConversationDetail| {
        detail
            .session_stats
            .as_ref()
            .and_then(|stats| stats.context_window_used_tokens)
    };
    assert_eq!(window(&detail), window(&y_alone));
    assert_eq!(detail.transcript_watermark, y_alone.transcript_watermark);
    assert_eq!(output_of(&y_alone), (vec![10, 10, 10], Some(30)));

    std::fs::remove_dir_all(&store_a).expect("drop A's folder");
    let read = conversation_detail(&db.conn, segments_at(&db, &data_dir, id).await)
        .await
        .expect("what is left");
    assert_eq!(output_of(&read.detail), (vec![10, 10, 10], Some(30)));
    assert!(read.detail.incomplete);
    let (_, moves) = conversation_service::get_with_moves(&db.conn, id)
        .await
        .expect("its move");
    let until_it_moved = TimeSpan {
        from: None,
        until: Some(moves[0].created_at),
    };
    assert_eq!(read.unread, [until_it_moved]);
}

/// A session that goes on under another source is one session still.
#[tokio::test]
async fn a_session_that_moved_is_not_counted_twice() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store = homes.path().join("a");
    write_session(&store, "x", &counted_turns("x", 3, 10));
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "x", "claude_code@b").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "resume_in_group",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "x"),
            stores: (&store, &store),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;

    let detail = detail_at(&db, &homes.path().join("data"), id).await;
    assert_eq!(output_of(&detail), (vec![10, 10, 10], Some(30)));
    assert!(!detail.incomplete);
}

/// A move commits while the history is being looked up. The one connection of
/// the test database serves whoever asks first: without one transaction over
/// the row and the moves, the move gets it between the two.
#[tokio::test]
async fn a_move_between_the_two_reads_is_not_doubled() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_a = homes.path().join("a");
    let store_b = homes.path().join("b");
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "x", "claude_code@a").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code@a", "claude_code@b"),
            external_ids: ("x", "y"),
            stores: (&store_a, &store_b),
            anchor: None,
            status: MoveStatus::Pending,
        },
    )
    .await;
    let commit = async {
        let txn = db.conn.begin().await.expect("begin");
        conversation::ActiveModel {
            id: Set(id),
            agent_instance: Set(Some("claude_code@b".into())),
            external_id: Set(Some("y".into())),
            ..Default::default()
        }
        .update(&txn)
        .await
        .expect("move the row");
        conversation_instance_move::Entity::update_many()
            .col_expr(
                conversation_instance_move::Column::Status,
                sea_orm::sea_query::Expr::value(MoveStatus::Committed),
            )
            .exec(&txn)
            .await
            .expect("commit the move");
        txn.commit().await.expect("commit");
    };

    let data_dir = homes.path().join("data");
    let (read, ()) = tokio::join!(segments_at(&db, &data_dir, id), commit);
    let sessions: Vec<Option<&str>> = read
        .segments
        .iter()
        .map(|segment| segment.external_id.as_deref())
        .collect();
    assert_eq!(sessions, [Some("x")], "as it stood before the move");
    assert_eq!(read.summary.external_id.as_deref(), Some("x"));

    let after = segments_at(&db, &data_dir, id).await;
    let sessions: Vec<(Option<&str>, bool)> = after
        .segments
        .iter()
        .map(|segment| (segment.external_id.as_deref(), segment.is_current))
        .collect();
    assert_eq!(sessions, [(Some("x"), false), (Some("y"), true)]);
}

/// Editing a message and forking name a turn to the agent, which knows its
/// current session only.
#[tokio::test]
async fn fork_and_rewind_see_only_the_current_segment() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_a = homes.path().join("a");
    let store_b = homes.path().join("b");
    write_session(&store_a, "x", &plain_turns("x", 2));
    write_session(&store_b, "y", &plain_turns("y", 1));
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    move_afresh(&db, id, (&store_a, &store_b)).await;
    let data_dir = homes.path().join("data");
    let current = segments_at(&db, &data_dir, id).await.current_only();
    let turns = conversation_detail(&db.conn, current)
        .await
        .expect("the current session")
        .detail
        .turns;

    let place = |text: &str| MessagePlace {
        text: text.to_owned(),
        repeats: 0,
        unanswered: None,
    };
    resolve_rewind_cursor(&turns, &place("prompt xu1"))
        .expect_err("the agent's session never had this message");
    assert_eq!(
        resolve_rewind_cursor(&turns, &place("prompt yu1")).expect("its own message"),
        Some("before:yu1".to_owned())
    );
    // Before its first message there is no reply to fork at.
    assert_eq!(reply_before(&turns, Some(&place("prompt yu1"))), None);
    assert_eq!(reply_before(&turns, None), Some("turn-1"));
}

/// A session one of a conversation's agents is on.
#[derive(Clone)]
struct OneAgent {
    instance: &'static str,
    session: &'static str,
    store: SegmentStore,
}

impl OneAgent {
    fn new(instance: &'static str, session: &'static str, home: &[(&str, &Path)]) -> Self {
        let home: BTreeMap<String, PathBuf> = home
            .iter()
            .map(|(name, dir)| ((*name).to_owned(), dir.to_path_buf()))
            .collect();
        let kind = self::instance(instance).kind();
        Self {
            instance,
            session,
            store: SegmentStore::from_home(kind, &home, &BTreeMap::new(), &[]).expect("a store"),
        }
    }

    fn parser(&self) -> Box<dyn crate::parsers::AgentParser> {
        build_agent_parser(instance(self.instance).kind(), &self.store.to_agent_env())
    }

    /// The items of all of its session, as the segment `label`.
    fn items(&self, label: &str) -> Vec<String> {
        let events = self.parser().read_events(self.session, label);
        items_of(&events.expect("the session"))
            .map(|item| item.id.as_str().to_owned())
            .collect()
    }

    /// The output tokens of all of its session's turns.
    fn output(&self) -> Vec<u64> {
        let detail = self.parser().get_conversation(self.session);
        let turns = detail.expect("the session").turns;
        turns
            .iter()
            .filter_map(|turn| Some(turn.usage.as_ref()?.output_tokens))
            .collect()
    }
}

/// The move `seq` between two agents: where it left the one's session, and,
/// with `to_start`, after what it came back to the other's.
async fn switch(
    db: &AppDatabase,
    conversation_id: i32,
    seq: i32,
    (from, to): (&OneAgent, &OneAgent),
    (from_end, to_start): (&str, Option<&str>),
) {
    let method = match to_start {
        Some(_) => "resume_with_handoff",
        None => "fresh_with_handoff",
    };
    let at = Utc.with_ymd_and_hms(2026, 12, 22, 9, 0, seq as u32).unwrap();
    conversation_instance_move::ActiveModel {
        conversation_id: Set(conversation_id),
        seq: Set(seq),
        from_instance: Set(from.instance.to_owned()),
        to_instance: Set(to.instance.to_owned()),
        from_external_id: Set(Some(from.session.to_owned())),
        to_external_id: Set(Some(to.session.to_owned())),
        from_store: Set(Some(from.store.to_json())),
        to_store: Set(Some(to.store.to_json())),
        method: Set(method.to_owned()),
        reason: Set("manual".to_owned()),
        actor: Set("interactive".to_owned()),
        status: Set(MoveStatus::Committed),
        from_end: Set(Some(from_end.to_owned())),
        to_start: Set(to_start.map(str::to_owned)),
        created_at: Set(at),
        committed_at: Set(Some(at)),
        ..Default::default()
    }
    .insert(&db.conn)
    .await
    .expect("record the move");
}

fn claude_on_x(config_dir: &Path) -> OneAgent {
    OneAgent::new("claude_code", "x", &[("CLAUDE_CONFIG_DIR", config_dir)])
}

/// A recorded session of two turns, of `codex` and of `pi`.
fn recorded_agents() -> (OneAgent, OneAgent) {
    let recordings = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings");
    let codex = recordings.join("codex/0.179.0/resume/transcript");
    let pi = recordings.join("pi/1.10.0/resume/transcript");
    (
        OneAgent::new(
            "codex",
            "01a2986b-90ec-7442-8804-b57fa3eb8846",
            &[("CODEX_HOME", &codex)],
        ),
        OneAgent::new(
            "pi",
            "b99595c4-def2-447b-916a-9b5c81ffba13",
            &[
                ("PI_CODING_AGENT_DIR", &pi),
                ("PI_CODING_AGENT_SESSION_DIR", &pi),
            ],
        ),
    )
}

/// `Claude:x → Codex → Claude:x → Pi → Claude:x`, one turn of x each time.
async fn back_twice(db: &AppDatabase, homes: &Path) -> (i32, OneAgent, OneAgent) {
    let store = homes.join("claude");
    write_session(&store, "x", &counted_turns("x", 3, 100));
    let claude = claude_on_x(&store);
    let (codex, pi) = recorded_agents();
    let end = |agent: &OneAgent, label: &str| agent.items(label).pop().expect("an item");
    let (codex_end, pi_end) = (end(&codex, "s1"), end(&pi, "s3"));
    let (x1, x2) = ("s0:claude:x:a:xa1:0", "s2:claude:x:a:xa2:0");

    let (id, _) = moved_conversation(db, "x", "claude_code").await;
    switch(db, id, 1, (&claude, &codex), (x1, None)).await;
    switch(db, id, 2, (&codex, &claude), (&codex_end, Some(x1))).await;
    switch(db, id, 3, (&claude, &pi), (x2, None)).await;
    switch(db, id, 4, (&pi, &claude), (&pi_end, Some(x2))).await;
    (id, codex, pi)
}

fn ids_of(items: &[Item]) -> Vec<&str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

#[tokio::test]
async fn a_conversation_of_several_agents_gives_every_turn_once() {
    let homes = tempfile::tempdir().expect("tempdir");
    let data_dir = homes.path().join("data");
    let db = fresh_in_memory_db().await;
    let (id, codex, pi) = back_twice(&db, homes.path()).await;

    let snapshot = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the history");
    let (codex_items, pi_items) = (codex.items("s1"), pi.items("s3"));
    let mut expected = vec!["s0:claude:x:u:xu1", "s0:claude:x:a:xa1:0", "s1:move:1"];
    expected.extend(codex_items.iter().map(String::as_str));
    expected.extend(["s2:move:2", "s2:claude:x:u:xu2", "s2:claude:x:a:xa2:0", "s3:move:3"]);
    expected.extend(pi_items.iter().map(String::as_str));
    expected.extend(["s4:move:4", "s4:claude:x:u:xu3", "s4:claude:x:a:xa3:0"]);
    assert_eq!(ids_of(&snapshot.items), expected);
    assert_eq!(snapshot.turns.len(), 7);
    assert_eq!(snapshot.session.session_id.as_deref(), Some("x"));

    let segments = segments_at(&db, &data_dir, id).await;
    let read = conversation_detail(&db.conn, segments)
        .await
        .expect("the detail");
    let output = [
        vec![100],
        codex.output(),
        vec![100],
        pi.output(),
        vec![100],
    ]
    .concat();
    let total = output.iter().sum();
    assert_eq!(output.len(), 7);
    assert_eq!(output_of(&read.detail), (output, Some(total)));
    assert_eq!(
        output_by_agent(&read.detail),
        [
            (AgentType::ClaudeCode, 300),
            (AgentType::Codex, codex.output().iter().sum::<u64>()),
            (AgentType::Pi, pi.output().iter().sum::<u64>()),
        ]
    );
    let ids: HashSet<&str> = read
        .detail
        .turns
        .iter()
        .map(|turn| turn.id.as_str())
        .collect();
    assert_eq!(ids.len(), read.detail.turns.len(), "a turn's id twice");
    let mut agents = read.agents.clone();
    assert_eq!(agents.len(), read.detail.turns.len());
    assert_eq!(agents, read.detail.turn_agents);
    agents.dedup();
    let claude = AgentType::ClaudeCode;
    assert_eq!(
        agents,
        [claude, AgentType::Codex, claude, AgentType::Pi, claude]
    );
    assert_eq!(read.title, None, "the conversation has left its first segment");

    let facts = facts_from_detail(&read.detail, &read.agents, Utc::now());
    let spent = |agent: &str| -> i64 {
        facts
            .iter()
            .filter(|fact| fact.agent_type.as_deref() == Some(agent))
            .map(|fact| fact.output_tokens)
            .sum()
    };
    assert_eq!(facts.len(), 7);
    assert_eq!(spent("claude_code"), 300);
    assert_eq!(spent("codex"), codex.output().iter().sum::<u64>() as i64);
    assert_eq!(spent("pi"), pi.output().iter().sum::<u64>() as i64);

    let manager = ConnectionManager::new();
    let replies = conversation_reply_stats_core(&manager, &db, &data_dir, id, None)
        .await
        .expect("the numbers");
    let counted = replies.iter().filter_map(|reply| reply.usage.as_ref());
    let counted: u64 = counted.map(|usage| usage.output_tokens).sum();
    assert_eq!(counted, total);
}

/// Pi went on with a session that shows no turn yet: what warming its cache
/// used is Pi's, and the turns are Claude Code's all the same.
#[tokio::test]
async fn an_agent_without_a_turn_counts_for_what_it_used() {
    let homes = tempfile::tempdir().expect("tempdir");
    let data_dir = homes.path().join("data");
    let (store, sessions) = (homes.path().join("claude"), homes.path().join("pi"));
    write_session(&store, "x", &counted_turns("x", 2, 100));
    std::fs::create_dir_all(&sessions).expect("sessions dir");
    let write_pi = |records: &[Value]| {
        let header = json!({"type": "session", "version": 3, "id": "p", "timestamp": stamp(100),
                            "cwd": "/Users/test/proj"});
        let records = std::iter::once(&header).chain(records);
        let lines: Vec<String> = records.map(Value::to_string).collect();
        std::fs::write(sessions.join("p.jsonl"), lines.join("\n") + "\n")
            .expect("write session");
    };
    let warmed = json!({"type": "usage", "id": "w1", "parentId": null, "timestamp": stamp(101),
                        "usage": {"input": 5, "output": 40, "cacheRead": 0, "cacheWrite": 0,
                                  "totalTokens": 45}});
    write_pi(&[warmed]);
    let claude = claude_on_x(&store);
    let pi = OneAgent::new(
        "pi",
        "p",
        &[
            ("PI_CODING_AGENT_DIR", &sessions),
            ("PI_CODING_AGENT_SESSION_DIR", &sessions),
        ],
    );
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "p", "pi").await;
    let row = conversation::ActiveModel {
        id: Set(id),
        agent_type: Set("pi".to_owned()),
        ..Default::default()
    };
    row.update(&db.conn).await.expect("set the agent");
    switch(&db, id, 1, (&claude, &pi), ("s0:claude:x:a:xa2:0", None)).await;

    let detail = detail_at(&db, &data_dir, id).await;
    assert_eq!(output_of(&detail), (vec![100, 100], Some(240)));
    assert_eq!(
        output_by_agent(&detail),
        [(AgentType::ClaudeCode, 200), (AgentType::Pi, 40)]
    );
    assert_eq!(detail.turn_agents, [AgentType::ClaudeCode; 4]);

    // Nothing used there: no numbers of its own, and no turn that is Pi's.
    write_pi(&[]);
    let detail = detail_at(&db, &data_dir, id).await;
    assert_eq!(output_of(&detail), (vec![100, 100], Some(200)));
    assert!(detail.agent_stats.is_empty());
    assert_eq!(detail.turn_agents, [AgentType::ClaudeCode; 4]);
}

/// The connection the last move opened reads the history before the move
/// commits, and shows what the conversation will.
#[tokio::test]
async fn a_session_come_back_to_shows_the_same_before_its_move_commits() {
    let homes = tempfile::tempdir().expect("tempdir");
    let data_dir = homes.path().join("data");
    let db = fresh_in_memory_db().await;
    let (id, _, pi) = back_twice(&db, homes.path()).await;
    let committed = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the history");

    conversation_instance_move::Entity::update_many()
        .col_expr(
            conversation_instance_move::Column::Status,
            sea_orm::sea_query::Expr::value(MoveStatus::Pending),
        )
        .filter(conversation_instance_move::Column::Seq.eq(4))
        .exec(&db.conn)
        .await
        .expect("take the commit back");
    conversation::ActiveModel {
        id: Set(id),
        agent_type: Set("pi".into()),
        agent_instance: Set(Some("pi".into())),
        external_id: Set(Some(pi.session.into())),
        ..Default::default()
    }
    .update(&db.conn)
    .await
    .expect("put the row back");

    let source = ConversationHistory::new(db.conn.clone(), &data_dir, Some(id));
    let launch = claude_launch("claude_code", &homes.path().join("claude"));
    let live = source
        .read(live_at(Some(id), "x", launch))
        .await
        .expect("the live history")
        .snapshot();
    assert_eq!(ids_of(&live.items), ids_of(&committed.items));
    assert_eq!(live.turns, committed.turns);
    // Everyone else sees it on Pi until then.
    let saved = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the saved history");
    let last = saved.items.last().expect("an item");
    assert!(last.id.as_str().starts_with("s3:pi:"), "{}", last.id);
}

/// The user goes on in the terminal with a session the conversation left: that
/// is nothing of the conversation's, until it comes back to the session.
#[tokio::test]
async fn a_session_that_grows_after_it_was_left_changes_nothing() {
    let homes = tempfile::tempdir().expect("tempdir");
    let data_dir = homes.path().join("data");
    let store = homes.path().join("claude");
    write_session(&store, "x", &counted_turns("x", 2, 100));
    let claude = claude_on_x(&store);
    let (codex, _) = recorded_agents();
    let events = claude.parser().read_events("x", "s0").expect("x");
    let left = last_item(&events).expect("an item").as_str().to_owned();
    assert_eq!(left, "s0:claude:x:a:xa2:0");

    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, codex.session, "codex").await;
    let mut row = conversation::Entity::find_by_id(id)
        .one(&db.conn)
        .await
        .expect("read the row")
        .expect("the row")
        .into_active_model();
    row.agent_type = Set("codex".to_owned());
    row.update(&db.conn).await.expect("on Codex");
    switch(&db, id, 1, (&claude, &codex), (&left, None)).await;
    let read = || async {
        let snapshot = conversation_history_transcript_core(&db, &data_dir, id)
            .await
            .expect("the history");
        (snapshot, output_of(&detail_at(&db, &data_dir, id).await))
    };
    let (before, output) = read().await;

    write_session(&store, "x", &counted_turns("x", 3, 100));
    let (after, output_after) = read().await;
    assert_eq!(after.items, before.items);
    assert_eq!(after.turns, before.turns);
    assert_eq!(output_after, output);

    // Back in it, what was added shows, in the segment it was found by.
    let codex_end = codex.items("s1").pop().expect("an item");
    switch(&db, id, 2, (&codex, &claude), (&codex_end, Some(&left))).await;
    conversation::ActiveModel {
        id: Set(id),
        agent_type: Set("claude_code".into()),
        agent_instance: Set(Some("claude_code".into())),
        external_id: Set(Some("x".into())),
        ..Default::default()
    }
    .update(&db.conn)
    .await
    .expect("back on Claude");
    let (back, output_back) = read().await;
    let shown = ids_of(&back.items);
    assert_eq!(
        shown[before.items.len()..],
        ["s2:move:2", "s2:claude:x:u:xu3", "s2:claude:x:a:xa3:0"]
    );
    assert_eq!(output_back.0.len(), output.0.len() + 1);
}

/// `Claude:x → Codex → Claude:x`, then a `/clear`: Claude goes on in another
/// file, and the segment the conversation is in with it. The one from before
/// is still what x holds. Left for Pi, the other file is read up to there,
/// though where x was left isn't in it.
#[tokio::test]
async fn a_clear_in_a_session_come_back_to_is_the_current_segments_alone() {
    let homes = tempfile::tempdir().expect("tempdir");
    let data_dir = homes.path().join("data");
    let store = homes.path().join("claude");
    write_session(&store, "x", &counted_turns("x", 2, 100));
    let mut clear = prompt("y", "yclear", 22);
    clear["message"]["content"] = json!(
        "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n\
         <command-args></command-args>"
    );
    let mut answer = reply("y", "ya1", 31, json!([{"type": "text", "text": "answer"}]));
    answer["message"]["usage"] = json!({"input_tokens": 3, "output_tokens": 7});
    let mut on_y = vec![clear, prompt("y", "yu1", 30), answer];
    write_session(&store, "y", &on_y);
    let claude_on_y = OneAgent::new("claude_code", "y", &[("CLAUDE_CONFIG_DIR", &store)]);
    let cleared = claude_on_y.items("s2");
    let cleared_end = cleared.last().expect("an item");
    assert_eq!(cleared_end, "s2:claude:y:a:ya1:0");

    let (claude, (codex, pi)) = (claude_on_x(&store), recorded_agents());
    let (codex_items, pi_items) = (codex.items("s1"), pi.items("s3"));
    let codex_end = codex_items.last().expect("an item");
    let left = "s0:claude:x:a:xa1:0";
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "x", "claude_code").await;
    switch(&db, id, 1, (&claude, &codex), (left, None)).await;
    switch(&db, id, 2, (&codex, &claude), (codex_end, Some(left))).await;

    let mut expected = vec!["s0:claude:x:u:xu1", left, "s1:move:1"];
    expected.extend(codex_items.iter().map(String::as_str));
    expected.push("s2:move:2");
    expected.extend(cleared.iter().map(String::as_str));
    let output = [vec![100], codex.output(), vec![7]].concat();
    let total = output.iter().sum();
    // The row names x the first time, and y once that was read.
    for _ in 0..2 {
        let snapshot = conversation_history_transcript_core(&db, &data_dir, id)
            .await
            .expect("the history");
        assert_eq!(ids_of(&snapshot.items), expected);
        assert_eq!(snapshot.session.session_id.as_deref(), Some("y"));
        let detail = detail_at(&db, &data_dir, id).await;
        assert_eq!(output_of(&detail), (output.clone(), Some(total)));
    }

    switch(&db, id, 3, (&claude_on_y, &pi), (cleared_end, None)).await;
    conversation::ActiveModel {
        id: Set(id),
        agent_type: Set("pi".into()),
        agent_instance: Set(Some("pi".into())),
        external_id: Set(Some(pi.session.into())),
        ..Default::default()
    }
    .update(&db.conn)
    .await
    .expect("on Pi");
    let mut later = reply("y", "ya2", 41, json!([{"type": "text", "text": "later"}]));
    later["message"]["usage"] = json!({"input_tokens": 3, "output_tokens": 50});
    on_y.extend([prompt("y", "yu2", 40), later]);
    write_session(&store, "y", &on_y);

    expected.push("s3:move:3");
    expected.extend(pi_items.iter().map(String::as_str));
    let output = [output, pi.output()].concat();
    let total = output.iter().sum();
    let snapshot = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the history");
    assert_eq!(ids_of(&snapshot.items), expected);
    let detail = detail_at(&db, &data_dir, id).await;
    assert_eq!(output_of(&detail), (output, Some(total)));
}

/// A launch of `instance_id` whose Claude home is `config_dir`; nothing runs it.
fn claude_launch(instance_id: &str, config_dir: &Path) -> ResolvedLaunch {
    ResolvedLaunch {
        instance: instance(instance_id),
        home: BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), config_dir.to_path_buf())]),
        ..crate::driver::shell::testing::launch()
    }
}

/// `A:x → Fresh B:y`, opened on y: the hosted connection's transcript is the
/// history view's, both segments and the older page included.
#[tokio::test]
async fn a_hosted_connection_starts_with_what_the_history_view_shows() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_a = homes.path().join("a");
    let store_b = homes.path().join("b");
    write_session(&store_a, "x", &plain_turns("x", 3));
    write_session(&store_b, "y", &plain_turns("y", 122));
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "y"),
            stores: (&store_a, &store_b),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;
    let data_dir = homes.path().join("data");
    let view = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the history view");

    let (tx, rx) = tokio::sync::mpsc::channel::<ConnectionCommand>(4);
    let shell = ConnectionShell::new("conn-history", rx);
    let mut launch = host_launch(
        FakeFactory::new(every_capability()),
        session_state("conn-history"),
        EventEmitter::Noop,
    );
    launch.launch = claude_launch("claude_code@b", &store_b);
    launch.segment = "s1".to_owned();
    launch.session = SessionTarget::Resume {
        session_id: "y".to_owned(),
        store: None,
    };
    launch.history = Some(Arc::new(ConversationHistory::new(
        db.conn.clone(),
        &data_dir,
        Some(id),
    )));
    let host = shell.host(launch);
    let test = async {
        eventually("the session is open", || {
            shell.transcript_snapshot().session.session_id.is_some()
        })
        .await;
        let live = shell.transcript_snapshot();
        assert_eq!(live.turns, view.turns);
        assert_eq!(live.items, view.items);
        assert_eq!(live.trimmed, view.trimmed);
        assert_eq!(live.older, view.older);
        let cursor = live.older.expect("older turns");
        let page = shell.transcript_page(&cursor, 120).expect("a fresh cursor");
        let view_page =
            conversation_history_transcript_page_core(&db, &data_dir, id, cursor, None)
                .await
                .expect("the older page");
        assert_eq!(page.turns, view_page.turns);
        assert_eq!(page.items, view_page.items);
        assert_eq!(page.items[0].id.as_str(), "s0:claude:x:u:xu1");
        tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

fn live_at(conversation_id: Option<i32>, session: &str, launch: ResolvedLaunch) -> HistoryAt {
    HistoryAt {
        conversation_id,
        session: Some(LiveSession {
            session_id: session.to_owned(),
            launch,
        }),
    }
}

fn first_item(transcript: &Transcript) -> Option<&str> {
    transcript.items().next().map(|item| item.id.as_str())
}

#[tokio::test]
async fn a_live_session_is_read_where_its_launch_keeps_it_and_the_row_stays() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_b = homes.path().join("b");
    write_session(&store_b, "x", &plain_turns("x", 1));
    write_session(&store_b, "x-fork", &plain_turns("x-fork", 1));
    let db = fresh_in_memory_db().await;
    // A move to B opens x there before it commits: the row is on A still.
    let (id, _) = moved_conversation(&db, "x", "claude_code@a").await;
    let source = ConversationHistory::new(db.conn.clone(), homes.path().join("data"), None);
    let launch = claude_launch("claude_code@b", &store_b);

    let moved = source
        .read(live_at(Some(id), "x", launch.clone()))
        .await
        .expect("x in B");
    assert_eq!(first_item(&moved), Some("s0:claude:x:u:xu1"));
    // A fork's session, which the row doesn't name yet either.
    let forked = source
        .read(live_at(Some(id), "x-fork", launch.clone()))
        .await
        .expect("the fork in B");
    assert_eq!(first_item(&forked), Some("s0:claude:x-fork:u:x-forku1"));
    let row = conversation_service::get_by_id(&db.conn, id)
        .await
        .expect("the row");
    assert_eq!(row.external_id.as_deref(), Some("x"));

    // A chat no prompt has linked yet has no history.
    let unlinked = source.read(live_at(None, "x", launch)).await.expect("read");
    assert!(unlinked.is_empty());
}

#[test]
fn a_native_session_is_read_as_segment_s0() {
    let home = tempfile::tempdir().expect("tempdir");
    write_session(home.path(), "sub", &plain_turns("sub", 2));
    let env = AgentEnv::with_overrides(&[(
        "CLAUDE_CONFIG_DIR",
        home.path().to_str().expect("a UTF-8 temp dir"),
    )]);
    let events = read_session(AgentType::ClaudeCode, &env, "sub", instance("claude_code"))
        .expect("the session");
    let snapshot = replay(events).snapshot();
    let ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "s0:claude:sub:u:subu1",
            "s0:claude:sub:a:suba1:0",
            "s0:claude:sub:u:subu2",
            "s0:claude:sub:a:suba2:0",
        ]
    );
    assert_eq!(snapshot.session.session_id.as_deref(), Some("sub"));
    assert_eq!(snapshot.session.instance, Some(instance("claude_code")));

    let missing = read_session(AgentType::ClaudeCode, &env, "nope", instance("claude_code"))
        .expect_err("no such session");
    assert!(matches!(missing.code, AppErrorCode::NotFound), "{missing:?}");
}

/// What a first load leaves out of the older calls comes when it is asked for,
/// with no agent running: of a conversation, and of a sub-agent's session.
#[tokio::test]
async fn the_calls_a_window_cut_are_read_whole() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store = homes.path().join("a");
    let mib = "x".repeat(1024 * 1024);
    let mut records = vec![prompt("x", "xu1", 0)];
    for n in 0..4 {
        let call = format!("toolu_{n}");
        let second = 10 * (n + 1);
        records.push(reply(
            "x",
            &format!("xa{n}"),
            second,
            json!([{"type": "tool_use", "id": &call, "name": "Bash",
                    "input": {"command": format!("run {n}")}}]),
        ));
        records.push(tool_result("x", &format!("xr{n}"), second + 1, &call, &mib));
    }
    write_session(&store, "x", &records);
    let db = fresh_in_memory_db().await;
    let id = conversation_in(&db, &store, "x").await;
    let data_dir = homes.path().join("data");

    let view = conversation_history_transcript_core(&db, &data_dir, id)
        .await
        .expect("the history view");
    assert_eq!(view.trimmed.len(), 2);
    let run_by = |items: &[Item], id: &ItemId| -> Option<String> {
        match &item(items, id.as_str()).body {
            ItemBody::ToolCall(call) => Some(call.input.as_ref()?["command"].to_string()),
            _ => None,
        }
    };
    assert_eq!(run_by(&view.items, &view.trimmed[0]), None);

    let asked = view.trimmed.clone();
    let answer = conversation_history_transcript_items_core(&db, &data_dir, id, asked)
        .await
        .expect("the calls");
    assert_eq!(ids_of(&answer.items), [view.trimmed[0].as_str(), view.trimmed[1].as_str()]);
    assert_eq!(run_by(&answer.items, &view.trimmed[0]).as_deref(), Some("\"run 0\""));
    assert_eq!(run_by(&answer.items, &view.trimmed[1]).as_deref(), Some("\"run 1\""));

    // The same session, with no conversation around it: its home is named, so
    // that no real one is read.
    let env = AgentEnv::with_overrides(&[(
        "CLAUDE_CONFIG_DIR",
        store.to_str().expect("a UTF-8 temp dir"),
    )]);
    let events = read_session(AgentType::ClaudeCode, &env, "x", instance("claude_code"))
        .expect("the session");
    let session = replay(events);
    assert_eq!(session.snapshot().trimmed, view.trimmed);
    assert_eq!(session.whole_items(&view.trimmed), answer);
}

#[tokio::test]
async fn a_native_session_of_another_kinds_instance_is_refused() {
    let db = fresh_in_memory_db().await;
    let home = tempfile::tempdir().expect("tempdir");
    let refused = conversation_history_session_transcript_core(
        &db,
        home.path(),
        AgentType::ClaudeCode,
        "sub".into(),
        Some(instance("codex@work")),
    )
    .await
    .expect_err("a Codex instance can't read a Claude session");
    assert!(matches!(refused.code, AppErrorCode::InvalidInput), "{refused:?}");
}

// ── What the search reads ───────────────────────────────────────────────

/// `A:x → Fresh B:y`: every item of both segments under the view's id.
#[tokio::test]
async fn the_search_reads_the_items_the_view_shows() {
    let homes = tempfile::tempdir().expect("tempdir");
    let store_a = homes.path().join("a");
    let store_b = homes.path().join("b");
    write_session(&store_a, "x", &plain_turns("x", 3));
    write_session(&store_b, "y", &plain_turns("y", 2));
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "y"),
            stores: (&store_a, &store_b),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;
    let data_dir = homes.path().join("data");
    let items = |transcript: &Transcript| -> Vec<Item> { transcript.items().cloned().collect() };

    let read = saved_transcript(&db, &data_dir, id).await.expect("the search's").transcript;
    let view = conversation_transcript(&db, &data_dir, id).await.expect("the view's");
    // Two items a turn, and the move between the segments.
    assert_eq!(items(&read).len(), 11);
    assert_eq!(items(&read), items(&view));
}

/// A message in the history says that agents sent it by the frame in it, which
/// anybody can copy: it is taken for one where there was such a delivery.
#[tokio::test]
async fn a_message_between_agents_is_one_that_was_delivered() {
    use crate::db::entities::collab_message::{self, Channel, MessageKind, MessageState};

    let report = "<codeg-report session_id=\"7\" title=\"UI\" status=\"completed\">\nDone.\n\
                  </codeg-report>";
    let said = |uuid: &str, second: i64, delivery: Option<&str>| {
        let mut content = vec![json!({"type": "text", "text": report})];
        content.extend(delivery.map(|id| {
            let frame = crate::acp::agent_mentions::render_operation_frame(id).expect("a frame");
            json!({"type": "text", "text": frame})
        }));
        json!({"type": "user", "uuid": uuid, "sessionId": "x", "timestamp": stamp(second),
               "message": {"role": "user", "content": content}})
    };
    let mut records = Vec::new();
    let sent = [Some("cd-1"), Some("cd-2"), Some("cd-3"), None];
    for (n, delivery) in (1i64..).zip(sent) {
        records.push(said(&format!("xu{n}"), n * 10, delivery));
        let answer = json!([{"type": "text", "text": "Good."}]);
        records.push(reply("x", &format!("xa{n}"), n * 10 + 1, answer));
    }
    let home = tempfile::tempdir().expect("tempdir");
    write_session(home.path(), "x", &records);
    let db = fresh_in_memory_db().await;
    let id = conversation_in(&db, home.path(), "x").await;
    let (other, _) = moved_conversation(&db, "z", "claude_code").await;
    let delivered = |to: i32, delivery: &str, lost: Option<&str>| collab_message::ActiveModel {
        id: NotSet,
        root_id: Set(to),
        from_id: Set(None),
        to_id: Set(to),
        kind: Set(MessageKind::Report),
        body: Set("Done.".to_owned()),
        from_epoch: Set(0),
        asked_in: Set(None),
        about_id: Set(None),
        run_id: Set(None),
        question_id: Set(None),
        state: Set(MessageState::Delivered),
        dropped: Set(None),
        delivery_id: Set(Some(delivery.to_owned())),
        lost_delivery_id: Set(lost.map(str::to_owned)),
        channel: Set(Some(Channel::Turn)),
        epoch: Set(0),
        again: Set(lost.is_some()),
        crossed: Set(false),
        created_at: Set(Utc::now()),
        settled_at: Set(None),
    };
    delivered(id, "cd-1", None).insert(&db.conn).await.expect("a message");
    // Its history stayed behind when that conversation was forked.
    delivered(other, "cd-3", None).insert(&db.conn).await.expect("a message");

    let data_dir = home.path().join("data");
    let sources = |transcript: &Transcript| -> Vec<(String, bool, Option<String>)> {
        let messages = transcript.items().filter_map(|item| match &item.body {
            ItemBody::UserMessage {
                source,
                content,
                op_id,
            } => {
                // Either way nobody sees the frame.
                let text = report.to_owned();
                assert_eq!(content, &[UserBlock::Text { text }], "{}", item.id);
                let collab = *source == UserMessageSource::Collab;
                Some((item.id.to_string(), collab, op_id.clone()))
            }
            _ => None,
        });
        messages.collect()
    };
    let is = |n: usize, delivery: Option<&str>| {
        let id = format!("s0:claude:x:u:xu{n}");
        (id, delivery.is_some(), delivery.map(str::to_owned))
    };
    let expected = [is(1, Some("cd-1")), is(2, None), is(3, Some("cd-3")), is(4, None)];
    let view = conversation_transcript(&db, &data_dir, id).await.expect("the view's");
    assert_eq!(sources(&view), expected);
    let search = saved_transcript(&db, &data_dir, id).await.expect("the search's");
    assert_eq!(sources(&search.transcript), expected);

    // It went out again under another id: it is known by both.
    delivered(id, "cd-9", Some("cd-2")).insert(&db.conn).await.expect("a message");
    let view = conversation_transcript(&db, &data_dir, id).await.expect("the view's");
    let expected = [is(1, Some("cd-1")), is(2, Some("cd-2")), is(3, Some("cd-3")), is(4, None)];
    assert_eq!(sources(&view), expected);
}

/// An agent's CLI deleted the session: nothing was said, and nothing failed.
#[tokio::test]
async fn a_session_that_is_gone_reads_as_empty() {
    let home = tempfile::tempdir().expect("tempdir");
    let db = fresh_in_memory_db().await;
    let id = conversation_in(&db, home.path(), "y").await;
    let read = saved_transcript(&db, &home.path().join("data"), id)
        .await
        .expect("no error");
    assert!(!read.in_part);
    let messages = read
        .transcript
        .items()
        .filter(|item| !matches!(item.body, ItemBody::SegmentBoundary { .. }))
        .count();
    assert_eq!(messages, 0);
}

/// A segment that can't be read now is told of, the last one too, and what the
/// other says is there. So is a message that was sent again after it.
#[cfg(unix)]
#[tokio::test]
async fn the_search_hears_of_what_was_left_out_and_of_what_was_said_again() {
    use std::os::unix::fs::PermissionsExt;

    let homes = tempfile::tempdir().expect("tempdir");
    let stores = ["a", "b"].map(|name| homes.path().join(name));
    let unanswered = prompt("x", "xu2", 20);
    let mut again = prompt("y", "yu0", 30);
    again["message"] = unanswered["message"].clone();
    let mut first = plain_turns("x", 1);
    first.push(unanswered);
    write_session(&stores[0], "x", &first);
    let mut second = vec![again];
    second.push(reply("y", "ya0", 31, json!([{"type": "text", "text": "answer 2"}])));
    write_session(&stores[1], "y", &second);
    let db = fresh_in_memory_db().await;
    let (id, _) = moved_conversation(&db, "y", "claude_code@b").await;
    record_move(
        &db,
        id,
        Move {
            seq: 1,
            method: "fresh_with_handoff",
            instances: ("claude_code", "claude_code@b"),
            external_ids: ("x", "y"),
            stores: (&stores[0], &stores[1]),
            anchor: None,
            status: MoveStatus::Committed,
        },
    )
    .await;
    let data_dir = homes.path().join("data");
    let read = || saved_transcript(&db, &data_dir, id);

    let whole = read().await.expect("both");
    assert!(!whole.in_part);
    let taken_back: Vec<&str> = whole.taken_back.iter().map(ItemId::as_str).collect();
    assert_eq!(taken_back, ["s0:claude:x:u:xu2"]);

    for (store, session, left) in [(&stores[0], "x", 2), (&stores[1], "y", 3)] {
        let file = store
            .join("projects")
            .join("-Users-test-proj")
            .join(format!("{session}.jsonl"));
        let mode = |mode| {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        mode(0o000);
        if std::fs::read(&file).is_ok() {
            // Root reads it all the same.
            return;
        }
        let part = read().await.expect("the other");
        mode(0o644);
        assert!(part.in_part, "{session}");
        let said = part.transcript.items().filter(|item| {
            let body = &item.body;
            matches!(body, ItemBody::UserMessage { .. } | ItemBody::AssistantText { .. })
        });
        assert_eq!(said.count(), left, "{session}");
    }
}

/// The view takes the session that ran in the folder when the conversation
/// began for the row's own. That may be another conversation's.
#[tokio::test]
async fn the_search_does_not_guess_a_session() {
    let folder = "/tmp/codeg-search-guess";
    let home = tempfile::tempdir().expect("tempdir");
    let chats = home.path().join(".gemini").join("tmp").join("guess").join("chats");
    std::fs::create_dir_all(&chats).expect("chats dir");
    std::fs::write(chats.with_file_name(".project_root"), folder).expect("project root");
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let session = json!({
        "sessionId": "found-by-time",
        "projectHash": "abc",
        "startTime": now,
        "lastUpdated": now,
        "messages": [
            {"id": "u1", "timestamp": now, "type": "user", "content": [{"text": "hello"}]},
            {"id": "a1", "timestamp": now, "type": "gemini", "content": "hi",
             "model": "gemini-3.1-pro-preview"},
        ],
    });
    std::fs::write(chats.join("session-guess.json"), session.to_string()).expect("the chat");

    let db = fresh_in_memory_db().await;
    let folder_id = seed_folder(&db, folder).await;
    let row = conversation_service::create(&db.conn, folder_id, AgentType::Gemini, None, None)
        .await
        .expect("create conversation");
    let (summary, _) = conversation_service::get_with_moves(&db.conn, row.id)
        .await
        .expect("the row");
    let fallback = SessionFallback::for_summary(&db.conn, &summary).await;
    let home = home.path().to_str().expect("a UTF-8 temp dir");
    let reads = || {
        vec![SegmentRead {
            segment: Segment {
                kind: AgentType::Gemini,
                external_id: Some("the-rows-own".to_owned()),
                ..segment("s0", None, Vec::new())
            },
            env: Some(AgentEnv::with_overrides(&[("GEMINI_CLI_HOME", home)])),
            current: true,
        }]
    };

    let view = read_segments(reads(), Some(&fallback)).expect("the view's");
    assert_eq!(view.resolved_external_id.as_deref(), Some("found-by-time"));
    assert!(!view.segments[0].1.is_empty());
    let search = read_segments(reads(), None).expect("the search's");
    assert_eq!(search.resolved_external_id, None);
    assert!(search.segments[0].1.is_empty());
}

#[test]
fn a_timestamp_helper_counts_seconds() {
    // Keeps the fixtures' clock honest: records sort by these.
    let parsed = DateTime::parse_from_rfc3339(&stamp(61)).expect("RFC 3339");
    assert_eq!(parsed.to_rfc3339(), "2026-12-21T10:01:01+00:00");
}
