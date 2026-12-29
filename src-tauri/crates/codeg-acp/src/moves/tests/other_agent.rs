//! A conversation goes on with another agent, and comes back.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use codeg_protocol::agent::AgentEvent;
use sea_orm::TransactionTrait;

use super::*;
use crate::db::entities::{chat_channel, chat_channel_sender_context, token_usage_turn};
use crate::db::error::DbError;
use crate::db::service::{conversation_service, sent_prompt_service};
use crate::db::service::token_usage_service::{self, UsageFact};
use crate::models::ConversationSelection;
use crate::moves::handoff::{handoff, Told};
use crate::moves::history::tests::tool;
use crate::moves::store::row_lock_key;

const CLAUDE: AgentType = AgentType::ClaudeCode;
/// The last item of the session the conversation leaves first.
const LEFT: &str = "s0:claude:one:a1";
/// The id the first message to another agent is sent under.
const MESSAGE: &str = "message-1";

/// The source `kind`'s own settings are.
fn own(kind: AgentType) -> AgentInstanceId {
    AgentInstanceId::default_for(kind)
}

fn failed() -> MoveError {
    MoveError::Failed {
        message: "it doesn't start".to_owned(),
    }
}

fn unclear() -> MoveError {
    MoveError::Refused {
        reason: RefuseReason::Other,
    }
}

fn went() -> Vec<Item> {
    vec![
        user("s0:claude:one:u1", "hello there"),
        assistant(LEFT, "General Kenobi"),
    ]
}

/// A switch the user asked for, with the message to go on with.
fn with_message(text: &str) -> MoveOpts {
    MoveOpts {
        first_message: Some(says(text)),
        first_message_id: Some(MESSAGE.to_owned()),
        ..by_hand()
    }
}

/// `opts`, for an agent opened with a model, a mode and how much it thinks.
fn opened_with(opts: MoveOpts) -> MoveOpts {
    MoveOpts {
        model: OnModel::Choice(Some("pro".to_owned())),
        start: SwitchStart {
            mode: Some("ask".to_owned()),
            options: [("thinking".to_owned(), "low".to_owned())].into(),
            ..SwitchStart::default()
        },
        ..opts
    }
}

/// `mode`, which the user picked, and `options`.
fn settings(mode: &str, options: &[(&str, &str)]) -> ConversationSelection {
    ConversationSelection {
        mode_id: Some(mode.to_owned()),
        composer_mode_id: None,
        picked_mode: Some(mode.to_owned()),
        config_values: options
            .iter()
            .map(|(id, value)| (id.to_string(), value.to_string()))
            .collect(),
        unchosen: Default::default(),
    }
}

/// What a conversation whose agent was [`opened_with`] that is set to.
fn as_opened() -> Option<ConversationSelection> {
    Some(settings("ask", &[("model", "pro"), ("thinking", "low")]))
}

/// `kind`'s own settings keep their sessions in a folder of theirs, which holds
/// one: its id.
fn agent(h: &Harness, kind: AgentType) -> &'static str {
    let dir = match kind {
        // Its folder has the program's name.
        AgentType::OpenCode => h.dir("open_code/opencode"),
        _ => h.dir(&kind.as_wire()),
    };
    let (var, session) = match kind {
        AgentType::ClaudeCode => {
            let said = claude_line(CLAUDE_ID, "hello there");
            write(&claude_file(&dir, CLAUDE_ID), &said);
            (CLAUDE_CONFIG_DIR, CLAUDE_ID)
        }
        AgentType::Codex => {
            let thread = serde_json::json!({"id": ROOT, "model_provider": "openai"});
            write(&rollout(&dir, "09-00-00", ROOT), &meta(thread));
            (CODEX_HOME, ROOT)
        }
        AgentType::Pi => {
            let name = format!("2026-12-20T10-00-00-000Z_{PI_ID}.jsonl");
            let header = serde_json::json!({"type": "session", "id": PI_ID});
            write(
                &dir.join("sessions/--Users-demo-app--").join(name),
                &format!("{header}\n"),
            );
            (PI_AGENT_DIR, PI_ID)
        }
        AgentType::OpenCode => ("XDG_DATA_HOME", "s-1"),
        _ => ("OWN_HOME", "s-1"),
    };
    h.instance(&own(kind), var, &dir);
    session
}

/// A conversation that began with `kind`, in the session [`agent`] keeps, and
/// went on with Gemini (Pi, when it was with Gemini).
async fn left(h: &Harness, kind: AgentType) -> i32 {
    let session = agent(h, kind);
    let away = match kind {
        AgentType::Gemini => AgentType::Pi,
        _ => AgentType::Gemini,
    };
    agent(h, away);
    let conv = h.conversation(kind, Some(session)).await;
    h.runtime.set(|state| {
        state.items = went();
        state.saved_end = Some(ItemId::new(LEFT));
        state.new_session_id = "away".to_owned();
    });
    let opts = MoveOpts {
        first_message_id: None,
        ..with_message("go on")
    };
    let done = h.move_to(conv, &own(away), opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
    h.runtime
        .set(|state| state.new_session_id = "fresh-session".to_owned());
    conv
}

/// A Claude conversation, and Gemini to go on with.
async fn claude_and_gemini(h: &Harness) -> i32 {
    let session = agent(h, CLAUDE);
    agent(h, AgentType::Gemini);
    h.runtime.set(|state| {
        state.items = went();
        state.saved_end = Some(ItemId::new(LEFT));
    });
    h.conversation(CLAUDE, Some(session)).await
}

impl Harness {
    /// The agent the conversation is with, and the session it is in.
    async fn with(&self, id: i32) -> (String, Option<String>) {
        let row = self.conv(id).await;
        (row.agent_type, row.external_id)
    }

    async fn settle(&self, id: i32, goes_on: bool) -> Result<(), MoveError> {
        settle_pending_handoff(&self.db.conn, &self.runtime, id, goes_on).await
    }

    /// Codeg starts again, and nobody else uses its data.
    async fn starts_again(&self) -> usize {
        let since = Some(Utc::now() + Duration::seconds(1));
        recover_agent_switches(&self.db.conn, since).await
    }

    /// Whether the agent has the message sent under `message`; `None`: it wasn't
    /// sent.
    async fn has(&self, message: &str) -> Option<bool> {
        let sent = sent_prompt_service::get(&self.db.conn, message).await.unwrap();
        sent.map(|sent| sent.confirmed_at.is_some())
    }

    fn restored(&self, id: i32) -> bool {
        self.runtime.calls().contains(&FakeMoveCall::RestoreQueue(id))
    }

    /// Commits fail from now on, or work again.
    async fn commits_fail(&self, fail: bool) {
        self.no_row_gets("committed", fail).await;
    }

    /// The same of rollbacks.
    async fn rollbacks_fail(&self, fail: bool) {
        self.no_row_gets("rolled_back", fail).await;
    }

    async fn no_row_gets(&self, status: &str, fail: bool) {
        let sql = if fail {
            format!(
                "CREATE TRIGGER no_{status} BEFORE UPDATE ON conversation_instance_move \
                 WHEN NEW.status = '{status}' BEGIN SELECT RAISE(ABORT, 'disk full'); END"
            )
        } else {
            format!("DROP TRIGGER no_{status}")
        };
        self.db.conn.execute_unprepared(&sql).await.unwrap();
    }

    /// What is picked for the conversation's next message.
    async fn next(&self, id: i32) -> Option<NextSource> {
        let row = conversation_source_service::get(&self.db.conn, id).await.unwrap();
        row.as_ref().and_then(conversation_source_service::next_of)
    }

    async fn pick(&self, id: i32, next: Option<&NextSource>) {
        conversation_source_service::set_next(&self.db.conn, id, next)
            .await
            .unwrap();
    }

    /// What the conversation's agent is set to.
    async fn selection(&self, id: i32) -> Option<ConversationSelection> {
        ConversationSelection::parse(self.conv(id).await.selector_state.as_deref())
    }
}

fn claude(session: &str) -> (String, Option<String>) {
    ("claude_code".to_owned(), Some(session.to_owned()))
}

fn gemini(session: &str) -> (String, Option<String>) {
    ("gemini".to_owned(), Some(session.to_owned()))
}

// ---------------------------------------------------------------------------
// How it goes on
// ---------------------------------------------------------------------------

#[tokio::test]
async fn another_agent_starts_with_the_latest_of_the_conversation() {
    let h = Harness::new().await;
    let session = agent(&h, CLAUDE);
    let conv = h.conversation(CLAUDE, Some(session)).await;
    let latest = MovePlan::FreshWithHandoff {
        why: HandoffReason::OtherAgent,
    };
    for kind in [
        AgentType::Codex,
        AgentType::Pi,
        AgentType::OpenCode,
        AgentType::Gemini,
        AgentType::ZCode,
    ] {
        agent(&h, kind);
        assert_eq!(h.plan(conv, &own(kind)).await, latest, "{kind}");
    }

    // Something was said, and nothing of it is left.
    h.runtime.set(|state| state.items.clear());
    let mut row = h.conv(conv).await.into_active_model();
    row.message_count = Set(2);
    row.update(&h.db.conn).await.unwrap();
    let nothing = MovePlan::Refuse {
        reason: RefuseReason::NoHistory,
    };
    assert_eq!(h.plan(conv, &own(AgentType::Pi)).await, nothing);
    // Reading how it would go on leaves everything as it was.
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());
}

