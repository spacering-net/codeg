//! Keeping the whole conversation where the other source has another folder.

use super::*;

/// By hand, all of it.
fn all_of_it() -> MoveOpts {
    MoveOpts {
        keep_all: true,
        ..by_hand()
    }
}

fn home() -> AgentInstanceId {
    AgentInstanceId::default_for(AgentType::ClaudeCode)
}

fn there() -> AgentInstanceId {
    work(AgentType::ClaudeCode)
}

fn copied(owner: Option<&str>) -> ResumePlan {
    ResumePlan::Copied {
        session_id: CLAUDE_ID.to_owned(),
        store: None,
        ancestors: Vec::new(),
        owner: owner.map(str::to_owned),
    }
}

/// What a move that was to take all of it along came to, when it didn't.
fn only_the_latest(pending: bool) -> MoveOutcome {
    MoveOutcome {
        not_whole: true,
        ..outcome(MoveMethod::FreshWithHandoff, pending)
    }
}

async fn offer(h: &Harness, id: i32, target: &AgentInstanceId) -> MoveOffer {
    move_offer(&h.db.conn, &h.runtime, id, target).await.unwrap()
}

fn session(config: &Path) -> String {
    fs::read_to_string(claude_file(config, CLAUDE_ID)).unwrap()
}

#[tokio::test]
async fn it_is_offered_and_done_only_when_it_is_asked_for() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let why = HandoffReason::OtherFolder;
    let plan = MovePlan::FreshWithHandoff { why };
    let offered = offer(&h, conv, &there()).await;
    assert_eq!((offered.plan, offered.can_keep_all), (plan, true));
    assert!(!claude_file(&b, CLAUDE_ID).exists(), "a menu copies nothing");

    let opts = MoveOpts {
        owner: Some("window".to_owned()),
        ..all_of_it()
    };
    let done = h.move_to(conv, &there(), opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeCopied, false));
    // It is opened there whoever has it open: only then is it known to open.
    assert_eq!(h.opened(), [copied(Some("window"))]);
    assert_eq!(session(&b), session(&a));
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(there().to_string()));
    assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
    let row = h.rows(conv).await.remove(0);
    assert_eq!(row.method, "resume_copied");
    assert_eq!(row.carried.as_deref(), Some("native"));
    assert_eq!(row.to_external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!((row.from_end, row.to_start), (None, None), "no new segment");
}

#[tokio::test]
async fn without_it_nothing_changes() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let done = h.move_to(conv, &there(), by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
    assert!(!claude_file(&b, CLAUDE_ID).exists());
}

/// Where a session went whole before it goes whole again, by the rules too.
#[tokio::test]
async fn it_comes_back_the_way_it_went_without_being_asked() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    h.move_to(conv, &there(), all_of_it()).await.unwrap();
    append(&claude_file(&b, CLAUDE_ID), &claude_line(CLAUDE_ID, "on b"));

    let offered = offer(&h, conv, &home()).await;
    let whole = (MovePlan::CopyThenResume, false);
    assert_eq!((offered.plan, offered.can_keep_all), whole, "there is nothing to ask");
    let back = MoveOpts::new(MoveReason::WentBack);
    let done = h.move_to(conv, &home(), back).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeCopied, false));
    assert_eq!(session(&a), session(&b));

    // To a third one nobody said so.
    let third = AgentInstanceId::new(AgentType::ClaudeCode, "third").unwrap();
    let c = h.dir("claude-c");
    h.instance(&third, CLAUDE_CONFIG_DIR, &c);
    let offered = offer(&h, conv, &third).await;
    assert!(offered.can_keep_all);
    let done = h.move_to(conv, &third, by_the_rules(Some("go on"))).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
}

