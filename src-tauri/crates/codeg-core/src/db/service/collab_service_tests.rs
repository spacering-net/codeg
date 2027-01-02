use super::*;
use crate::db::service::pending_question_service;
use crate::db::test_helpers::{fresh_disk_db, fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;

/// A conversation of the user's, and agents under it.
struct Tree {
    db: AppDatabase,
    folder: i32,
    root: i32,
}

/// [`super::tell`], by one that wasn't stopped meanwhile and has read all it got.
async fn tell(
    conn: &DatabaseConnection,
    from: i32,
    to: i32,
    text: &str,
) -> Result<MessageRow, DbError> {
    let epoch = session(conn, from).await?.map_or(0, |own| own.stop_epoch);
    let read = last_message(conn, to, from).await?.map(|last| last.id);
    match super::tell(conn, (from, epoch), to, text, 64, read).await? {
        Sent::Yes(sent) => Ok(*sent),
        refused => panic!("it was not sent: {refused:?}"),
    }
}

impl Tree {
    async fn of(db: AppDatabase) -> Self {
        let folder = seed_folder(&db, "/work/collab").await;
        let root = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        Self { db, folder, root }
    }

    async fn new() -> Self {
        Self::of(fresh_in_memory_db().await).await
    }

    fn conn(&self) -> &DatabaseConnection {
        &self.db.conn
    }

    async fn reserve(&self, parent: i32, name: &str, depth: i32, places: usize) -> Reserved {
        let new = NewAgent {
            parent_id: parent,
            task: "look into it",
            options: None,
            folder_id: self.folder,
            agent_type: AgentType::Codex,
            instance: None,
            title: Some(name.to_owned()),
            assistant: None,
            worktree: None,
            depth_limit: depth,
            parallel_limit: places,
            epoch: session(self.conn(), parent).await.unwrap().map_or(0, |row| row.stop_epoch),
        };
        reserve(self.conn(), new).await.unwrap()
    }

    /// An agent about to be started: its conversation and its run.
    async fn start(&self, parent: i32, name: &str) -> (i32, String) {
        match self.reserve(parent, name, 8, 64).await {
            Reserved::Yes {
                conversation,
                run_id,
                ..
            } => (conversation.id, run_id),
            refused => panic!("{name} was not started: {refused:?}"),
        }
    }

    /// One that works on its task.
    async fn at_work(&self, parent: i32, name: &str) -> (i32, String) {
        let (id, run_id) = self.start(parent, name).await;
        self.hand_over(id).await;
        (id, run_id)
    }

    /// One that is through with its task, its report still to be read.
    async fn done(&self, parent: i32, name: &str) -> i32 {
        let (id, run_id) = self.at_work(parent, name).await;
        self.finish(&run_id, "done").await;
        id
    }

    async fn finish(&self, run_id: &str, reply: &str) -> Vec<i32> {
        let end = RunEnd::Completed(reply.to_owned());
        finish_run(self.conn(), run_id, end).await.unwrap().expect("it was open")
    }

    async fn epoch(&self, id: i32) -> i32 {
        session(self.conn(), id).await.unwrap().unwrap().stop_epoch
    }

    /// Everything that waits for `to`, on its way as the next turn.
    async fn claim(&self, to: i32) -> Claimed {
        let waiting = inbox(self.conn(), to).await.unwrap();
        let epoch = self.epoch(to).await;
        let claimed = claim(self.conn(), &waiting, Channel::Turn, epoch).await.unwrap();
        claimed.expect("it may go")
    }

    async fn hand_over(&self, to: i32) -> Claimed {
        let claimed = self.claim(to).await;
        assert!(confirm(self.conn(), &claimed.delivery_id).await.unwrap());
        claimed
    }

    async fn run_of(&self, id: i32) -> RunRow {
        last_run_of(self.conn(), id).await.unwrap().expect("a run")
    }

    async fn is_there(&self, id: i32) -> bool {
        let row = conversation::Entity::find_by_id(id).one(self.conn()).await.unwrap();
        row.is_some_and(|row| row.deleted_at.is_none())
    }

    /// The bodies of what waits for `to`.
    async fn waiting(&self, to: i32) -> Vec<(MessageKind, String)> {
        let rows = inbox(self.conn(), to).await.unwrap();
        rows.into_iter().map(|row| (row.kind, row.body)).collect()
    }

    /// Whom the run of `id` waits for, and whether for word of them.
    async fn waits(&self, id: i32) -> (Vec<i32>, bool) {
        let waits = waits_of(self.conn(), id).await.unwrap();
        (waits.agents.into_iter().collect(), waits.mail)
    }

    async fn state_of(&self, message: i32) -> (MessageState, Option<Dropped>) {
        let row = super::message(self.conn(), message).await.unwrap().unwrap();
        (row.state, row.dropped)
    }
}

// ---------------------------------------------------------------------------
// Starting
// ---------------------------------------------------------------------------

#[test]
fn a_worktree_is_called_by_a_name_nothing_else_has() {
    let long = "ab-".repeat(30);
    for (name, branch) in [
        ("fix-login", "agent/fix-login-7"),
        ("Fix the Login!", "agent/fix-the-login-7"),
        ("../..\\aux.", "agent/aux-7"),
        ("修复登录", "agent/7"),
        (long.as_str(), "agent/ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-a-7"),
    ] {
        assert_eq!(branch_of(name, 7), branch, "{name}");
    }
}

/// Agents may be called the same: their conversations tell them apart.
#[tokio::test]
async fn two_of_one_title_are_two_agents() {
    let tree = Tree::new().await;
    let (a, _) = tree.start(tree.root, "Review").await;
    let (b, _) = tree.start(tree.root, "Review").await;
    assert_ne!(a, b);
    for id in [a, b] {
        assert_eq!(title_of(tree.conn(), id).await.unwrap().as_deref(), Some("Review"));
    }
}

#[tokio::test]
async fn the_last_place_is_taken_once_and_one_that_waits_for_its_agents_takes_none() {
    let dir = tempfile::tempdir().unwrap();
    let tree = Tree::of(fresh_disk_db(dir.path()).await).await;
    let (first, run_id) = tree.at_work(tree.root, "first").await;
    let both = tokio::join!(
        tree.reserve(tree.root, "a", 1, 2),
        tree.reserve(tree.root, "b", 1, 2),
    );
    let refused = match both {
        (Reserved::Yes { .. }, Reserved::TooMany(running))
        | (Reserved::TooMany(running), Reserved::Yes { .. }) => running,
        other => panic!("not one of two: {other:?}"),
    };
    assert_eq!(refused.len(), 2);
    assert!(refused.contains(&first));

    let waits = RunState::WaitingForAgents;
    assert!(move_run(tree.conn(), &run_id, &[RunState::Running], waits, None).await.unwrap());
    assert!(matches!(tree.reserve(tree.root, "c", 1, 2).await, Reserved::Yes { .. }));
}

#[tokio::test]
async fn a_message_to_one_that_has_finished_takes_a_place_and_to_one_at_work_none() {
    let tree = Tree::new().await;
    let (busy, run_id) = tree.at_work(tree.root, "busy").await;
    let first = tree.done(tree.root, "first").await;
    let second = tree.done(tree.root, "second").await;
    let tell = |to: i32, places: usize| {
        super::tell(tree.conn(), (tree.root, 0), to, "go on", places, None)
    };

    let refused = tell(first, 1).await.unwrap();
    assert!(matches!(refused, Sent::TooMany(running) if running == [busy]));
    assert!(inbox(tree.conn(), first).await.unwrap().is_empty());
    assert!(matches!(tell(busy, 1).await.unwrap(), Sent::Yes(_)));

    // Its place is taken as the message is written, before it runs; another
    // message to it takes no second one.
    assert!(matches!(tell(first, 2).await.unwrap(), Sent::Yes(_)));
    assert!(matches!(tell(first, 2).await.unwrap(), Sent::Yes(_)));
    assert!(matches!(tell(second, 2).await.unwrap(), Sent::TooMany(_)));
    assert!(matches!(tree.reserve(tree.root, "new", 1, 2).await, Reserved::TooMany(_)));
    tree.hand_over(first).await;
    assert!(matches!(tell(first, 2).await.unwrap(), Sent::Yes(_)));
    assert!(matches!(tell(second, 2).await.unwrap(), Sent::TooMany(_)));

    // One that waits for its own agents isn't through yet.
    tree.hand_over(busy).await;
    let waits = RunState::WaitingForAgents;
    assert!(move_run(tree.conn(), &run_id, &[RunState::Running], waits, None).await.unwrap());
    assert!(matches!(tell(second, 2).await.unwrap(), Sent::Yes(_)));
    assert!(matches!(tell(busy, 2).await.unwrap(), Sent::Yes(_)));
    // Nor is there a limit for the user's own conversation.
    let up = super::tell(tree.conn(), (first, 0), tree.root, "a question", 1, None).await.unwrap();
    assert!(matches!(up, Sent::Yes(_)));
}

#[tokio::test]
async fn agents_at_the_depth_limit_start_none_and_a_deleted_parent_has_none() {
    let tree = Tree::new().await;
    let (child, _) = tree.at_work(tree.root, "child").await;
    assert!(matches!(tree.reserve(child, "below", 1, 8).await, Reserved::TooDeep));
    let Reserved::Yes { conversation, root_id, .. } = tree.reserve(child, "below", 2, 8).await
    else {
        panic!("one deeper is allowed now");
    };
    assert_eq!(root_id, tree.root);
    assert_eq!(session(tree.conn(), conversation.id).await.unwrap().unwrap().depth, 2);

    conversation_service::soft_delete(tree.conn(), child).await.unwrap();
    assert!(matches!(tree.reserve(child, "late", 8, 8).await, Reserved::ParentGone));
}

#[tokio::test]
async fn a_start_that_failed_frees_its_place_and_says_why() {
    let tree = Tree::new().await;
    let (sibling, _) = tree.at_work(tree.root, "sibling").await;
    let (id, run_id) = tree.start(tree.root, "ui").await;
    tell(tree.conn(), sibling, id, "hello").await.unwrap();
    assert!(fail_start(tree.conn(), id, "it is not installed.").await.unwrap());
    assert!(!fail_start(tree.conn(), id, "again").await.unwrap());

    assert!(!tree.is_there(id).await);
    assert_eq!(run(tree.conn(), &run_id).await.unwrap().unwrap().state, RunState::Failed);
    assert!(tree.waiting(id).await.is_empty());
    let told = tree.waiting(tree.root).await;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].0, MessageKind::Notice);
    assert!(told[0].1.starts_with("It could not be started: it is not installed."));
    assert_eq!(inbox(tree.conn(), tree.root).await.unwrap()[0].about_id, Some(id));
    assert!(tree.waiting(sibling).await[0].1.contains("was not delivered"));
}