/// An agent that can look up what it isn't told is told how; for any other the
/// note says only that something is missing.
#[tokio::test]
async fn an_agent_is_told_how_to_look_up_what_was_left_out() {
    for looks_up in [true, false] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        h.runtime.set(|state| {
            state.context_window = Some(4_000);
            state.looks_up = looks_up;
            let long = "word ".repeat(200);
            state.items.extend((0..10).map(|n| assistant(&format!("b{n}"), &long)));
        });
        let done = h.move_to(conv, &own(AgentType::Gemini), with_message("go on")).await;
        assert_eq!(done.unwrap(), outcome(MoveMethod::FreshWithHandoff, false));
        let (handoff, _) = h.sent();
        assert!(handoff.contains("[earlier messages omitted"), "{handoff}");
        let rest = format!("get_session_info (codeg-mcp) with session_id {conv} ");
        assert_eq!(handoff.contains(&rest), looks_up, "{handoff}");
    }
}

/// Whatever the agent and however large its model's window: a new session is told
/// 20,000 tokens at most, and so is one that is gone back to. A long first message
/// takes nothing from that.
#[tokio::test]
async fn an_agent_is_told_no_more_than_it_may_be() {
    for (kind, first) in [
        (AgentType::Codex, "go on".to_owned()),
        (AgentType::Gemini, "x".repeat(1_200_000)),
    ] {
        let h = Harness::new().await;
        let session = agent(&h, CLAUDE);
        agent(&h, kind);
        h.runtime.set(|state| {
            state.context_window = Some(1_000_000);
            state.items = went();
            state.saved_end = Some(ItemId::new(LEFT));
            let long = "word ".repeat(1_000);
            state.items.extend((0..60).map(|n| assistant(&format!("b{n}"), &long)));
        });
        let conv = h.conversation(CLAUDE, Some(session)).await;
        let done = h.move_to(conv, &own(kind), with_message(&first)).await;
        assert_eq!(done.unwrap(), outcome(MoveMethod::FreshWithHandoff, false));
        let told = estimate_tokens(&h.sent().0);
        assert!((18_000..=20_000).contains(&told), "{kind}: {told}");

        // Back, after as much again.
        h.runtime.set(|state| {
            let long = "word ".repeat(1_000);
            let more = (0..60).map(|n| assistant(&format!("s1:x:y:b{n}"), &long));
            state.items.extend(more);
        });
        let back = MoveOpts {
            first_message_id: None,
            ..with_message("and?")
        };
        let done = h.move_to(conv, &own(CLAUDE), back).await.unwrap();
        assert_eq!(done, outcome(MoveMethod::ResumeWithHandoff, false));
        let told = estimate_tokens(&h.sent().0);
        assert!((18_000..=20_000).contains(&told), "back from {kind}: {told}");
    }
}

#[tokio::test]
async fn a_conversation_goes_back_only_to_a_session_that_can_be_trusted() {
    let why = HandoffReason::OtherAgent;
    let returns = MovePlan::ResumeWithHandoff { why };
    let starts = MovePlan::FreshWithHandoff { why };
    for (kind, plan) in [
        (CLAUDE, &returns),
        (AgentType::Codex, &returns),
        (AgentType::Pi, &returns),
        (AgentType::OpenCode, &returns),
        (AgentType::ZCode, &returns),
        (AgentType::Gemini, &starts),
    ] {
        let h = Harness::new().await;
        let conv = left(&h, kind).await;
        assert_eq!(&h.plan(conv, &own(kind)).await, plan, "{kind}");
    }

    for kind in [CLAUDE, AgentType::Codex, AgentType::OpenCode] {
        // Where it ended isn't known.
        let h = Harness::new().await;
        let conv = left(&h, kind).await;
        let mut row = h.rows(conv).await.remove(0).into_active_model();
        row.from_end = Set(None);
        row.update(&h.db.conn).await.unwrap();
        assert_eq!(h.plan(conv, &own(kind)).await, starts, "{kind}");

        // Another conversation is in it.
        let h = Harness::new().await;
        let conv = left(&h, kind).await;
        let session = agent(&h, kind);
        h.conversation(kind, Some(session)).await;
        assert_eq!(h.plan(conv, &own(kind)).await, starts, "{kind}");

        // Another one was: a fork of this one shows it as its own.
        let h = Harness::new().await;
        let conv = left(&h, kind).await;
        let fork = h.conversation(AgentType::Gemini, Some("forked")).await;
        let forked = ForkedSession {
            conversation_id: fork,
            session_id: "forked",
            item: &|_| None,
        };
        copy_moves_for_fork(&h.db.conn, conv, fork, &forked)
            .await
            .unwrap();
        assert_eq!(h.plan(conv, &own(kind)).await, starts, "{kind}");
        assert_eq!(h.plan(fork, &own(kind)).await, starts, "{kind}");
    }

    // Its file is gone.
    let h = Harness::new().await;
    let conv = left(&h, CLAUDE).await;
    fs::remove_file(claude_file(&h.dir("claude_code"), CLAUDE_ID)).unwrap();
    assert_eq!(h.plan(conv, &own(CLAUDE)).await, starts);
}

#[tokio::test]
async fn a_conversation_nothing_was_said_in_just_changes_its_agent() {
    let h = Harness::new().await;
    agent(&h, CLAUDE);
    agent(&h, AgentType::Gemini);
    let to = own(AgentType::Gemini);
    h.runtime.set(|state| state.items.clear());
    for session in [None, Some(CLAUDE_ID)] {
        let conv = h.conversation(CLAUDE, session).await;
        assert_eq!(h.plan(conv, &to).await, MovePlan::ResumeInGroup);
        let done = h.move_to(conv, &to, with_message("hello")).await.unwrap();
        assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
        assert_eq!(h.with(conv).await, ("gemini".to_owned(), None));
        let row = h.rows(conv).await.remove(0);
        assert_eq!(row.status, MoveStatus::Committed);
        assert_eq!((row.from_external_id, row.to_external_id), (None, None));
        assert_eq!(row.first_message, None);
    }
    // The next message opens it there, as any other does.
    assert!(!h.runtime.calls().iter().any(|call| matches!(
        call,
        FakeMoveCall::ResumeUnder { .. } | FakeMoveCall::SendHandoff { .. }
    )));
    assert_eq!(h.has(MESSAGE).await, None);
}