/// It went on in a terminal where it was: that isn't written over.
#[tokio::test]
async fn what_went_on_there_stays_and_the_latest_goes_along() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    h.move_to(conv, &there(), all_of_it()).await.unwrap();
    append(&claude_file(&a, CLAUDE_ID), &claude_line(CLAUDE_ID, "in a terminal"));
    append(&claude_file(&b, CLAUDE_ID), &claude_line(CLAUDE_ID, "on b, at some length"));
    let in_a = session(&a);

    let done = h.move_to(conv, &home(), by_the_rules(Some("go on"))).await.unwrap();
    assert_eq!(done, only_the_latest(false));
    assert_eq!(session(&a), in_a);
    let (handoff, message) = h.sent();
    assert!(handoff.contains("Assistant: General Kenobi"));
    assert_eq!(message, "go on");
    let row = h.rows(conv).await.pop().unwrap();
    assert_eq!(row.method, "fresh_with_handoff");
    assert_eq!(row.carried.as_deref(), Some("recent"));
}

/// Nothing is lost by a copy that doesn't open, or that the agent takes for
/// something else.
#[tokio::test]
async fn a_copy_that_does_not_open_gives_way_to_a_new_session() {
    for instead in [None, Some("another".to_owned())] {
        let h = Harness::new().await;
        let (conv, a, b) = h.claude().await;
        h.runtime.set(|state| match &instead {
            Some(_) => state.opens_instead = instead.clone(),
            None => state.reopen_error = Some(doesnt_open()),
        });
        let done = h.move_to(conv, &there(), all_of_it()).await.unwrap();
        assert_eq!(done, only_the_latest(true));
        assert_eq!(h.opened(), [copied(None), new_session("s1")]);
        let releases = h.runtime.calls();
        let releases = releases.iter().filter(|call| **call == FakeMoveCall::Release(conv));
        let expected = if instead.is_some() { 2 } else { 1 };
        assert_eq!(releases.count(), expected, "what was opened is let go of");
        // It hurts nobody, and the next copy finds it.
        assert_eq!(session(&b), session(&a));
        assert_eq!(h.conv(conv).await.agent_instance, None, "until the next message");
    }
}

#[tokio::test]
async fn one_that_waits_with_the_latest_only_gives_way_to_all_of_it() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    h.move_to(conv, &there(), by_hand()).await.unwrap();
    let offered = offer(&h, conv, &there()).await;
    assert!(offered.can_keep_all, "while nothing was said there");

    let done = h.move_to(conv, &there(), all_of_it()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeCopied, false));
    assert_eq!(session(&b), session(&a));
    let rows = h.rows(conv).await;
    assert_eq!(rows[0].status, MoveStatus::RolledBack);
    assert_eq!(rows[0].failure_code.as_deref(), Some("superseded"));
    assert_eq!(rows[1].status, MoveStatus::Committed);
}

/// Whichever source it is on: what counts is the folder.
#[tokio::test]
async fn a_session_another_conversation_has_in_that_folder_is_not_touched() {
    for (deleted, on_b) in [(false, true), (true, true), (false, false)] {
        let h = Harness::new().await;
        let (conv, a, b) = h.claude().await;
        let beside = AgentInstanceId::new(AgentType::ClaudeCode, "beside").unwrap();
        let c = h.dir("claude-c");
        h.instance(&beside, CLAUDE_CONFIG_DIR, if on_b { &b } else { &c });
        let other = h.conversation(AgentType::ClaudeCode, None).await;
        h.put_on(other, &beside).await;
        let mut row = h.conv(other).await.into_active_model();
        row.external_id = Set(Some(CLAUDE_ID.to_owned()));
        row.deleted_at = Set(deleted.then(chrono::Utc::now));
        row.update(&h.db.conn).await.unwrap();

        let offered = offer(&h, conv, &there()).await;
        assert_eq!(offered.can_keep_all, !on_b);
        let done = h.move_to(conv, &there(), all_of_it()).await.unwrap();
        if on_b {
            assert_eq!(done, only_the_latest(true));
            assert!(!claude_file(&b, CLAUDE_ID).exists());
        } else {
            assert_eq!(done, outcome(MoveMethod::ResumeCopied, false));
            assert_eq!(session(&b), session(&a));
        }
    }
}