// ---------------------------------------------------------------------------
// Deliveries
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_message_is_claimed_once_whichever_way_it_goes() {
    let tree = Tree::new().await;
    let id = tree.done(tree.root, "ui").await;
    tell(tree.conn(), tree.root, id, "go on").await.unwrap();
    let waiting = inbox(tree.conn(), id).await.unwrap();
    let epoch = tree.epoch(id).await;
    let first = claim(tree.conn(), &waiting, Channel::Steer, epoch).await.unwrap().unwrap();
    for channel in [Channel::Pull, Channel::Turn] {
        assert!(claim(tree.conn(), &waiting, channel, epoch).await.unwrap().is_none());
    }
    assert_eq!(outgoing(tree.conn(), id).await.unwrap().len(), 1);

    // Given back it may go again, and the first claim is worth nothing.
    unclaim(tree.conn(), &first).await.unwrap();
    let second = tree.claim(id).await;
    assert_ne!(first.delivery_id, second.delivery_id);
    assert!(!confirm(tree.conn(), &first.delivery_id).await.unwrap());
    unclaim(tree.conn(), &first).await.unwrap();
    assert_eq!(outgoing(tree.conn(), id).await.unwrap().len(), 1);
    assert!(confirm(tree.conn(), &second.delivery_id).await.unwrap());

    // The agent has it: nothing takes that back.
    unclaim(tree.conn(), &second).await.unwrap();
    assert!(lose(tree.conn(), &second.delivery_id, false).await.unwrap().is_empty());
    assert!(inbox(tree.conn(), id).await.unwrap().is_empty());
    assert_eq!(tree.run_of(id).await.state, RunState::Running);
}