#[tokio::test]
async fn a_switch_writes_everything_down_at_once() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let conn = &h.db.conn;
    let to = own(AgentType::Gemini);
    let before = settings("plan", &[("model", "opus"), ("effort", "high")]);
    let mut row = h.conv(conv).await.into_active_model();
    row.selector_state = Set(Some(before.to_json()));
    row.model = Set(Some("opus".to_owned()));
    row.update(conn).await.unwrap();
    let spent = UsageFact {
        turn_key: "t1".to_owned(),
        occurred_at: Utc::now(),
        agent_type: None,
        model: Some("opus".to_owned()),
        input_tokens: 100,
        output_tokens: 20,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        duration_ms: 1,
    };
    token_usage_service::replace_conversation_facts(conn, conv, Utc::now(), &[spent])
        .await
        .unwrap();
    let now = Utc::now();
    let channel = chat_channel::ActiveModel {
        name: Set("Ops".to_owned()),
        channel_type: Set("telegram".to_owned()),
        enabled: Set(true),
        config_json: Set("{}".to_owned()),
        daily_report_enabled: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(conn)
    .await
    .unwrap();
    let chat = chat_channel_sender_context::ActiveModel {
        channel_id: Set(channel.id),
        sender_id: Set("someone".to_owned()),
        current_agent_type: Set(Some("claude_code".to_owned())),
        current_agent_instance: Set(Some("claude_code@work".to_owned())),
        current_conversation_id: Set(Some(conv)),
        auto_approve: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(conn)
    .await
    .unwrap();
    let picked = NextSource::new(to.clone(), Some("pro".to_owned()));
    h.pick(conv, Some(&picked)).await;

    let opts = MoveOpts {
        from_model: Some("opus".to_owned()),
        ..opened_with(with_message("go on"))
    };
    let done = h.move_to(conv, &to, opts.clone()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
    assert!(h.runtime.calls().iter().any(|call| matches!(
        call,
        FakeMoveCall::ResumeUnder { start, .. } if *start == opts.start
    )));

    let row = h.conv(conv).await;
    assert_eq!(h.with(conv).await, gemini("fresh-session"));
    assert_eq!((row.agent_instance, row.model), (None, None));
    assert_eq!(h.selection(conv).await, as_opened());
    let row = h.rows(conv).await.remove(0);
    assert_eq!(row.status, MoveStatus::Committed);
    assert_eq!(
        ConversationSelection::parse(row.from_selection.as_deref()),
        Some(before)
    );
    assert_eq!(row.from_end.as_deref(), Some(LEFT));
    assert_eq!(row.carried.as_deref(), Some("recent"));
    assert_eq!((row.first_message, row.first_message_id), (None, None));
    assert_eq!(h.has(MESSAGE).await, Some(true));

    let chat = chat_channel_sender_context::Entity::find_by_id(chat.id)
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chat.current_agent_type.as_deref(), Some("gemini"));
    assert_eq!(chat.current_agent_instance, None);
    let spent = token_usage_turn::Entity::find().one(conn).await.unwrap();
    assert_eq!(
        spent.unwrap().agent_type.as_deref(),
        Some("claude_code"),
        "it is still what Claude Code spent"
    );
    assert_eq!(h.next(conv).await, None);
    assert_eq!(h.kept_reason(conv).await, Some(PickReason::ByHand));
}

/// Only a model was picked, and the rest was found out as the agent was opened.
#[tokio::test]
async fn an_agent_keeps_what_it_was_opened_with_however_late_the_commit_is() {
    for by in [
        "the user",
        "the start of Codeg",
        "the next step",
        "the message after a command",
    ] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        let to = own(AgentType::Gemini);
        let picked = NextSource::new(to.clone(), Some("pro".to_owned()));
        h.pick(conv, Some(&picked)).await;
        let message = opened_with(with_message("go on"));
        match by {
            "the user" => {
                h.runtime
                    .set(|state| state.dispatch = DispatchOutcome::Unknown);
                h.move_to(conv, &to, message).await.unwrap_err();
                h.settle(conv, true).await.unwrap();
                assert_eq!(h.has(MESSAGE).await, Some(false), "nobody knows more now");
            }
            "the start of Codeg" => {
                h.runtime
                    .set(|state| state.dispatch = DispatchOutcome::Unknown);
                h.move_to(conv, &to, message).await.unwrap_err();
                sent_prompt_service::note_confirmed(&h.db.conn, MESSAGE)
                    .await
                    .unwrap();
                assert_eq!(h.starts_again().await, 1);
            }
            "the next step" => {
                h.commits_fail(true).await;
                assert!(h.move_to(conv, &to, message).await.unwrap().pending);
                h.commits_fail(false).await;
                assert_eq!(h.send(conv, "and?").await, HandoffSend::NoPendingMove);
            }
            _ => {
                let command = opened_with(with_message("/memory show"));
                assert!(h.move_to(conv, &to, command).await.unwrap().pending);
                h.send(conv, "go on").await;
            }
        }
        assert_eq!(h.with(conv).await, gemini("fresh-session"), "{by}");
        assert_eq!(h.selection(conv).await, as_opened(), "{by}");
        assert_eq!(h.next(conv).await, None, "{by}");
    }
}

/// What is picked meanwhile is for the message after it, and says nothing of the
/// agent that may have this one.
#[tokio::test]
async fn an_agent_keeps_its_settings_when_another_one_is_picked_meanwhile() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    let message = opened_with(with_message("go on"));
    h.move_to(conv, &own(AgentType::Gemini), message)
        .await
        .unwrap_err();
    let newer = NextSource::new(own(AgentType::Pi), None);
    h.pick(conv, Some(&newer)).await;
    assert_eq!(h.starts_again().await, 0, "nobody knows whether it has it");

    h.settle(conv, true).await.unwrap();
    assert_eq!(h.with(conv).await, gemini("fresh-session"));
    assert_eq!(h.selection(conv).await, as_opened());
    assert_eq!(h.next(conv).await, Some(newer));
}

#[tokio::test]
async fn a_switch_that_fails_leaves_the_pick_as_it_was() {
    let to = own(AgentType::Gemini);
    let failure = Failure::new(FailureClass::UsageLimit, "limit");
    for before in [None, Some(NextSource::new(to.clone(), Some("pro".to_owned())))] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        h.pick(conv, before.as_ref()).await;
        h.runtime.set(|state| state.resume_error = Some(failed()));
        let message = opened_with(with_message("go on"));
        h.move_to(conv, &to, message.clone()).await.unwrap_err();
        assert_eq!(h.next(conv).await, before, "it didn't open");
        h.runtime.set(|state| {
            state.resume_error = None;
            state.dispatch = DispatchOutcome::Rejected {
                failure: failure.clone(),
            };
        });
        h.move_to(conv, &to, message).await.unwrap_err();
        assert_eq!(h.next(conv).await, before, "it didn't take the message");
    }

    // One that waits is picked, until the user goes back.
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let opts = opened_with(by_hand());
    h.move_to(conv, &to, opts.clone()).await.unwrap();
    let waits = NextSource {
        start: opts.start,
        ..NextSource::new(to, Some("pro".to_owned()))
    };
    assert_eq!(h.next(conv).await, Some(waits));
    h.move_to(conv, &own(CLAUDE), by_hand()).await.unwrap();
    assert_eq!(h.next(conv).await, None);
}

// ---------------------------------------------------------------------------
// There and back
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_agent_that_had_it_is_told_exactly_what_happened_since() {
    let h = Harness::new().await;
    let conv = left(&h, CLAUDE).await;
    let (told, _) = h.sent();
    let by = [CLAUDE];
    let first = Told {
        by: &by,
        since: false,
        look_up: None,
    };
    assert_eq!(told, handoff(&went(), first, 16_000));
    for (on, another) in [(own(CLAUDE), false), (work(CLAUDE), true)] {
        let was = was_on_another(&h.db.conn, conv, CLAUDE_ID, &on).await;
        assert_eq!(was.unwrap(), another, "{on}");
    }

    let since = vec![
        user("s1:gemini:two:u1", "go on"),
        tool("s1:gemini:two:t1", "3 passed"),
        assistant("s1:gemini:two:a1", "Wrote the tests"),
    ];
    h.runtime.set(|state| {
        state.items.extend(since.clone());
        state.saved_end = Some(ItemId::new("s1:gemini:two:a1"));
    });
    let done = h
        .move_to(conv, &own(CLAUDE), with_message("and the docs"))
        .await
        .unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeWithHandoff, false));
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    assert_eq!(h.opened().last(), Some(&returned(CLAUDE_ID, "s2")));
    let (told, message) = h.sent();
    let by = [AgentType::Gemini];
    let then = Told {
        by: &by,
        since: true,
        look_up: None,
    };
    assert_eq!(told, handoff(&since, then, 16_000));
    assert_eq!(message, "and the docs");
    let row = h.rows(conv).await.remove(1);
    assert_eq!(row.method, "resume_with_handoff");
    assert_eq!(row.carried.as_deref(), Some("since_then"));
    assert_eq!(row.to_start.as_deref(), Some(LEFT));
    assert_eq!(row.from_end.as_deref(), Some("s1:gemini:two:a1"));
    assert_eq!(row.to_external_id.as_deref(), Some(CLAUDE_ID));
}

#[tokio::test]
async fn what_two_agents_did_since_is_told_in_one() {
    let h = Harness::new().await;
    let conv = left(&h, CLAUDE).await;
    agent(&h, AgentType::Pi);
    let one = user("s1:gemini:two:u1", "go on");
    let two = assistant("s2:pi:three:a1", "And the docs");
    h.runtime.set(|state| {
        state.items.push(one.clone());
        state.saved_end = Some(one.id.clone());
        state.new_session_id = "with-pi".to_owned();
    });
    h.move_to(conv, &own(AgentType::Pi), with_message("the docs"))
        .await
        .unwrap();
    assert!(h.sent().0.contains("other agents: Claude Code, Gemini CLI"));

    h.runtime.set(|state| {
        state.items.push(two.clone());
        state.saved_end = Some(two.id.clone());
    });
    let opts = MoveOpts {
        first_message_id: None,
        ..with_message("release it")
    };
    let done = h.move_to(conv, &own(CLAUDE), opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeWithHandoff, false));
    let by = [AgentType::Gemini, AgentType::Pi];
    let since = Told {
        by: &by,
        since: true,
        look_up: None,
    };
    assert_eq!(h.sent().0, handoff(&[one, two], since, 16_000));
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
}