/// Whoever wrote it, and compacted or not: the target says itself what it can't read.
#[tokio::test]
async fn a_codex_thread_is_copied_wherever_codex_opens_it() {
    for (session, provider, copies) in [
        ("openai", "openai", true),
        ("openai", "codeg-0a1b2c3d4e", true),
        ("codeg-5f6a7b8c9d", "codeg-0a1b2c3d4e", true),
        ("codeg-5f6a7b8c9d", "openai", true),
        ("relay", "openai", false),
    ] {
        let h = Harness::new().await;
        let (conv, a) = h.codex_shared(None).await;
        let b = h.dir("codex-b");
        let target = work(AgentType::Codex);
        let there = on_provider(view(&target, CODEX_HOME, &b), Some(provider));
        h.runtime.set(|state| {
            state.views.insert(target.clone(), there);
        });
        let thread = rollout(&a, "09-00-00", ROOT);
        write(&thread, &meta(serde_json::json!({"id": ROOT, "model_provider": session})));
        append(&thread, "{\"type\":\"compacted\",\"payload\":{\"message\":\"\"}}\n");
        let offered = offer(&h, conv, &target).await;
        assert_eq!(offered.can_keep_all, copies, "{session} to {provider}");
        let done = h.move_to(conv, &target, all_of_it()).await.unwrap();
        if !copies {
            assert_eq!(done, only_the_latest(true));
            continue;
        }
        assert_eq!(done, outcome(MoveMethod::ResumeCopied, false));
        let there = rollout(&b, "09-00-00", ROOT);
        assert_eq!(fs::read(&there).unwrap(), fs::read(&thread).unwrap());
        let opened = ResumePlan::Copied {
            session_id: ROOT.to_owned(),
            store: Some(there),
            ancestors: Vec::new(),
            owner: None,
        };
        assert_eq!(h.opened(), [opened]);
    }
}

/// What it was copied from is still there, with all that was said until then.
#[tokio::test]
async fn where_a_copy_was_refused_each_keeps_its_own() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let ends = |id: &str| {
        h.runtime.set(|state| state.saved_end = Some(ItemId::new(id)));
    };
    ends("a1");
    h.move_to(conv, &there(), all_of_it()).await.unwrap();
    h.runtime.set(|state| {
        state.items.push(assistant("on-b", "Said on b"));
        state.new_session_id = "short".to_owned();
    });
    ends("on-b");
    let over = start_over(&h.db.conn, &h.runtime, conv, refused()).await;
    assert!(over.unwrap().is_some());
    assert!(matches!(h.send(conv, "go on").await, HandoffSend::Committed(_)));
    write(&claude_file(&b, "short"), &claude_line("short", "go on"));

    let before = session(&a);
    for (n, (to, id, why)) in [
        (home(), CLAUDE_ID, HandoffReason::OtherFolder),
        (there(), "short", HandoffReason::Refused),
        (home(), CLAUDE_ID, HandoffReason::OtherFolder),
    ]
    .into_iter()
    .enumerate()
    {
        let last = format!("s{}:claude:it:a1", n + 2);
        let answer = assistant(&last, &format!("answer {n}"));
        h.runtime.set(|state| state.items.push(answer));
        ends(&last);
        let offered = offer(&h, conv, &to).await;
        let back = MovePlan::ResumeWithHandoff { why };
        assert_eq!((offered.plan, offered.can_keep_all), (back, false), "{n}");
        h.move_to(conv, &to, by_the_rules(Some("go on"))).await.unwrap();
        assert_eq!(h.conv(conv).await.external_id.as_deref(), Some(id), "{n}");
        let (told, _) = h.sent();
        assert!(told.contains(&format!("answer {n}")), "{told}");
        assert_eq!(told.contains("Said on b"), n == 0, "{told}");
    }
    assert_eq!(session(&a), before, "nothing is copied over it");
}

#[tokio::test]
async fn an_agent_whose_sessions_codeg_cannot_copy_is_told_the_latest() {
    let h = Harness::new().await;
    let kind = AgentType::Gemini;
    let (a, b) = (h.dir("gemini-a"), h.dir("gemini-b"));
    h.instance(&AgentInstanceId::default_for(kind), home_var(kind), &a);
    h.instance(&work(kind), home_var(kind), &b);
    let conv = h.conversation(kind, Some("gemini-session")).await;
    assert!(!offer(&h, conv, &work(kind)).await.can_keep_all);
    let done = h.move_to(conv, &work(kind), all_of_it()).await.unwrap();
    assert_eq!(done, only_the_latest(true));
}