#[tokio::test]
async fn what_was_decided_before_a_stop_is_void() {
    let tree = Tree::new().await;
    let (id, _) = tree.at_work(tree.root, "ui").await;
    let epoch = tree.epoch(id).await;
    stop(tree.conn(), id, StoppedBy::User, false, &HashSet::new()).await.unwrap();

    let sent = tell(tree.conn(), tree.root, id, "go on").await.unwrap();
    let old = claim(tree.conn(), std::slice::from_ref(&sent), Channel::Turn, epoch).await;
    assert!(old.unwrap().is_none());

    // The user stopped the root: what is for it stays, till they go on.
    assert!(pause_root(tree.conn(), tree.root).await.unwrap());
    let report = inbox(tree.conn(), tree.root).await.unwrap();
    let epoch = tree.epoch(tree.root).await;
    assert!(claim(tree.conn(), &report, Channel::Turn, epoch).await.unwrap().is_none());
    assert!(!resume(tree.conn(), tree.root, Some(epoch - 1)).await.unwrap(), "stopped since");
    assert!(resume(tree.conn(), tree.root, Some(epoch)).await.unwrap());
    assert!(claim(tree.conn(), &report, Channel::Turn, epoch).await.unwrap().is_some());

    conversation_service::soft_delete(tree.conn(), id).await.unwrap();
    let epoch = tree.epoch(id).await;
    assert!(claim(tree.conn(), &[sent], Channel::Turn, epoch).await.unwrap().is_none());
}

/// Whoever set the agent going: the others hear from it what it tells them.
#[tokio::test]
async fn a_run_reports_to_the_one_that_started_the_agent_and_to_nobody_else() {
    let tree = Tree::new().await;
    let a = tree.done(tree.root, "a").await;
    let (b, _) = tree.at_work(tree.root, "b").await;

    // Two at once are one run.
    tell(tree.conn(), b, a, "look at mine").await.unwrap();
    tell(tree.conn(), tree.root, a, "fix it").await.unwrap();
    let begun = tree.hand_over(a).await;
    let run = tree.run_of(a).await;
    assert_eq!(begun.run_id.as_deref(), Some(run.id.as_str()));
    assert_eq!(run.request, "fix it");
    assert_eq!(tree.finish(&run.id, "both done").await, [tree.root]);
    assert!(tree.waiting(b).await.is_empty());

    // The root works on nothing of anyone's.
    assert_eq!(tree.hand_over(tree.root).await.run_id, None);
}