/// The same rule as between two sources of one agent: in its folder any source goes
/// on with it.
#[tokio::test]
async fn an_earlier_session_is_gone_back_to_on_any_source_in_its_folder() {
    let to = work(CLAUDE);
    for (folder, method, session) in [
        ("claude_code", MoveMethod::ResumeWithHandoff, CLAUDE_ID),
        ("claude-work", MoveMethod::FreshWithHandoff, "fresh-session"),
    ] {
        let h = Harness::new().await;
        let conv = left(&h, CLAUDE).await;
        h.instance(&to, CLAUDE_CONFIG_DIR, &h.dir(folder));
        let done = h.move_to(conv, &to, with_message("and?")).await;
        assert_eq!(done.unwrap(), outcome(method, false), "{folder}");
        assert_eq!(h.with(conv).await, claude(session));
        assert_eq!(h.conv(conv).await.agent_instance, Some(to.to_string()));
    }
}

#[tokio::test]
async fn an_earlier_session_that_doesnt_open_gives_way_to_a_new_one_told_everything() {
    let method = MoveMethod::FreshWithHandoff;
    for kind in [CLAUDE, AgentType::Codex] {
        let h = Harness::new().await;
        let conv = left(&h, kind).await;
        h.runtime.set(|state| state.reopen_error = Some(failed()));
        let done = h.move_to(conv, &own(kind), with_message("and?")).await;
        assert_eq!(done.unwrap(), outcome(method, false), "{kind}");
        assert!(h.sent().0.contains("Assistant: General Kenobi"), "{kind}");
        let row = h.rows(conv).await.remove(1);
        assert_eq!((row.method.as_str(), row.to_start), ("fresh_with_handoff", None));
        assert_eq!(row.status, MoveStatus::Committed);
        assert_eq!(h.with(conv).await.1.as_deref(), Some("fresh-session"));
    }

    // What it can't be opened with isn't the session's fault.
    let h = Harness::new().await;
    let conv = left(&h, CLAUDE).await;
    h.runtime.set(|state| state.reopen_error = Some(unclear()));
    let done = h.move_to(conv, &own(CLAUDE), with_message("and?")).await;
    assert_eq!(done, Err(unclear()));
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert_eq!(h.with(conv).await, gemini("away"));
}

#[tokio::test]
async fn an_agent_that_doesnt_open_leaves_the_conversation_where_it_was() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.runtime.set(|state| state.resume_error = Some(failed()));
    let done = h
        .move_to(conv, &own(AgentType::Gemini), with_message("go on"))
        .await;
    assert_eq!(done, Err(failed()));
    let row = h.rows(conv).await.remove(0);
    assert_eq!(row.status, MoveStatus::RolledBack);
    assert_eq!((row.first_message, row.first_message_id), (None, None));
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    assert_eq!(h.has(MESSAGE).await, None);
    assert!(h.restored(conv));
    assert!(!h
        .runtime
        .calls()
        .iter()
        .any(|call| matches!(call, FakeMoveCall::SendHandoff { .. })));
}

#[tokio::test]
async fn what_ends_with_the_connection_is_asked_about_only_for_another_agent() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let tasks = vec!["remote control".to_owned()];
    h.runtime
        .set(|state| state.live.ends_with_connection = tasks.clone());
    let to = own(AgentType::Gemini);
    let asked = MoveError::Ineligible {
        reason: Ineligible::BackgroundWork {
            tasks: tasks.clone(),
        },
    };
    assert_eq!(h.move_to(conv, &to, with_message("go on")).await, Err(asked));
    assert!(h.rows(conv).await.is_empty());

    let agreed = MoveOpts {
        stop_background: true,
        ..with_message("go on")
    };
    let done = h.move_to(conv, &to, agreed).await.unwrap();
    assert_eq!(done.stopped_tasks, tasks);

    // Another account of the agent keeps the connection.
    let conv = h.conversation(CLAUDE, Some(CLAUDE_ID)).await;
    h.instance(&work(CLAUDE), CLAUDE_CONFIG_DIR, &h.dir("claude-work"));
    let done = h.move_to(conv, &work(CLAUDE), by_hand()).await.unwrap();
    assert_eq!(done.stopped_tasks, Vec::<String>::new());
}

/// The user picked something else, or nothing, while the switch was on its way.
#[tokio::test]
async fn a_newer_pick_is_not_written_over() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let to = own(AgentType::Gemini);
    let old = NextSource::new(to.clone(), Some("pro".to_owned()));
    h.runtime
        .set(|state| state.live.background_tasks = vec!["npm run dev".to_owned()]);
    let opts = MoveOpts {
        goes_by: Some(Some(old.clone())),
        stop_background: true,
        ..opened_with(with_message("go on"))
    };
    for newer in [None, Some(NextSource::new(own(AgentType::Pi), None))] {
        h.pick(conv, newer.as_ref()).await;
        let moved = h.move_to(conv, &to, opts.clone()).await;
        assert_eq!(moved, Err(MoveError::Stale));
        assert_eq!(h.next(conv).await, newer);
        assert!(h.rows(conv).await.is_empty());
        assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    }
    assert!(!h.runtime.calls().iter().any(|call| matches!(
        call,
        FakeMoveCall::StopBackground(_) | FakeMoveCall::Release(_)
    )));

    h.pick(conv, Some(&old)).await;
    let by_no_pick = MoveOpts {
        goes_by: Some(None),
        ..opts.clone()
    };
    assert_eq!(h.move_to(conv, &to, by_no_pick).await, Err(MoveError::Stale));
    assert_eq!(h.next(conv).await.as_ref(), Some(&old));

    h.move_to(conv, &to, opts).await.unwrap();
    assert_eq!(h.next(conv).await, None);
}

// ---------------------------------------------------------------------------
// The first message
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_message_that_certainly_didnt_arrive_takes_the_switch_back() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let to = own(AgentType::Gemini);
    let failure = Failure::new(FailureClass::UsageLimit, "limit");
    let rejected = DispatchOutcome::Rejected {
        failure: failure.clone(),
    };
    h.runtime.set(|state| state.dispatch = rejected.clone());
    assert_eq!(
        h.move_to(conv, &to, with_message("go on")).await,
        Err(MoveError::NotTaken {
            failure: Some(Box::new(failure)),
            sent: false,
        })
    );
    let row = h.rows(conv).await.remove(0);
    assert_eq!(row.status, MoveStatus::RolledBack);
    assert_eq!(row.failure_code.as_deref(), Some("handoff_not_accepted"));
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    assert_eq!(h.has(MESSAGE).await, None, "it may be sent again");
    assert!(h.restored(conv));

    // The same when the agent waited for the message.
    let waits = h.move_to(conv, &to, by_hand()).await.unwrap();
    assert_eq!(waits, outcome(MoveMethod::FreshWithHandoff, true));
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    let sent = h.send(conv, "go on").await;
    assert_eq!(sent, HandoffSend::NotCommitted { dispatch: rejected });
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
}

#[tokio::test]
async fn an_agent_that_waits_is_told_with_the_next_message() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let to = own(AgentType::Gemini);
    h.move_to(conv, &to, by_hand()).await.unwrap();
    assert_eq!(waiting_handoff(&h.db.conn, conv).await.unwrap(), Some(to.clone()));
    let sent = h.send(conv, "go on").await;
    assert_eq!(
        sent,
        HandoffSend::Committed(outcome(MoveMethod::FreshWithHandoff, false))
    );
    assert!(h.sent().0.contains("Assistant: General Kenobi"));
    assert_eq!(h.with(conv).await, gemini("fresh-session"));

    // Or as it is asked for again, with one.
    let conv = h.conversation(CLAUDE, Some(CLAUDE_ID)).await;
    h.runtime
        .set(|state| state.new_session_id = "second".to_owned());
    h.move_to(conv, &to, by_hand()).await.unwrap();
    let done = h.move_to(conv, &to, with_message("go on")).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
    assert_eq!(h.rows(conv).await.len(), 1);
    assert_eq!(h.with(conv).await, gemini("second"));
    assert_eq!(h.has(MESSAGE).await, Some(true));
}