/// A crash in the middle of it: the row is rolled back and what was being written
/// is gone. A copy that is in place stays.
#[tokio::test]
async fn a_copy_a_crash_interrupted_is_cleared_with_its_move() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let store = store_of(&there(), CLAUDE_CONFIG_DIR, &b);
    let id = pending_row(&h, conv, &home(), &there(), &store).await.id;
    let mut row = h.rows(conv).await.remove(0).into_active_model();
    row.method = Set("resume_copied".to_owned());
    row.update(&h.db.conn).await.unwrap();
    let placed = b.join(format!("tasks/{CLAUDE_ID}/1.json"));
    let cut_off = b.join(format!("projects/{BUCKET}/{CLAUDE_ID}.jsonl.{id}.codeg-tmp"));
    write(&placed, "{}");
    write(&cut_off, "half of it");

    assert_eq!(recover_pending_moves(&h.db.conn).await, 1);
    assert!(!cut_off.exists());
    assert!(placed.exists());
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert_eq!(h.conv(conv).await.agent_instance, None);
}

/// The second time as well: whether the first got as far as opening it nobody knows.
#[tokio::test]
async fn a_codex_fork_is_opened_after_what_it_goes_on_from() {
    let h = Harness::new().await;
    let (conv, a) = h.codex_shared(Some("openai")).await;
    let b = h.dir("codex-b");
    let target = work(AgentType::Codex);
    h.instance(&target, CODEX_HOME, &b);
    h.runtime.set(|state| {
        let view = state.views.get_mut(&target).unwrap();
        view.provider = Some("openai".to_owned());
    });
    let fork = "019a0000-0000-7000-8000-0000000000d0";
    let header = serde_json::json!({
        "ordinal": 1,
        "type": "session_meta",
        "payload": {
            "id": fork,
            "model_provider": "openai",
            "forked_from_id": ROOT,
            "forked_from_ordinal_exclusive": 1
        }
    });
    let numbered = serde_json::json!({
        "ordinal": 0, "type": "session_meta", "payload": {"id": ROOT}
    });
    write(&rollout(&a, "09-00-00", ROOT), &format!("{numbered}\n"));
    write(&rollout(&a, "10-00-00", fork), &format!("{header}\n"));
    let mut row = h.conv(conv).await.into_active_model();
    row.external_id = Set(Some(fork.to_owned()));
    row.update(&h.db.conn).await.unwrap();

    // As a copy leaves it that was cut off before anything was opened.
    let parent = fs::read_to_string(rollout(&a, "09-00-00", ROOT)).unwrap();
    write(&rollout(&b, "09-00-00", ROOT), &parent);
    let done = h.move_to(conv, &target, all_of_it()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeCopied, false));
    let opened = ResumePlan::Copied {
        session_id: fork.to_owned(),
        store: Some(rollout(&b, "10-00-00", fork)),
        ancestors: vec![ROOT.to_owned()],
        owner: None,
    };
    assert_eq!(h.opened(), [opened]);
}

/// Copied away and back, it is one segment still, read from where it is.
#[tokio::test]
async fn a_conversation_that_was_copied_is_read_once() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    h.move_to(conv, &there(), all_of_it()).await.unwrap();
    append(&claude_file(&b, CLAUDE_ID), &claude_line(CLAUDE_ID, "on b"));
    h.move_to(conv, &home(), by_hand()).await.unwrap();
    let rows = h.rows(conv).await;
    let row = h.conv(conv).await;
    let segments = codeg_history::segments::segments_of(home(), row.external_id, &rows);
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(segments[0].inner_boundaries.len(), 2);
    let a = h.dir("claude-a");
    let store = store_of(&home(), CLAUDE_CONFIG_DIR, &a);
    assert_eq!(segments[0].store, Some(store));
}