#[tokio::test]
async fn a_report_goes_on_with_the_run_that_waited_for_it() {
    let tree = Tree::new().await;
    let (id, run_id) = tree.at_work(tree.root, "lead").await;
    let (below, below_run) = tree.at_work(id, "below").await;
    assert_eq!(tree.waits(id).await, (vec![below], false));
    let waits = RunState::WaitingForAgents;
    let from = [RunState::Running];
    assert!(move_run(tree.conn(), &run_id, &from, waits, Some("I wait")).await.unwrap());
    // Done, and its report not read: still something to wait for.
    assert_eq!(tree.finish(&below_run, "here").await, [id]);
    assert_eq!(tree.waits(id).await, (vec![], true));

    let begun = tree.hand_over(id).await;
    assert_eq!(begun.run_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(tree.run_of(id).await.state, RunState::Running);
    for id in [id, below] {
        assert_eq!(tree.waits(id).await, (vec![], false));
    }
}

#[tokio::test]
async fn a_claim_given_back_leaves_the_run_as_it_was() {
    let tree = Tree::new().await;
    let (id, run_id) = tree.start(tree.root, "ui").await;
    let claimed = tree.claim(id).await;
    assert_eq!(tree.run_of(id).await.state, RunState::Running);
    unclaim(tree.conn(), &claimed).await.unwrap();
    assert_eq!(tree.run_of(id).await.state, RunState::Starting);

    // One it opened is gone with it.
    tree.hand_over(id).await;
    tree.finish(&run_id, "done").await;
    tell(tree.conn(), tree.root, id, "more").await.unwrap();
    let claimed = tree.claim(id).await;
    assert_ne!(tree.run_of(id).await.id, run_id);
    unclaim(tree.conn(), &claimed).await.unwrap();
    assert_eq!(tree.run_of(id).await.id, run_id);
    assert_eq!(inbox(tree.conn(), id).await.unwrap()[0].run_id, None);
}

#[tokio::test]
async fn work_nobody_knows_arrived_is_not_sent_again_and_its_sender_hears_so() {
    let tree = Tree::new().await;
    let id = tree.done(tree.root, "ui").await;
    tree.hand_over(tree.root).await;
    let sent = tell(tree.conn(), tree.root, id, "go on").await.unwrap();
    let claimed = tree.claim(id).await;
    let told = lose(tree.conn(), &claimed.delivery_id, false).await.unwrap();
    assert_eq!(told, [tree.root]);
    let unknown = (MessageState::Dropped, Some(Dropped::Unknown));
    assert_eq!(tree.state_of(sent.id).await, unknown);
    assert!(tree.waiting(tree.root).await[0].1.contains("not known whether it got"));

    // The run it began says it already.
    let sent = tell(tree.conn(), tree.root, id, "go on").await.unwrap();
    let claimed = tree.claim(id).await;
    assert!(lose(tree.conn(), &claimed.delivery_id, true).await.unwrap().is_empty());
    assert_eq!(tree.state_of(sent.id).await, unknown);
}

#[tokio::test]
async fn a_report_nobody_knows_arrived_goes_out_once_more_and_no_more_than_that() {
    let tree = Tree::new().await;
    tree.done(tree.root, "ui").await;
    let claimed = tree.claim(tree.root).await;
    assert_eq!(lose(tree.conn(), &claimed.delivery_id, false).await.unwrap(), [tree.root]);
    let again = inbox(tree.conn(), tree.root).await.unwrap();
    assert!(again[0].again);
    let claimed = tree.claim(tree.root).await;
    assert!(lose(tree.conn(), &claimed.delivery_id, false).await.unwrap().is_empty());
    assert!(inbox(tree.conn(), tree.root).await.unwrap().is_empty());
    assert_eq!(tree.state_of(again[0].id).await.1, Some(Dropped::Unknown));
}

/// By the ids a history shows, the messages between agents in it are told from
/// what the user wrote, or what only looks like one of them.
#[tokio::test]
async fn a_delivery_is_known_by_each_id_it_went_out_with_and_no_made_up_one_is() {
    let tree = Tree::new().await;
    tree.done(tree.root, "ui").await;
    let lost = tree.claim(tree.root).await.delivery_id;
    lose(tree.conn(), &lost, false).await.unwrap();
    let forged = new_delivery_id();
    let ids = [lost.clone(), forged.clone()];
    let known = known_deliveries(tree.conn(), &ids).await.unwrap();
    assert_eq!(known, HashSet::from([lost.clone()]), "waiting to go out again");

    let again = tree.hand_over(tree.root).await.delivery_id;
    let ids = [lost.clone(), forged, again.clone()];
    let known = known_deliveries(tree.conn(), &ids).await.unwrap();
    assert_eq!(known, HashSet::from([lost, again]));
}

#[tokio::test]
async fn only_the_refused_messages_are_let_go() {
    let tree = Tree::new().await;
    let id = tree.done(tree.root, "ui").await;
    let other = tree.done(tree.root, "other").await;
    let refused = tell(tree.conn(), tree.root, id, "one").await.unwrap();
    let stays = tell(tree.conn(), other, id, "two").await.unwrap();
    let told = undeliverable(tree.conn(), id, Some(&[refused.id]), "not allowed.").await;
    assert_eq!(told.unwrap(), [tree.root]);
    assert_eq!(tree.state_of(stays.id).await.0, MessageState::Pending);
    assert_eq!(undeliverable(tree.conn(), id, None, "gone.").await.unwrap(), [other]);
    assert!(tree.waiting(id).await.is_empty());
}

// ---------------------------------------------------------------------------
// The end of a run
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_run_ends_once_and_reports_once() {
    let tree = Tree::new().await;
    let (_, run_id) = tree.at_work(tree.root, "ui").await;
    assert_eq!(tree.finish(&run_id, "the answer").await, [tree.root]);
    let late = RunEnd::Failed {
        error: "late".to_owned(),
        reply: None,
    };
    assert!(finish_run(tree.conn(), &run_id, late).await.unwrap().is_none());
    assert_eq!(
        tree.waiting(tree.root).await,
        [(MessageKind::Report, "the answer".to_owned())]
    );
    let row = run(tree.conn(), &run_id).await.unwrap().unwrap();
    assert_eq!((row.state, row.error), (RunState::Completed, None));
}

#[tokio::test]
async fn a_failed_run_reports_why_and_what_was_said() {
    let tree = Tree::new().await;
    let (id, run_id) = tree.at_work(tree.root, "ui").await;
    let to = RunState::WaitingForAgents;
    move_run(tree.conn(), &run_id, &[RunState::Running], to, Some("so far")).await.unwrap();
    let end = RunEnd::Failed {
        error: "It was cut off.".to_owned(),
        reply: None,
    };
    let only = [RunState::Running];
    assert!(finish_run_from(tree.conn(), &run_id, &only, end.clone()).await.unwrap().is_none());
    finish_run(tree.conn(), &run_id, end).await.unwrap().unwrap();
    assert_eq!(tree.run_of(id).await.state, RunState::Failed);
    let body = &tree.waiting(tree.root).await[0].1;
    assert_eq!(body, "It was cut off.\n\nIts last words:\nso far");
}

#[tokio::test]
async fn nobody_hears_of_the_work_of_an_agent_whose_parent_is_gone() {
    let tree = Tree::new().await;
    let (_, run_id) = tree.at_work(tree.root, "ui").await;
    conversation_service::soft_delete(tree.conn(), tree.root).await.unwrap();
    assert!(tree.finish(&run_id, "looked").await.is_empty());
}

#[tokio::test]
async fn what_is_too_long_is_cut_at_a_whole_character_and_says_so() {
    let long = "é".repeat(BODY_CAP);
    let cut = capped(&long, BODY_CAP);
    assert!(cut.len() <= BODY_CAP && cut.len() > BODY_CAP - 100);
    assert!(cut.ends_with("too long to pass on whole]"));
    assert_eq!(capped("short", BODY_CAP), "short");

    let tree = Tree::new().await;
    let (id, run_id) = tree.at_work(tree.root, "ui").await;
    tree.finish(&run_id, &long).await;
    assert_eq!(tree.waiting(tree.root).await[0].1, cut);
    let sent = tell(tree.conn(), tree.root, id, &long).await.unwrap();
    assert_eq!(sent.body, cut);
}

#[tokio::test]
async fn what_nobody_approved_is_kept_with_the_run_and_it_is_told_to_go_on_once() {
    let tree = Tree::new().await;
    let (id, run_id) = tree.at_work(tree.root, "ui").await;
    for what in ["Run `ls`", "Edit a.txt"] {
        note_denied(tree.conn(), id, what).await.unwrap();
    }
    assert_eq!(denied_of(&tree.run_of(id).await), ["Run `ls`", "Edit a.txt"]);
    let run = tree.run_of(id).await;
    assert!(nudge(tree.conn(), &run, "Go on.").await.unwrap());
    let run = tree.run_of(id).await;
    assert_eq!(run.state, RunState::WaitingForAgents);
    move_run(tree.conn(), &run_id, &[run.state], RunState::Running, None).await.unwrap();
    assert!(!nudge(tree.conn(), &run, "Go on.").await.unwrap());
    note_denied(tree.conn(), tree.root, "of no run").await.unwrap();
}

// ---------------------------------------------------------------------------
// Stopping
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_agent_the_user_stops_takes_those_below_along_and_the_others_hear_of_it() {
    let tree = Tree::new().await;
    let (lead, lead_run) = tree.at_work(tree.root, "lead").await;
    let (below, below_run) = tree.at_work(lead, "below").await;
    let peer = tree.done(tree.root, "peer").await;
    tree.hand_over(tree.root).await;
    tell(tree.conn(), peer, lead, "a question").await.unwrap();

    let stopped = stop(tree.conn(), lead, StoppedBy::User, false, &HashSet::new()).await.unwrap();
    assert_eq!(stopped.conversations[0], lead);
    assert!(stopped.conversations.contains(&below));
    assert!(stopped.never_started.is_empty());
    for run_id in [&lead_run, &below_run] {
        let row = run(tree.conn(), run_id).await.unwrap().unwrap();
        assert_eq!((row.state, StoppedBy::of(&row)), (RunState::Stopped, Some(StoppedBy::User)));
    }
    assert_eq!(
        tree.waiting(tree.root).await,
        [(MessageKind::Notice, "The user stopped it.".to_owned())]
    );
    assert_eq!(
        tree.waiting(peer).await[0].1,
        "The user stopped it. Your message was not delivered."
    );
    assert!(tree.waiting(lead).await.is_empty());
    let paused = |row: Option<SessionRow>| row.unwrap().paused_at.is_some();
    assert!(paused(session(tree.conn(), lead).await.unwrap()));
    assert!(!paused(session(tree.conn(), below).await.unwrap()));

    // A message has it go on.
    tell(tree.conn(), tree.root, lead, "go on").await.unwrap();
    assert!(!paused(session(tree.conn(), lead).await.unwrap()));
    tree.claim(lead).await;
}

#[tokio::test]
async fn an_agent_its_parent_stops_is_free_to_go_on_and_the_parent_is_not_told() {
    let tree = Tree::new().await;
    let (id, _) = tree.at_work(tree.root, "ui").await;
    let peer = tree.done(tree.root, "peer").await;
    tree.hand_over(tree.root).await;
    tell(tree.conn(), tree.root, id, "one more").await.unwrap();
    tell(tree.conn(), peer, id, "a question").await.unwrap();
    stop(tree.conn(), id, StoppedBy::Parent, false, &HashSet::new()).await.unwrap();
    assert!(tree.waiting(tree.root).await.is_empty());
    let told = &tree.waiting(peer).await[0].1;
    assert!(told.starts_with("It was stopped by the session that started it."), "{told}");
    assert!(session(tree.conn(), id).await.unwrap().unwrap().paused_at.is_none());
}

#[tokio::test]
async fn a_stop_does_not_say_undelivered_of_what_is_on_its_way() {
    let tree = Tree::new().await;
    let id = tree.done(tree.root, "ui").await;
    tree.hand_over(tree.root).await;
    let sent = tell(tree.conn(), tree.root, id, "go on").await.unwrap();
    let claimed = tree.claim(id).await;
    stop(tree.conn(), id, StoppedBy::User, false, &HashSet::new()).await.unwrap();
    assert_eq!(
        tree.waiting(tree.root).await[0].1,
        "The user stopped it. It may have begun on your message."
    );
    // What comes of it now changes nothing, and it isn't sent again.
    assert!(!confirm(tree.conn(), &claimed.delivery_id).await.unwrap());
    unclaim(tree.conn(), &claimed).await.unwrap();
    let unknown = (MessageState::Dropped, Some(Dropped::Unknown));
    assert_eq!(tree.state_of(sent.id).await, unknown);
    assert_eq!(tree.run_of(id).await.state, RunState::Stopped);
}

#[tokio::test]
async fn one_stopped_before_it_had_its_task_is_gone_wherever_the_stop_began() {
    let tree = Tree::new().await;
    let (lead, _) = tree.at_work(tree.root, "lead").await;
    let (new, _) = tree.start(lead, "new").await;
    let stopped = stop(tree.conn(), lead, StoppedBy::Parent, false, &HashSet::new()).await.unwrap();
    assert_eq!(stopped.never_started, [new]);
    assert!(!tree.is_there(new).await);
    assert!(tree.is_there(lead).await);

    let (late, _) = tree.start(tree.root, "late").await;
    let stopped = stop(tree.conn(), late, StoppedBy::User, false, &HashSet::new()).await.unwrap();
    assert_eq!(stopped.never_started, [late]);
    assert!(tree.waiting(tree.root).await[0].1.ends_with("It had not begun, and is gone."));
}

#[tokio::test]
async fn the_users_own_turn_with_an_agent_stops_without_a_word_to_anyone() {
    let tree = Tree::new().await;
    let id = tree.done(tree.root, "ui").await;
    tree.hand_over(tree.root).await;
    let stopped = stop(tree.conn(), id, StoppedBy::User, false, &HashSet::new()).await.unwrap();
    assert!(stopped.told.is_empty());
    assert!(tree.waiting(tree.root).await.is_empty());
}

#[tokio::test]
async fn a_parent_hears_that_the_user_deleted_an_agent_at_work_and_not_one_that_was_through() {
    let tree = Tree::new().await;
    let done = tree.done(tree.root, "done").await;
    let (busy, _) = tree.at_work(tree.root, "busy").await;
    tree.hand_over(tree.root).await;
    for (id, told) in [(done, 0), (busy, 1)] {
        stop(tree.conn(), id, StoppedBy::User, true, &HashSet::new()).await.unwrap();
        conversation_service::soft_delete(tree.conn(), id).await.unwrap();
        assert_eq!(tree.waiting(tree.root).await.len(), told);
    }
    assert_eq!(tree.waiting(tree.root).await[0].1, "The user deleted it.");
}

/// What a stopped agent had asked for doesn't wake it again by going wrong.
#[tokio::test]
async fn one_that_was_stopped_is_not_told_what_became_of_its_messages() {
    let tree = Tree::new().await;
    let (a, _) = tree.at_work(tree.root, "a").await;
    let b = tree.done(tree.root, "b").await;
    let c = tree.done(tree.root, "c").await;
    for to in [b, c] {
        tell(tree.conn(), a, to, "look at mine").await.unwrap();
    }
    let claimed = tree.claim(c).await;
    stop(tree.conn(), a, StoppedBy::Parent, false, &HashSet::new()).await.unwrap();
    assert!(undeliverable(tree.conn(), b, None, "it was deleted.").await.unwrap().is_empty());
    assert!(lose(tree.conn(), &claimed.delivery_id, true).await.unwrap().is_empty());
    assert!(tree.waiting(a).await.is_empty());
}

#[tokio::test]
async fn a_root_deleted_and_restored_has_its_agents_stopped_and_no_old_message() {
    let tree = Tree::new().await;
    let (busy, _) = tree.at_work(tree.root, "busy").await;
    let done = tree.done(tree.root, "done").await;
    tell(tree.conn(), tree.root, done, "more").await.unwrap();
    pending_question_service::ask(tree.conn(), "q", tree.root, "[]".into(), None).await.unwrap();
    let stopped = stop(tree.conn(), tree.root, StoppedBy::Settled, true, &HashSet::new()).await.unwrap();
    assert!(stopped.told.is_empty());
    conversation_service::soft_delete(tree.conn(), tree.root).await.unwrap();
    let folder = tree.folder;
    let back = conversation_service::restore_soft_deleted(tree.conn(), tree.root, folder).await;
    assert!(back.unwrap());

    assert!(left(tree.conn(), tree.root).await.unwrap().is_empty());
    for id in [tree.root, busy, done] {
        assert!(tree.waiting(id).await.is_empty());
        assert!(tree.is_there(id).await);
    }
    assert_eq!(tree.run_of(busy).await.state, RunState::Stopped);
    // They are still there to go on with.
    tell(tree.conn(), tree.root, busy, "go on").await.unwrap();
    tree.claim(busy).await;
}

#[tokio::test]
async fn only_a_root_is_paused_and_only_the_user_has_it_go_on() {
    let tree = Tree::new().await;
    let (id, _) = tree.at_work(tree.root, "ui").await;
    assert!(!pause_root(tree.conn(), id).await.unwrap());
    assert!(pause_root(tree.conn(), tree.root).await.unwrap());
    tell(tree.conn(), id, tree.root, "I am stuck").await.unwrap();
    assert!(session(tree.conn(), tree.root).await.unwrap().unwrap().paused_at.is_some());
    // Its agents go on meanwhile, and what is for it isn't left to do.
    assert_eq!(tree.run_of(id).await.state, RunState::Running);
    let now = left(tree.conn(), tree.root).await.unwrap();
    assert_eq!((now.at_work.len(), now.mail.len()), (1, 0));

    // An answer is their word as well.
    pending_question_service::ask(tree.conn(), "q", tree.root, "[]".into(), None).await.unwrap();
    pending_question_service::detach(tree.conn(), "q").await.unwrap();
    let answered =
        pending_question_service::answer(tree.conn(), "q", "{}".into(), "Blue".into()).await;
    assert!(answered.unwrap().is_some());
    assert!(session(tree.conn(), tree.root).await.unwrap().unwrap().paused_at.is_none());
    assert_eq!(left(tree.conn(), tree.root).await.unwrap().mail.len(), 1);
}

// ---------------------------------------------------------------------------
// What is left, and whose it is
// ---------------------------------------------------------------------------

/// A message that sets one beside it going keeps the run it was sent in open:
/// its report comes once there is nothing more to hear.
#[tokio::test]
async fn a_run_waits_for_the_one_beside_it_that_it_set_going() {
    let tree = Tree::new().await;
    let (a, run_id) = tree.at_work(tree.root, "a").await;
    let b = tree.done(tree.root, "b").await;
    tell(tree.conn(), a, b, "look at mine").await.unwrap();
    assert_eq!(tree.waits(a).await, (vec![b], false), "the message hasn't got there yet");
    tree.hand_over(b).await;
    let asked = tree.run_of(b).await;
    assert_eq!(asked.asked_in.as_deref(), Some(run_id.as_str()));
    assert_eq!(tree.waits(a).await, (vec![b], false));
    assert_eq!(tree.waits(b).await, (vec![], false), "never each for the other");

    // Its answer is still to come in, though it is through by now.
    tell(tree.conn(), b, a, "it is fine").await.unwrap();
    assert_eq!(tree.finish(&asked.id, "told it").await, [tree.root]);
    assert_eq!(tree.waits(a).await, (vec![], true));
    tree.hand_over(a).await;
    assert_eq!(tree.run_of(a).await.id, run_id, "it goes on with the same run");
    assert_eq!(tree.waits(a).await, (vec![], false));
}

#[tokio::test]
async fn nobody_waits_for_one_that_was_at_work_anyway_nor_for_the_one_above() {
    let tree = Tree::new().await;
    let (a, _) = tree.at_work(tree.root, "a").await;
    let (b, _) = tree.at_work(tree.root, "b").await;
    tell(tree.conn(), a, b, "look at mine").await.unwrap();
    tell(tree.conn(), b, a, "look at mine").await.unwrap();
    for id in [a, b] {
        assert_eq!(tree.waits(id).await, (vec![], false));
    }

    let lead = tree.done(tree.root, "lead").await;
    let (below, _) = tree.at_work(lead, "below").await;
    tell(tree.conn(), below, lead, "Which one?").await.unwrap();
    assert_eq!(tree.waits(below).await, (vec![], false));
    tree.hand_over(lead).await;
    assert_eq!(tree.run_of(lead).await.asked_in, None);
    assert_eq!(tree.waits(below).await, (vec![], false));
    assert_eq!(tree.waits(lead).await, (vec![below], false));
}

/// What was asked in work it is through with is no part of what it does next.
#[tokio::test]
async fn a_run_waits_for_nothing_that_an_earlier_one_asked_for() {
    let tree = Tree::new().await;
    let (a, first) = tree.at_work(tree.root, "a").await;
    let (b, busy) = tree.at_work(tree.root, "b").await;
    tell(tree.conn(), a, b, "look at mine").await.unwrap();
    tree.finish(&first, "asked").await;
    tell(tree.conn(), tree.root, a, "something else").await.unwrap();
    tree.hand_over(a).await;
    tree.finish(&busy, "done").await;
    assert_eq!(tree.waits(a).await, (vec![], false));
    tree.hand_over(b).await;
    assert_eq!(tree.run_of(b).await.asked_in, None);
    assert_eq!(tree.waits(a).await, (vec![], false));
}

/// Its work is stopped first and its row goes a moment later: nothing begins in
/// between.
#[tokio::test]
async fn one_that_is_being_deleted_takes_nothing_on() {
    let tree = Tree::new().await;
    let (id, _) = tree.at_work(tree.root, "ui").await;
    stop(tree.conn(), id, StoppedBy::User, true, &HashSet::new()).await.unwrap();
    assert!(tree.is_there(id).await, "the row is still there");
    let sent = super::tell(tree.conn(), (tree.root, 0), id, "go on", 8, None).await.unwrap();
    assert!(matches!(sent, Sent::Gone));
    assert!(matches!(tree.reserve(id, "below", 8, 8).await, Reserved::ParentGone));
}

/// The one that asked would wait for an answer that never comes.
#[tokio::test]
async fn whoever_set_an_agent_going_hears_that_it_was_stopped() {
    let tree = Tree::new().await;
    let (a, _) = tree.at_work(tree.root, "a").await;
    let b = tree.done(tree.root, "b").await;
    tell(tree.conn(), a, b, "look at mine").await.unwrap();
    tree.hand_over(b).await;
    stop(tree.conn(), b, StoppedBy::User, false, &HashSet::new()).await.unwrap();
    assert_eq!(tree.waiting(a).await, [(MessageKind::Notice, "The user stopped it.".to_owned())]);
    assert_eq!(tree.waits(a).await, (vec![], true));
}

/// Another conversation of the user's, or an agent of one: a tree of its own.
#[tokio::test]
async fn a_message_to_another_tree_is_part_of_that_one() {
    let tree = Tree::new().await;
    let (ui, run_id) = tree.at_work(tree.root, "ui").await;
    let other = seed_conversation(&tree.db, tree.folder, AgentType::Codex).await;
    let sent = tell(tree.conn(), ui, other, "I changed the schema").await.unwrap();
    assert_eq!(sent.root_id, other);
    assert_eq!(tree.waits(ui).await, (vec![], false));
    tree.hand_over(other).await;

    // It answers, and the agent's work is still its parent's.
    tree.finish(&run_id, "done").await;
    let answer = tell(tree.conn(), other, ui, "seen").await.unwrap();
    assert_eq!(answer.root_id, tree.root);
    tree.hand_over(ui).await;
    let run = tree.run_of(ui).await;
    assert_eq!(run.asked_in, None);
    assert_eq!(tree.finish(&run.id, "fine").await, [tree.root]);

    // One the user stopped goes on for its own tree alone.
    stop(tree.conn(), ui, StoppedBy::User, false, &HashSet::new()).await.unwrap();
    let epoch = tree.epoch(other).await;
    let refused = super::tell(tree.conn(), (other, epoch), ui, "go on", 8, None).await.unwrap();
    assert!(matches!(refused, Sent::Paused));
    tell(tree.conn(), tree.root, ui, "go on").await.unwrap();

    // What became of it is told in the sender's own tree.
    tell(tree.conn(), ui, other, "one more").await.unwrap();
    assert_eq!(undeliverable(tree.conn(), other, None, "gone.").await.unwrap(), [ui]);
    let waiting = inbox(tree.conn(), ui).await.unwrap();
    let notice = waiting.iter().find(|row| row.kind == MessageKind::Notice).unwrap();
    assert_eq!((notice.root_id, notice.about_id), (tree.root, Some(other)));
}

#[tokio::test]
async fn a_tree_is_through_once_nothing_works_waits_or_asks() {
    let tree = Tree::new().await;
    let (id, run_id) = tree.at_work(tree.root, "ui").await;
    assert_eq!(left(tree.conn(), tree.root).await.unwrap().at_work, HashSet::from([id]));
    tree.finish(&run_id, "done").await;
    assert_eq!(left(tree.conn(), tree.root).await.unwrap().mail, HashSet::from([tree.root]));
    let claimed = tree.claim(tree.root).await;
    assert!(!left(tree.conn(), tree.root).await.unwrap().is_empty(), "on its way");
    confirm(tree.conn(), &claimed.delivery_id).await.unwrap();
    assert!(left(tree.conn(), tree.root).await.unwrap().is_empty());
    pending_question_service::ask(tree.conn(), "q", tree.root, "[]".into(), None).await.unwrap();
    assert_eq!(left(tree.conn(), tree.root).await.unwrap().asking, HashSet::from([tree.root]));
}

#[tokio::test]
async fn one_runtime_runs_a_tree_until_it_dies_or_nothing_is_left() {
    let tree = Tree::new().await;
    let claim = |me: &'static str, alive: &'static [&'static str]| {
        claim_tree(tree.conn(), tree.root, me, move |id| alive.contains(&id))
    };
    // Nobody ever needed a row for it.
    assert_eq!(claim("one", &[]).await.unwrap(), TreeClaim::Ours);
    assert_eq!(owner_of(tree.conn(), tree.root).await.unwrap(), None);

    let (_, run_id) = tree.at_work(tree.root, "ui").await;
    let first = TreeClaim::Taken { after_other: false };
    assert_eq!(claim("one", &[]).await.unwrap(), first);
    assert_eq!(claim("one", &["two"]).await.unwrap(), TreeClaim::Ours);
    assert_eq!(claim("two", &["one"]).await.unwrap(), TreeClaim::Theirs);
    // Dead: whoever comes has it, and what it left.
    let after = TreeClaim::Taken { after_other: true };
    assert_eq!(claim("two", &["two"]).await.unwrap(), after);
    assert_eq!(owner_of(tree.conn(), tree.root).await.unwrap().as_deref(), Some("two"));

    // Alive, and with nothing left in it: free to be taken.
    tree.finish(&run_id, "done").await;
    tree.hand_over(tree.root).await;
    assert_eq!(claim("one", &["one", "two"]).await.unwrap(), first);
}

#[tokio::test]
async fn a_backup_put_back_wakes_nobody() {
    let tree = Tree::new().await;
    let (busy, _) = tree.at_work(tree.root, "busy").await;
    let (new, _) = tree.start(tree.root, "new").await;
    tree.done(tree.root, "done").await;
    tree.claim(tree.root).await;
    pending_question_service::ask(tree.conn(), "q", tree.root, "[]".into(), None).await.unwrap();
    claim_tree(tree.conn(), tree.root, "one", |_| true).await.unwrap();

    settle_restored(tree.conn()).await.unwrap();
    assert!(left(tree.conn(), tree.root).await.unwrap().is_empty());
    assert!(open_messages_in(tree.conn(), tree.root).await.unwrap().is_empty());
    for id in [busy, new] {
        assert_eq!(tree.run_of(id).await.state, RunState::Failed);
    }
    assert_eq!(owner_of(tree.conn(), tree.root).await.unwrap(), None);
}

/// One delegated to before there were trees.
#[tokio::test]
async fn an_old_child_is_in_no_tree_and_has_the_depth_it_had() {
    let tree = Tree::new().await;
    let old = conversation_service::create_child(
        tree.conn(),
        tree.root,
        tree.folder,
        AgentType::Codex,
        None,
        None,
        None,
    )
    .await
    .unwrap()
    .id;
    assert!(session(tree.conn(), old).await.unwrap().is_none());
    assert_eq!(root_of(tree.conn(), old).await.unwrap(), old);
    // It counts as the depth it is at, so it starts none where that is all.
    assert!(matches!(tree.reserve(old, "below", 1, 8).await, Reserved::TooDeep));
    assert_eq!(ensure_root(tree.conn(), old).await.unwrap(), old);
    assert_eq!(session(tree.conn(), old).await.unwrap().unwrap().depth, 1);
}

#[tokio::test]
async fn what_is_kept_of_a_conversation_goes_with_its_row() {
    let tree = Tree::new().await;
    let id = tree.done(tree.root, "ui").await;
    pending_question_service::ask(tree.conn(), "q", id, "[]".into(), None).await.unwrap();
    conversation::Entity::delete_by_id(id).exec(tree.conn()).await.unwrap();
    assert!(session(tree.conn(), id).await.unwrap().is_none());
    assert!(last_run_of(tree.conn(), id).await.unwrap().is_none());
    assert!(pending_question_service::get(tree.conn(), "q").await.unwrap().is_none());
    let to_it = messages_in(tree.conn(), tree.root).await.unwrap();
    assert!(to_it.iter().all(|row| row.to_id == tree.root), "its report stays");
}

// What a review of the first version found.

#[tokio::test]
async fn an_agent_is_not_started_by_one_that_was_stopped_since_it_asked() {
    let tree = Tree::new().await;
    let (lead, _) = tree.at_work(tree.root, "lead").await;
    let asked = NewAgent {
        parent_id: lead,
        task: "look into it",
        options: None,
        folder_id: tree.folder,
        agent_type: AgentType::Codex,
        instance: None,
        title: None,
        assistant: None,
        worktree: None,
        depth_limit: 8,
        parallel_limit: 8,
        epoch: 0,
    };
    stop(tree.conn(), lead, StoppedBy::Parent, false, &HashSet::new()).await.unwrap();
    assert!(matches!(reserve(tree.conn(), asked).await.unwrap(), Reserved::Stopped));
}

#[tokio::test]
async fn one_stopped_before_its_task_was_written_is_gone() {
    let tree = Tree::new().await;
    let (id, _) = tree.start(tree.root, "ui").await;
    let own = session(tree.conn(), id).await.unwrap().unwrap();
    let waiting = inbox(tree.conn(), id).await.unwrap();
    claim(tree.conn(), &waiting, Channel::Turn, own.stop_epoch).await.unwrap().unwrap();
    let unwritten = HashSet::from([id]);
    let stopped = stop(tree.conn(), id, StoppedBy::Parent, false, &unwritten).await.unwrap();
    assert_eq!(stopped.never_started, [id]);
}

#[tokio::test]
async fn a_message_somebody_set_out_to_send_before_they_were_stopped_wakes_nobody() {
    let tree = Tree::new().await;
    let (a, _) = tree.at_work(tree.root, "a").await;
    let (b, _) = tree.at_work(tree.root, "b").await;
    let none = HashSet::new();
    stop(tree.conn(), a, StoppedBy::User, false, &none).await.unwrap();
    let sent = super::tell(tree.conn(), (a, 0), b, "look", 64, None).await.unwrap();
    assert!(matches!(sent, Sent::Stopped));
    assert!(inbox(tree.conn(), b).await.unwrap().is_empty());
}

/// It isn't among those the report of the run goes to.
#[tokio::test]
async fn an_agent_hears_that_its_message_to_the_one_above_may_be_lost() {
    let tree = Tree::new().await;
    let (lead, _) = tree.at_work(tree.root, "lead").await;
    let (below, _) = tree.at_work(lead, "below").await;
    tell(tree.conn(), below, lead, "Which one?").await.unwrap();
    let own = session(tree.conn(), lead).await.unwrap().unwrap();
    let waiting = inbox(tree.conn(), lead).await.unwrap();
    let claimed = claim(tree.conn(), &waiting, Channel::Turn, own.stop_epoch).await.unwrap();
    let woken = lose(tree.conn(), &claimed.unwrap().delivery_id, true).await.unwrap();
    assert_eq!(woken, [below]);
}

#[tokio::test]
async fn a_title_it_was_given_is_its_conversations_for_good() {
    let tree = Tree::new().await;
    let new = NewAgent {
        parent_id: tree.root,
        task: "You are a reviewer. Look at the page.",
        options: None,
        folder_id: tree.folder,
        agent_type: AgentType::Codex,
        instance: None,
        title: Some("Review the page".to_owned()),
        assistant: None,
        worktree: Some("page review"),
        depth_limit: 8,
        parallel_limit: 8,
        epoch: 0,
    };
    let Reserved::Yes { conversation, run_id, .. } = reserve(tree.conn(), new).await.unwrap() else {
        panic!("it starts");
    };
    let own = session(tree.conn(), conversation.id).await.unwrap().unwrap();
    // Its branch is fixed before anything of it is made.
    let branch = format!("agent/page-review-{}", conversation.id);
    assert_eq!(own.worktree_branch.as_deref(), Some(branch.as_str()));
    assert!(wants_worktree(&own));
    let found = "Codex's own title".to_owned();
    conversation_service::refresh_auto_title(tree.conn(), conversation.id, found).await.unwrap();
    let row = conversation_service::get_by_id(tree.conn(), conversation.id).await.unwrap();
    assert_eq!(row.title.as_deref(), Some("Review the page"));

    for steps in [3, 0, 2] {
        add_steps(tree.conn(), &run_id, steps).await.unwrap();
    }
    assert_eq!(run(tree.conn(), &run_id).await.unwrap().unwrap().steps, 5);
}