#[tokio::test]
async fn going_back_before_the_next_message_costs_nothing() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.move_to(conv, &own(AgentType::Gemini), by_hand())
        .await
        .unwrap();
    let done = h.move_to(conv, &own(CLAUDE), by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    assert_eq!(h.rows(conv).await.len(), 1);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    assert!(h.restored(conv));
}

/// The agent it waits at is let go of once everything else is known to be agreed
/// to, and the one it is with has what was picked to go back.
#[tokio::test]
async fn going_back_is_looked_at_before_the_agent_that_waits_is_let_go_of() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let left = settings("bypassPermissions", &[("model", "opus"), ("effort", "high")]);
    conversation_service::set_selector_state(&h.db.conn, conv, &left)
        .await
        .unwrap();
    let home = own(CLAUDE);
    h.move_to(conv, &own(AgentType::Gemini), by_hand())
        .await
        .unwrap();
    let tasks = ["npm run dev", "remote control"].map(str::to_owned);
    h.runtime.set(|state| {
        state.live.background_tasks = vec![tasks[0].clone()];
        state.live.ends_with_connection = vec![tasks[1].clone()];
    });
    let back = NextSource {
        start: SwitchStart {
            mode: Some("default".to_owned()),
            options: [("effort".to_owned(), "low".to_owned())].into(),
            ..SwitchStart::default()
        },
        ..NextSource::new(home.clone(), Some("sonnet".to_owned()))
    };
    h.pick(conv, Some(&back)).await;
    let before = h.runtime.calls();
    let by = |next: &NextSource, stop_background| MoveOpts {
        goes_by: Some(Some(next.clone())),
        stop_background,
        ..by_hand()
    };

    let older = NextSource::new(home.clone(), None);
    let done = h.move_to(conv, &home, by(&older, true)).await;
    assert_eq!(done, Err(MoveError::Stale));
    let asked = MoveError::Ineligible {
        reason: Ineligible::BackgroundWork {
            tasks: tasks.to_vec(),
        },
    };
    assert_eq!(h.move_to(conv, &home, by(&back, false)).await, Err(asked));
    assert_eq!(h.runtime.calls(), before);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
    assert_eq!(h.next(conv).await.as_ref(), Some(&back));
    assert_eq!(h.selection(conv).await, Some(left));

    let done = h.move_to(conv, &home, by(&back, true)).await.unwrap();
    assert_eq!(done.stopped_tasks, tasks);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    let picked = settings("default", &[("model", "sonnet"), ("effort", "low")]);
    assert_eq!(h.selection(conv).await, Some(picked));
    assert_eq!(h.next(conv).await, None);
}

/// Nothing it was left in says otherwise beside that mode.
#[tokio::test]
async fn the_mode_picked_to_go_back_is_the_one_it_goes_on_in() {
    const AGENT: &str = "https://agentclientprotocol.com/protocol/session-modes#agent";
    const PLAN: &str = "https://agentclientprotocol.com/protocol/session-modes#plan";
    let copilot = AgentType::Copilot;
    for allows in [None, Some("auto")] {
        let h = Harness::new().await;
        let session = agent(&h, copilot);
        agent(&h, AgentType::Gemini);
        h.runtime.set(|state| {
            state.items = went();
            state.saved_end = Some(ItemId::new(LEFT));
        });
        let conv = h.conversation(copilot, Some(session)).await;
        let left = [("mode", AGENT), ("allow_all", "on"), ("model", "gpt")];
        conversation_service::set_selector_state(&h.db.conn, conv, &settings(AGENT, &left))
            .await
            .unwrap();
        h.move_to(conv, &own(AgentType::Gemini), by_hand())
            .await
            .unwrap();

        let back = NextSource {
            start: SwitchStart {
                mode: Some(PLAN.to_owned()),
                options: allows
                    .map(|value| ("allow_all".to_owned(), value.to_owned()))
                    .into_iter()
                    .collect(),
                ..SwitchStart::default()
            },
            ..NextSource::new(own(copilot), None)
        };
        h.pick(conv, Some(&back)).await;
        let opts = MoveOpts {
            goes_by: Some(Some(back)),
            ..by_hand()
        };
        h.move_to(conv, &own(copilot), opts).await.unwrap();
        let mut kept = vec![("model", "gpt")];
        kept.extend(allows.map(|value| ("allow_all", value)));
        assert_eq!(h.selection(conv).await, Some(settings(PLAN, &kept)));
    }
}

/// The next message takes it on to that one, which calls its models as it likes.
#[tokio::test]
async fn a_pick_of_another_source_of_its_agent_outlives_going_back() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.move_to(conv, &own(AgentType::Gemini), by_hand())
        .await
        .unwrap();
    let there = NextSource {
        start: SwitchStart {
            mode: Some("default".to_owned()),
            ..SwitchStart::default()
        },
        ..NextSource::new(work(CLAUDE), Some("theirs".to_owned()))
    };
    h.pick(conv, Some(&there)).await;
    let opts = MoveOpts {
        goes_by: Some(Some(there.clone())),
        ..by_hand()
    };
    h.move_to(conv, &own(CLAUDE), opts).await.unwrap();
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
    assert_eq!(h.selection(conv).await, Some(settings("default", &[])));
    assert_eq!(h.next(conv).await, Some(there));
}

#[tokio::test]
async fn while_nobody_knows_whether_the_message_arrived_nothing_goes_on() {
    for dispatch in [DispatchOutcome::Unknown, DispatchOutcome::Admitted] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        let conn = &h.db.conn;
        let to = own(AgentType::Gemini);
        h.runtime.set(|state| state.dispatch = dispatch.clone());
        let sent = true;
        // An extension saw it, and changed nothing.
        let message = with_message("go on");
        let message = MoveOpts {
            first_written: message.first_message.clone(),
            ..message
        };
        assert_eq!(
            h.move_to(conv, &to, message).await,
            Err(MoveError::NotTaken {
                failure: None,
                sent
            })
        );
        assert!(!h.restored(conv));
        assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
        assert_eq!(h.has(MESSAGE).await, Some(false));
        let row = h.rows(conv).await.remove(0);
        assert_eq!(row.status, MoveStatus::Pending);
        assert_eq!(row.first_message.as_deref(), Some("go on"));
        assert_eq!(row.first_written, None);

        let calls = h.runtime.calls();
        for target in [&to, &own(CLAUDE)] {
            let again = h.move_to(conv, target, with_message("go on")).await;
            assert_eq!(again, Err(unclear()));
        }
        let next = says("hello?");
        let next = commit_pending_handoff_on_send(conn, &h.runtime, conv, &next).await;
        assert_eq!(next, Err(unclear()));
        let over = start_over(conn, &h.runtime, conv, refused()).await;
        assert_eq!(over, Err(unclear()));
        drop_waiting_handoff(conn, &h.runtime, conv).await.unwrap();
        assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
        assert_eq!(h.runtime.calls(), calls);
    }

    // The agent had waited for it.
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.move_to(conv, &own(AgentType::Gemini), by_hand())
        .await
        .unwrap();
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    assert_eq!(
        h.send(conv, "go on").await,
        HandoffSend::Unsettled {
            dispatch: DispatchOutcome::Unknown
        }
    );
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
}

/// B waited with only a command, which hands on what is parked. Now C has the
/// message, or not.
#[tokio::test]
async fn what_is_parked_waits_too_whatever_was_let_go_of_before() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    agent(&h, AgentType::Pi);
    let command = with_message("/memory show");
    let waits = h.move_to(conv, &own(AgentType::Gemini), command).await;
    assert!(waits.unwrap().pending);
    let before = h.runtime.calls().len();

    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    let opts = MoveOpts {
        first_message_id: Some("message-2".to_owned()),
        ..with_message("go on")
    };
    let gone = h.move_to(conv, &own(AgentType::Pi), opts).await;
    assert!(matches!(gone, Err(MoveError::NotTaken { sent: true, .. })));
    let calls = h.runtime.calls().split_off(before);
    assert!(calls.contains(&FakeMoveCall::Release(conv)));
    assert!(!calls.contains(&FakeMoveCall::RestoreQueue(conv)), "{calls:?}");
    let rows = h.rows(conv).await.into_iter();
    let statuses: Vec<MoveStatus> = rows.map(|row| row.status).collect();
    assert_eq!(statuses, [MoveStatus::RolledBack, MoveStatus::Pending]);
    assert_eq!(h.next(conv).await.unwrap().instance, own(AgentType::Pi));
}

#[tokio::test]
async fn the_user_says_where_it_goes_on_when_nobody_knows() {
    for goes_on in [true, false] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        let to = own(AgentType::Gemini);
        assert_eq!(h.settle(conv, goes_on).await, Err(unclear()), "no switch");
        h.move_to(conv, &to, by_hand()).await.unwrap();
        assert_eq!(h.settle(conv, goes_on).await, Err(unclear()), "not sent");

        h.runtime
            .set(|state| state.dispatch = DispatchOutcome::Unknown);
        h.move_to(conv, &to, with_message("go on")).await.unwrap_err();
        let before = h.runtime.calls().len();
        h.settle(conv, goes_on).await.unwrap();
        let calls = h.runtime.calls().split_off(before);
        let restores = FakeMoveCall::RestoreQueue(conv);
        if goes_on {
            assert_eq!(calls, [restores]);
            assert_eq!(h.with(conv).await, gemini("fresh-session"));
            assert_eq!(h.last_move(conv).await.1, MoveStatus::Committed);
        } else {
            assert_eq!(calls, [FakeMoveCall::Release(conv), restores]);
            assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
            assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
            assert_eq!(h.has(MESSAGE).await, None);
        }
        assert_eq!(h.next(conv).await, None);
        assert_eq!(h.settle(conv, goes_on).await, Err(unclear()), "settled");
    }
}

/// The agent isn't let go of, or the row can't be written: nothing has happened,
/// and the user hears of it.
#[tokio::test]
async fn going_back_counts_only_once_it_is_done() {
    for sent in [true, false] {
        for keeps_running in [true, false] {
            let case = format!("sent: {sent}, keeps running: {keeps_running}");
            let h = Harness::new().await;
            let conv = claude_and_gemini(&h).await;
            let to = own(AgentType::Gemini);
            if sent {
                h.runtime
                    .set(|state| state.dispatch = DispatchOutcome::Unknown);
                h.move_to(conv, &to, with_message("go on")).await.unwrap_err();
            } else {
                h.move_to(conv, &to, by_hand()).await.unwrap();
            }
            let picked = h.next(conv).await;
            assert!(picked.is_some(), "{case}");
            let before = h.runtime.calls().len();
            if keeps_running {
                h.runtime.set(|state| state.release_error = Some(failed()));
            } else {
                h.rollbacks_fail(true).await;
            }
            let back = || async {
                if sent {
                    h.settle(conv, false).await
                } else {
                    h.move_to(conv, &own(CLAUDE), by_hand()).await.map(drop)
                }
            };

            let done = back().await;
            assert!(matches!(done, Err(MoveError::Failed { .. })), "{case}: {done:?}");
            let calls = h.runtime.calls().split_off(before);
            assert_eq!(calls, [FakeMoveCall::Release(conv)], "{case}");
            assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending, "{case}");
            assert_eq!(h.has(MESSAGE).await, sent.then_some(false), "{case}");
            assert_eq!(h.next(conv).await, picked, "{case}");

            if keeps_running {
                h.runtime.set(|state| state.release_error = None);
            } else {
                h.rollbacks_fail(false).await;
            }
            back().await.unwrap();
            assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack, "{case}");
            assert_eq!(h.has(MESSAGE).await, None, "{case}");
            assert_eq!(h.next(conv).await, None, "{case}");
            assert!(h.restored(conv), "{case}");
        }
    }
}

/// What is known isn't for the user to say, even when it can't be written down.
#[tokio::test]
async fn a_message_that_didnt_arrive_is_never_asked_about() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.runtime.set(|state| {
        state.dispatch = DispatchOutcome::Rejected {
            failure: Failure::new(FailureClass::UsageLimit, "limit"),
        };
    });
    h.rollbacks_fail(true).await;
    let done = h
        .move_to(conv, &own(AgentType::Gemini), with_message("go on"))
        .await;
    assert!(matches!(done, Err(MoveError::Failed { .. })), "{done:?}");
    assert!(!h.restored(conv), "the conversation isn't back yet");
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
    assert_eq!(h.has(MESSAGE).await, None);
    assert_eq!(h.settle(conv, true).await, Err(unclear()));

    h.rollbacks_fail(false).await;
    assert_eq!(h.starts_again().await, 1);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
}

#[tokio::test]
async fn a_message_is_told_from_any_other_by_its_id() {
    // Another conversation's.
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let conn = &h.db.conn;
    let to = own(AgentType::Gemini);
    let other = h.conversation(AgentType::Gemini, None).await;
    sent_prompt_service::note_sent(conn, MESSAGE, other).await.unwrap();
    sent_prompt_service::note_confirmed(conn, MESSAGE).await.unwrap();
    let done = h.move_to(conv, &to, with_message("go on")).await;
    assert_eq!(done, Err(unclear()));
    assert!(!h
        .runtime
        .calls()
        .iter()
        .any(|call| matches!(call, FakeMoveCall::SendHandoff { .. })));
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert!(h.restored(conv));
    let theirs = sent_prompt_service::get(conn, MESSAGE).await.unwrap().unwrap();
    assert_eq!(theirs.conversation_id, other);
    assert!(theirs.confirmed_at.is_some());

    // One the agent it leaves had already: that one arrived, not this one.
    let mine = "message-2";
    sent_prompt_service::note_sent(conn, mine, conv).await.unwrap();
    sent_prompt_service::note_confirmed(conn, mine).await.unwrap();
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    let again = MoveOpts {
        first_message_id: Some(mine.to_owned()),
        ..with_message("go on")
    };
    h.move_to(conv, &to, again).await.unwrap_err();
    let row = h.rows(conv).await.remove(1);
    let id = row.first_message_id.unwrap();
    assert_ne!(id, mine);
    assert_eq!(h.has(&id).await, Some(false));
    assert_eq!(h.starts_again().await, 0);

    // Whatever a row names, only its own conversation's message counts.
    let named = record::FirstMessage {
        text: "go on".to_owned(),
        id: MESSAGE.to_owned(),
        written: None,
    };
    record::set_first_message(conn, row.id, Some(&named)).await.unwrap();
    assert_eq!(h.starts_again().await, 0);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
}

#[tokio::test]
async fn a_commit_that_fails_once_is_made_the_next_time() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    let to = own(AgentType::Gemini);
    h.move_to(conv, &to, by_hand()).await.unwrap();
    let row = h.rows(conv).await.remove(0);
    h.commits_fail(true).await;
    // A commit takes its turn for the store: it gets it once, and then only when
    // nothing is in its way any more.
    let store = store_lock(&row_lock_key(&row.to_instance, row.to_store.as_deref()));
    let first = store.lock().await;
    let between = async {
        while h.has(MESSAGE).await != Some(true) {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(first);
        let _second = store.lock().await;
        assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
        h.commits_fail(false).await;
    };
    let (done, ()) = tokio::join!(h.move_to(conv, &to, with_message("go on")), between);
    assert_eq!(done, Ok(outcome(MoveMethod::FreshWithHandoff, false)));
    assert_eq!(h.with(conv).await, gemini("fresh-session"));
}

/// The agent works on it already: what couldn't be written down is made up for,
/// never taken back.
#[tokio::test]
async fn a_message_that_arrived_counts_whatever_fails_after_it() {
    for again in ["the next message", "Codeg starts again"] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        h.commits_fail(true).await;
        let done = h
            .move_to(conv, &own(AgentType::Gemini), with_message("go on"))
            .await;
        assert_eq!(done, Ok(outcome(MoveMethod::FreshWithHandoff, true)));
        assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
        assert_eq!(h.has(MESSAGE).await, Some(true));
        assert!(h.restored(conv), "what was parked goes on there");
        assert!(h.settle(conv, false).await.is_err(), "it isn't taken back");
        let sent = h.runtime.calls();

        h.commits_fail(false).await;
        if again == "the next message" {
            // It goes to the session the conversation is in now.
            assert_eq!(h.send(conv, "and?").await, HandoffSend::NoPendingMove);
        } else {
            assert_eq!(h.starts_again().await, 1);
        }
        assert_eq!(h.with(conv).await, gemini("fresh-session"), "{again}");
        assert_eq!(h.last_move(conv).await.1, MoveStatus::Committed);
        assert_eq!(h.runtime.calls(), sent, "nothing is sent twice");
    }
}

#[tokio::test]
async fn a_command_goes_alone_and_the_message_after_it_brings_the_conversation() {
    for (dispatch, has) in [
        (DispatchOutcome::Accepted, true),
        (DispatchOutcome::Handled, true),
        // It was written, and nobody heard of it since.
        (DispatchOutcome::Admitted, false),
    ] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        let to = own(AgentType::Gemini);
        h.runtime.set(|state| state.dispatch = dispatch);
        let done = h.move_to(conv, &to, with_message("/memory show")).await;
        assert_eq!(done, Ok(outcome(MoveMethod::FreshWithHandoff, true)));
        assert_eq!(h.sent(), (String::new(), "/memory show".to_owned()));
        assert_eq!(h.has(MESSAGE).await, Some(has));
        assert!(h.restored(conv));
        assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
        let row = h.rows(conv).await.remove(0);
        assert_eq!(row.status, MoveStatus::Pending);
        assert_eq!((row.first_message, row.first_message_id), (None, None));

        h.runtime.set(|state| {
            state.dispatch = DispatchOutcome::Accepted;
            // The session has that one itself.
            let command = user("s1:gemini:two:u1", "/memory show");
            state.items.push(command);
        });
        let sent = h.send(conv, "go on").await;
        assert!(matches!(sent, HandoffSend::Committed(done) if !done.pending));
        let (told, message) = h.sent();
        assert!(told.contains("Assistant: General Kenobi"));
        assert!(!told.contains("memory show"), "{told}");
        assert_eq!(message, "go on");
        assert_eq!(h.with(conv).await, gemini("fresh-session"));
    }

    // Nothing of the conversation went with it: whatever became of it, the
    // conversation stays.
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    let done = h
        .move_to(conv, &own(AgentType::Gemini), with_message("/memory show"))
        .await;
    let sent = true;
    assert_eq!(
        done,
        Err(MoveError::NotTaken {
            failure: None,
            sent
        })
    );
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert!(h.restored(conv));
}

/// The command may have run: whatever else fails, nobody is told it can be sent
/// again.
#[tokio::test]
async fn a_command_that_may_have_run_isnt_told_as_unsent_when_going_back_fails() {
    for keeps_running in [true, false] {
        let h = Harness::new().await;
        let conv = claude_and_gemini(&h).await;
        let to = own(AgentType::Gemini);
        h.move_to(conv, &to, by_hand()).await.unwrap();
        let before = h.runtime.calls().len();
        h.runtime
            .set(|state| state.dispatch = DispatchOutcome::Unknown);
        let what = if keeps_running {
            h.runtime.set(|state| state.release_error = Some(failed()));
            "it doesn't start"
        } else {
            h.rollbacks_fail(true).await;
            "disk full"
        };

        let done = h.move_to(conv, &to, with_message("/memory show")).await;
        let Err(MoveError::NotTaken {
            failure: Some(failure),
            sent: true,
        }) = &done
        else {
            panic!("{what}: {done:?}");
        };
        assert!(failure.message.contains(what), "{failure:?}");
        let calls = h.runtime.calls().split_off(before);
        assert!(calls.contains(&FakeMoveCall::Release(conv)), "{what}");
        assert!(!calls.contains(&FakeMoveCall::RestoreQueue(conv)), "{what}");
        assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending, "{what}");
        assert_eq!(h.has(MESSAGE).await, Some(false), "{what}");
    }
}

// ---------------------------------------------------------------------------
// Codeg stopped in the middle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_switch_cut_off_before_its_message_is_taken_back_at_the_start() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.move_to(conv, &own(AgentType::Gemini), by_hand())
        .await
        .unwrap();
    let before = h.conv(conv).await;
    // The message was on the row, and hadn't gone out.
    let mut row = h.rows(conv).await.remove(0).into_active_model();
    row.first_message = Set(Some("go on".to_owned()));
    let row = row.update(&h.db.conn).await.unwrap();

    // Another Codeg may be at it.
    assert_eq!(recover_agent_switches(&h.db.conn, None).await, 0);
    let since = Some(row.created_at);
    assert_eq!(recover_agent_switches(&h.db.conn, since).await, 0);
    // It isn't for the moves between sources, nor the other way round.
    assert_eq!(recover_pending_moves(&h.db.conn).await, 0);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);

    assert_eq!(h.starts_again().await, 1);
    let row = h.rows(conv).await.remove(0);
    assert_eq!(row.status, MoveStatus::RolledBack);
    assert_eq!(row.failure_code.as_deref(), Some("interrupted"));
    assert_eq!(h.conv(conv).await, before);

    let between = h.conversation(CLAUDE, None).await;
    let target = work(CLAUDE);
    let store = store_of(&target, CLAUDE_CONFIG_DIR, &h.dir("claude-work"));
    pending_row(&h, between, &own(CLAUDE), &target, &store).await;
    assert_eq!(h.starts_again().await, 0);
    assert_eq!(recover_pending_moves(&h.db.conn).await, 1);
}

#[tokio::test]
async fn a_message_that_is_known_to_have_arrived_commits_at_the_start() {
    let h = Harness::new().await;
    let conv = claude_and_gemini(&h).await;
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    h.move_to(conv, &own(AgentType::Gemini), with_message("go on"))
        .await
        .unwrap_err();
    let before = h.conv(conv).await;
    // Codeg's own transcript has the message, and proves nothing.
    h.runtime
        .set(|state| state.items.push(user("s1:gemini:two:u1", "go on")));
    assert_eq!(h.starts_again().await, 0);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);

    sent_prompt_service::note_confirmed(&h.db.conn, MESSAGE)
        .await
        .unwrap();
    assert_eq!(h.starts_again().await, 1);
    assert_eq!(h.with(conv).await, gemini("fresh-session"));
    assert_eq!(
        h.conv(conv).await.updated_at,
        before.updated_at,
        "it wasn't active just now"
    );
}

/// One record of a Claude session, written down `at`; `after`: the one before it.
fn said(
    session: &str,
    uuid: &str,
    after: Option<&str>,
    role: &str,
    text: &str,
    at: Option<DateTime<Utc>>,
) -> String {
    let mut record = serde_json::json!({
        "type": role, "uuid": uuid, "parentUuid": after,
        "sessionId": session, "cwd": "/w", "version": "2.1.0",
        "message": {"role": role, "content": [{"type": "text", "text": text}]}
    });
    if let Some(at) = at {
        record["timestamp"] = stamp(at).into();
    }
    format!("{record}\n")
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

#[tokio::test]
async fn the_agents_own_session_tells_whether_it_has_the_message() {
    let h = Harness::new().await;
    let session = agent(&h, AgentType::Codex);
    agent(&h, CLAUDE);
    let conv = h.conversation(AgentType::Codex, Some(session)).await;
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    let earlier = Some(Utc::now());
    h.move_to(conv, &own(CLAUDE), with_message("ship it"))
        .await
        .unwrap_err();
    let later = Some(Utc::now());
    let (told, _) = h.sent();
    let file = claude_file(&h.dir("claude_code"), "fresh-session");
    for (text, at, has) in [
        (told.clone(), later, false),
        (format!("{told}\n\nship it tomorrow"), later, false),
        (format!("{told}\n\nnow, ship it"), later, false),
        (format!("{told}\n\nship  it"), later, false),
        // Said in a terminal, after Codeg was gone.
        ("ship it".to_owned(), later, false),
        (format!("{told}\n\nship it"), earlier, false),
        (format!("{told}\n\nship it"), None, false),
        (format!("{told}\n\nship it"), later, true),
    ] {
        write(&file, &said("fresh-session", "u1", None, "user", &text, at));
        assert_eq!(h.starts_again().await, usize::from(has), "{at:?}: {text}");
        assert_eq!(h.has(MESSAGE).await, Some(has), "{at:?}: {text}");
    }
    assert_eq!(h.with(conv).await, claude("fresh-session"));
}

/// One that would be given the conversation by another account of it too.
#[tokio::test]
async fn codex_has_the_message_behind_the_handoff_too() {
    const THREAD: &str = "019a0000-0000-7000-8000-0000000000c2";
    let h = Harness::new().await;
    let session = agent(&h, CLAUDE);
    agent(&h, AgentType::Codex);
    let conv = h.conversation(CLAUDE, Some(session)).await;
    h.runtime.set(|state| {
        state.dispatch = DispatchOutcome::Unknown;
        state.new_session_id = THREAD.to_owned();
    });
    h.move_to(conv, &own(AgentType::Codex), with_message("ship it"))
        .await
        .unwrap_err();
    let (told, _) = h.sent();
    let file = rollout(&h.dir("codex"), "10-00-00", THREAD);
    for (text, has) in [
        ("ship it".to_owned(), false),
        (format!("{told}\n\nship it tomorrow"), false),
        (format!("{told}\n\nship it"), true),
    ] {
        let at = stamp(Utc::now());
        let event = |payload: serde_json::Value| {
            let record = serde_json::json!({
                "timestamp": &at, "type": "event_msg", "payload": payload
            });
            format!("{record}\n")
        };
        let records = [
            meta(serde_json::json!({"id": THREAD, "cwd": "/w"})),
            event(serde_json::json!({"type": "task_started", "turn_id": "t1"})),
            event(serde_json::json!({"type": "user_message", "message": text})),
        ];
        write(&file, &records.concat());
        assert_eq!(h.starts_again().await, usize::from(has), "{text}");
    }
    let codex = ("codex".to_owned(), Some(THREAD.to_owned()));
    assert_eq!(h.with(conv).await, codex);
}

#[tokio::test]
async fn in_an_earlier_session_only_what_came_after_it_was_left_counts() {
    let h = Harness::new().await;
    agent(&h, CLAUDE);
    agent(&h, AgentType::Gemini);
    let file = claude_file(&h.dir("claude_code"), CLAUDE_ID);
    // The same words behind an earlier handoff are the session's own.
    let earlier = handoff(&went(), Told::default(), 16_000);
    let line = |uuid: &str, after: Option<&str>, role: &str, text: &str| {
        said(CLAUDE_ID, uuid, after, role, text, Some(Utc::now()))
    };
    let lines = [
        line("u1", None, "user", &format!("{earlier}\n\nship it")),
        line("a1", Some("u1"), "assistant", "Shipped"),
    ];
    write(&file, &lines.concat());
    let store = store_of(&own(CLAUDE), CLAUDE_CONFIG_DIR, &h.dir("claude_code"));
    let conv = h.conversation(CLAUDE, Some(CLAUDE_ID)).await;
    h.runtime.set(|state| state.saved_end = last_item(&store));
    let there = MoveOpts {
        first_message_id: None,
        ..with_message("look at it")
    };
    h.move_to(conv, &own(AgentType::Gemini), there).await.unwrap();
    // The user went on in its terminal meanwhile, with what they say next.
    append(&file, &line("u2", Some("a1"), "user", "ship it"));

    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);
    h.move_to(conv, &own(CLAUDE), with_message("ship it"))
        .await
        .unwrap_err();
    assert_eq!(h.last_move(conv).await.0, "resume_with_handoff");
    assert_eq!(h.starts_again().await, 0);
    append(&file, &line("u3", Some("u2"), "user", "ship it"));
    assert_eq!(h.starts_again().await, 0);

    let text = format!("{}\n\nship it", h.sent().0);
    append(&file, &line("u4", Some("u3"), "user", &text));
    assert_eq!(h.starts_again().await, 1);
    assert_eq!(h.with(conv).await, claude(CLAUDE_ID));
}

/// It has to end where the conversation left it: not before, as one that was wound
/// back in a terminal does, nor after a handoff of Codeg's, which is there when a
/// move couldn't be written down. That one was told already what happened since.
#[tokio::test]
async fn only_a_session_that_is_as_it_was_left_is_gone_back_to() {
    let line = |uuid: &str, after: Option<&str>, role: &str, text: &str| {
        said(CLAUDE_ID, uuid, after, role, text, Some(Utc::now()))
    };
    let begins = [
        line("u1", None, "user", "fix it"),
        line("a1", Some("u1"), "assistant", "Fixed"),
    ];
    let end = [
        line("u2", Some("a1"), "user", "ship it"),
        line("a2", Some("u2"), "assistant", "Shipped"),
    ];
    let told = handoff(&went(), Told::default(), 16_000);
    let why = HandoffReason::OtherAgent;
    let (goes_back, new) = (
        MovePlan::ResumeWithHandoff { why },
        MovePlan::FreshWithHandoff { why },
    );
    for (since, plan) in [
        (None, &goes_back),
        (Some(line("u3", Some("a2"), "user", "and tag it")), &goes_back),
        // Wound back to before "ship it".
        (Some(line("u3", Some("a1"), "user", "wait")), &new),
        (Some(line("u3", Some("a2"), "user", &format!("{told}\n\ntag it"))), &new),
    ] {
        let h = Harness::new().await;
        agent(&h, CLAUDE);
        agent(&h, AgentType::Gemini);
        let file = claude_file(&h.dir("claude_code"), CLAUDE_ID);
        write(&file, &[begins.concat(), end.concat()].concat());
        let store = store_of(&own(CLAUDE), CLAUDE_CONFIG_DIR, &h.dir("claude_code"));
        let conv = h.conversation(CLAUDE, Some(CLAUDE_ID)).await;
        h.runtime.set(|state| {
            state.saved_end = last_item(&store);
            state.as_left = None;
        });
        h.move_to(conv, &own(AgentType::Gemini), with_message("look at it"))
            .await
            .unwrap();
        if let Some(since) = &since {
            append(&file, since);
        }
        assert_eq!(&h.plan(conv, &own(CLAUDE)).await, plan, "{since:?}");
    }
}

/// The last item of the Claude session in `store`.
fn last_item(store: &SegmentStore) -> Option<ItemId> {
    let events = ClaudeParser::for_env(&store.to_agent_env())
        .read_events(CLAUDE_ID, "s0")
        .unwrap();
    events.into_iter().rev().find_map(|event| match event {
        AgentEvent::ItemUpsert { item } => Some(item.id),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Forks
// ---------------------------------------------------------------------------

/// What of a conversation's rows a fork may change: the session each went to,
/// where in it the segment begins.
async fn chain(h: &Harness, id: i32) -> Vec<(i32, Option<String>, Option<String>)> {
    let rows = h.rows(id).await.into_iter();
    rows.map(|row| (row.seq, row.to_external_id, row.to_start))
        .collect()
}

#[tokio::test]
async fn a_fork_has_the_earlier_segments_and_its_own_session() {
    let some = |text: &str| Some(text.to_owned());
    let h = Harness::new().await;
    let conv = left(&h, CLAUDE).await;
    h.move_to(conv, &own(CLAUDE), with_message("and?"))
        .await
        .unwrap();
    let before = chain(&h, conv).await;
    let goes = |session: &str, start: &str| {
        vec![(1, some("away"), None), (2, some(session), some(start))]
    };
    assert_eq!(before, goes(CLAUDE_ID, LEFT));
    let there = |item: &str| (item == LEFT).then(|| "s2:claude:forked:a1".to_owned());

    // The copy goes on in the new session, or the conversation itself does.
    for original_goes_on in [false, true] {
        let copy = h.conversation(CLAUDE, None).await;
        let forked = ForkedSession {
            conversation_id: if original_goes_on { conv } else { copy },
            session_id: "forked",
            item: &there,
        };
        // Nothing there is what the segment begins after: nothing is copied.
        let lost = ForkedSession {
            item: &|_| None,
            ..forked
        };
        let txn = h.db.conn.begin().await.unwrap();
        let refused = copy_moves_for_fork(&txn, conv, copy, &lost).await;
        assert!(matches!(refused, Err(DbError::Conflict(_))), "{refused:?}");
        txn.commit().await.unwrap();
        assert!(chain(&h, copy).await.is_empty());
        assert_eq!(chain(&h, conv).await, before);

        let txn = h.db.conn.begin().await.unwrap();
        copy_moves_for_fork(&txn, conv, copy, &forked).await.unwrap();
        txn.commit().await.unwrap();
        let new = goes("forked", "s2:claude:forked:a1");
        let (of_copy, of_original) = if original_goes_on {
            (&before, &new)
        } else {
            (&new, &before)
        };
        assert_eq!(&chain(&h, copy).await, of_copy);
        assert_eq!(&chain(&h, conv).await, of_original);
        let (rows, copies) = (h.rows(conv).await, h.rows(copy).await);
        for (row, copied) in rows.iter().zip(&copies) {
            assert_eq!(row.from_instance, copied.from_instance);
            assert_eq!(row.from_end, copied.from_end);
            assert_eq!(row.committed_at, copied.committed_at);
        }
    }

    // One that never went anywhere has nothing to give.
    let plain = h.conversation(CLAUDE, None).await;
    let copy = h.conversation(CLAUDE, None).await;
    let forked = ForkedSession {
        conversation_id: copy,
        session_id: "forked",
        item: &there,
    };
    copy_moves_for_fork(&h.db.conn, plain, copy, &forked)
        .await
        .unwrap();
    assert!(chain(&h, copy).await.is_empty());
}
