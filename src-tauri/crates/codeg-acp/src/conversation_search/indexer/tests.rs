//! The conversations read into a real store, from fixture transcripts (temp
//! dirs, never a real home), and what is found again of them.

use codeg_protocol::agent::{AgentEvent, Item, ItemBody, ItemId, ItemStatus, TurnId, TurnOrigin};
use tokio::task::JoinHandle;

use super::*;
use crate::acp::types::AcpEvent;
use crate::acp::{EventBusMetrics, InternalEventBus};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::commands::history_transcript::conversation_transcript;
use crate::commands::history_transcript::tests::{conversation_in, plain_turns, write_session};
use crate::conversation_search::{find, locate};
use crate::db::service::conversation_search_service::{Filter, FoundMessage};
use crate::db::test_helpers::fresh_in_memory_db;
use crate::driver::shell::ConnectionShell;
use crate::models::agent::AgentType;
use crate::models::conversation_search::{
    ConversationFindMatch, ConversationPlace, ConversationSearchStatus, SearchRole,
};
use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};

const LONG: Duration = Duration::from_secs(3600);
const SHORT: Duration = Duration::from_millis(20);

/// A database, a Claude config dir and a data dir.
struct Fixture {
    db: AppDatabase,
    home: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self {
            db: fresh_in_memory_db().await,
            home: tempfile::tempdir().expect("tempdir"),
            data: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// A conversation of `turns` turns: `prompt <session>u<n>`, `answer <n>`.
    async fn conversation(&self, session: &str, turns: usize) -> i32 {
        self.say(session, turns);
        conversation_in(&self.db, self.home.path(), session).await
    }

    /// `session` has `turns` turns now.
    fn say(&self, session: &str, turns: usize) {
        write_session(self.home.path(), session, &plain_turns(session, turns));
    }

    async fn read(&self, conversation_id: i32) {
        read(&self.db, self.data.path(), conversation_id)
            .await
            .expect("read");
    }

    async fn due(&self) -> Vec<i32> {
        due(&self.db).await.expect("what is due")
    }

    /// The kept messages that have `said` in them, the first first.
    async fn kept(&self, said: &str) -> Vec<FoundMessage> {
        let mut found =
            store::candidates(&self.db.conn, &Filter::default(), &[said.to_owned()], 100)
                .await
                .expect("the kept messages");
        found.sort_by_key(|message| (message.conversation_id, message.at));
        found
    }

    /// As [`Self::kept`], once there is one.
    async fn once_kept(&self, said: &str) -> Vec<FoundMessage> {
        for _ in 0..500 {
            let found = self.kept(said).await;
            if !found.is_empty() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{said:?} was not read");
    }

    async fn locate(
        &self,
        manager: &ConnectionManager,
        conversation_id: i32,
        match_id: i64,
        connection_id: Option<&str>,
    ) -> Result<Option<ConversationPlace>, AppCommandError> {
        locate(
            manager,
            &self.db,
            self.data.path(),
            conversation_id,
            match_id,
            connection_id.map(str::to_owned),
        )
        .await
    }

    /// What a process with `manager`'s connections runs; the bus is its own.
    async fn process(
        &self,
        manager: &ConnectionManager,
        pace: Pace,
        emitter: EventEmitter,
    ) -> Process {
        let bus = Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default())));
        let indexer = Indexer {
            db: AppDatabase {
                conn: self.db.conn.clone(),
            },
            manager: manager.clone_ref(),
            emitter,
            bus: Arc::clone(&bus),
            data_dir: self.data.path().to_path_buf(),
        };
        let running = tokio::spawn(run_at(pace, indexer));
        // It listens before anything is said.
        tokio::task::yield_now().await;
        Process { bus, running }
    }
}

struct Process {
    bus: Arc<InternalEventBus>,
    running: JoinHandle<()>,
}

impl Process {
    fn hears(&self, connection_id: &str, payload: AcpEvent) {
        self.bus.send(Arc::new(EventEnvelope {
            seq: 1,
            connection_id: connection_id.to_owned(),
            payload,
        }));
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.running.abort();
    }
}

fn turn_ended() -> AcpEvent {
    AcpEvent::TurnComplete {
        origin: Default::default(),
        agents_at_work: false,
        failure: None,
        session_id: "x".to_owned(),
        stop_reason: "end_turn".to_owned(),
        agent_type: "claude_code".to_owned(),
    }
}

/// What the clients are told, up to the first that is `last`.
async fn told_until(
    events: &mut Receiver<WebEvent>,
    last: ConversationSearchStatus,
) -> Vec<ConversationSearchStatus> {
    let mut told: Vec<ConversationSearchStatus> = Vec::new();
    while told.last() != Some(&last) {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("told in time")
            .expect("an event");
        assert_eq!(event.channel, CONVERSATION_SEARCH_STATUS_EVENT);
        told.push(serde_json::from_value((*event.payload).clone()).expect("a status"));
    }
    told
}

/// Of so few that it doesn't count as being built.
fn status(done: u32, total: u32) -> ConversationSearchStatus {
    ConversationSearchStatus {
        enabled: true,
        building: false,
        done,
        total,
    }
}

#[tokio::test]
async fn the_conversations_a_turn_runs_in_are_told_apart() {
    let manager = ConnectionManager::new();
    for (id, conversation_id) in [("idle", 1), ("prompting", 2), ("held", 3)] {
        manager
            .insert_test_connection(id, AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let state = manager.get_state(id).await.expect("the connection");
        let mut state = state.write().await;
        state.conversation_id = Some(conversation_id);
        match id {
            "prompting" => state.status = ConnectionStatus::Prompting,
            "held" => state.turn_in_flight = true,
            _ => {}
        }
    }
    let mut in_turn = in_turn(&manager).await;
    in_turn.sort_unstable();
    assert_eq!(in_turn, [Some(2), Some(3)]);
}

#[tokio::test]
async fn what_is_read_is_kept_under_the_ids_the_view_shows() {
    let fixture = Fixture::new().await;
    let id = fixture.conversation("x", 2).await;
    assert_eq!(fixture.due().await, [id]);
    fixture.read(id).await;
    assert!(fixture.due().await.is_empty());

    let view = conversation_transcript(&fixture.db, fixture.data.path(), id)
        .await
        .expect("the view");
    let shown = |of_user: bool| -> Vec<String> {
        view.items()
            .filter(|item| match item.body {
                ItemBody::UserMessage { .. } => of_user,
                ItemBody::AssistantText { .. } => !of_user,
                _ => false,
            })
            .map(|item| item.id.as_str().to_owned())
            .collect()
    };
    let ids = |kept: Vec<FoundMessage>| -> Vec<String> {
        kept.into_iter().map(|message| message.item_id).collect()
    };
    assert_eq!(ids(fixture.kept("prompt").await), shown(true));
    assert_eq!(ids(fixture.kept("answer").await), shown(false));

    // It went on.
    fixture.say("x", 3);
    fixture.read(id).await;
    assert_eq!(fixture.kept("prompt").await.len(), 3);
    assert_eq!(fixture.kept("answer 3").await.len(), 1);
}

#[tokio::test]
async fn nothing_is_read_while_the_search_is_off() {
    let fixture = Fixture::new().await;
    let id = fixture.conversation("x", 1).await;
    store::set_enabled(&fixture.db.conn, false)
        .await
        .expect("turn it off");
    assert!(fixture.due().await.is_empty());
    fixture.read(id).await;
    store::set_enabled(&fixture.db.conn, true)
        .await
        .expect("turn it on");
    assert!(fixture.kept("answer").await.is_empty());
    assert_eq!(fixture.due().await, [id]);
}

#[tokio::test]
async fn a_message_is_found_in_the_history_until_it_is_gone() {
    let fixture = Fixture::new().await;
    let manager = ConnectionManager::new();
    let id = fixture.conversation("x", 3).await;
    fixture.read(id).await;
    let second = fixture.kept("answer 2").await[0].id;
    let place = fixture
        .locate(&manager, id, second, None)
        .await
        .expect("found");
    assert_eq!(
        place,
        Some(ConversationPlace {
            turn_index: 1,
            item_id: ItemId::from("s0:claude:x:a:xa2:0"),
        })
    );
    // Another conversation's isn't this one's.
    let other = fixture.locate(&manager, id + 1, second, None).await;
    assert_eq!(other.expect("no error"), None);
    assert!(fixture.due().await.is_empty());

    // Its agent rewound it.
    fixture.say("x", 1);
    let gone = fixture.locate(&manager, id, second, None).await;
    assert_eq!(gone.expect("no error"), None);
    assert_eq!(fixture.due().await, [id]);
}

/// A connection whose transcript has one reply, `text`, under an id of its
/// own. It is there while the shell is held.
async fn connection_saying(
    manager: &ConnectionManager,
    connection: &str,
    text: &str,
) -> Arc<ConnectionShell> {
    let commands = manager
        .insert_test_connection_live(connection, AgentType::ClaudeCode, None, EventEmitter::Noop)
        .await;
    let shell = Arc::new(ConnectionShell::new(connection, commands));
    shell.register();
    let publisher = shell.publisher(&EventEmitter::Noop);
    publisher.emit(AgentEvent::TurnStarted {
        turn_id: TurnId::from("live"),
        attempt: 1,
        origin: TurnOrigin::Prompt,
    });
    publisher.emit(AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::from("live:1"),
            turn_id: Some(TurnId::from("live")),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::AssistantText {
                text: text.to_owned(),
            },
        },
    });
    shell
}

/// The connection's items go by other ids, and began with the second turn.
#[tokio::test]
async fn a_message_is_found_on_the_connection_that_shows_it() {
    let fixture = Fixture::new().await;
    let manager = ConnectionManager::new();
    let id = fixture.conversation("x", 2).await;
    fixture.read(id).await;
    let second = fixture.kept("answer 2").await[0].id;

    let connection = "search-locate";
    let _shell = connection_saying(&manager, connection, "answer 2\n").await;
    let place = fixture
        .locate(&manager, id, second, Some(connection))
        .await
        .expect("found");
    assert_eq!(
        place,
        Some(ConversationPlace {
            turn_index: 0,
            item_id: ItemId::from("live:1"),
        })
    );
    assert!(fixture.due().await.is_empty());

    // Not looked for in a transcript that isn't the one shown.
    let ended = fixture.locate(&manager, id, second, Some("ended")).await;
    assert!(matches!(
        ended.expect_err("no such connection").code,
        AppErrorCode::NotFound
    ));
}

/// In the one conversation, what is shown is looked through, not what is kept.
#[tokio::test]
async fn the_search_in_a_conversation_is_over_the_transcript_that_is_shown() {
    let fixture = Fixture::new().await;
    let manager = ConnectionManager::new();
    let id = fixture.conversation("x", 3).await;
    let find = |query: &'static str, connection: Option<&'static str>| {
        find(
            &manager,
            &fixture.db,
            fixture.data.path(),
            id,
            query,
            connection.map(str::to_owned),
        )
    };
    let found = |turn_index: u32, item_id: &str| ConversationFindMatch {
        place: ConversationPlace {
            turn_index,
            item_id: ItemId::from(item_id),
        },
        role: SearchRole::Agent,
        count: 1,
    };

    // No connection: the history, though nothing of it is kept.
    assert_eq!(
        find("Answer", None).await.expect("matches"),
        [
            found(0, "s0:claude:x:a:xa1:0"),
            found(1, "s0:claude:x:a:xa2:0"),
            found(2, "s0:claude:x:a:xa3:0"),
        ]
    );
    let asked = find("prompt xu3", None).await.expect("matches");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].role, SearchRole::Owner);

    // The connection's own, and nothing the history has besides.
    let _shell = connection_saying(&manager, "search-find", "answer 2").await;
    let live = Some("search-find");
    assert_eq!(
        find("answer", live).await.expect("matches"),
        [found(0, "live:1")]
    );
    assert!(find("prompt", live).await.expect("matches").is_empty());

    let ended = find("answer", Some("ended")).await;
    assert!(matches!(
        ended.expect_err("no such connection").code,
        AppErrorCode::NotFound
    ));
    // Without a word there is nothing to look for, wherever.
    for nothing in ["", "  \n", "\" \""] {
        let found = find(nothing, Some("ended")).await.expect("no matches");
        assert!(found.is_empty());
    }
}

/// Another process looks for what is due, so only the turn's end can be why
/// the conversation is read.
#[tokio::test]
async fn a_turn_is_read_when_its_connection_is_gone() {
    let fixture = Fixture::new().await;
    let mut other = ScanLock::new(fixture.data.path());
    assert!(other.is_ours());
    let id = fixture.conversation("x", 1).await;
    let left = fixture.conversation("y", 1).await;
    let pace = Pace {
        quiet: SHORT,
        scan: SHORT,
        tell: SHORT,
    };
    let manager = ConnectionManager::new();
    let process = fixture.process(&manager, pace, EventEmitter::Noop).await;
    let linked = AcpEvent::ConversationLinked {
        conversation_id: id,
        folder_id: 1,
        parent_conversation_id: None,
        parent_tool_use_id: None,
    };
    process.hears("gone", linked);
    process.hears("gone", turn_ended());
    let read = fixture.once_kept("answer").await;
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].conversation_id, id);
    assert_eq!(fixture.due().await, [left]);
}

#[tokio::test]
async fn the_next_process_goes_on_when_the_first_ends() {
    let fixture = Fixture::new().await;
    let mut first = ScanLock::new(fixture.data.path());
    assert!(first.is_ours());
    let id = fixture.conversation("x", 1).await;
    let pace = Pace {
        quiet: SHORT,
        scan: SHORT,
        tell: SHORT,
    };
    let manager = ConnectionManager::new();
    let _second = fixture.process(&manager, pace, EventEmitter::Noop).await;
    tokio::time::sleep(SHORT * 10).await;
    assert_eq!(fixture.due().await, [id]);

    drop(first);
    assert_eq!(fixture.once_kept("answer").await[0].conversation_id, id);
}

#[tokio::test]
async fn the_clients_are_told_when_all_is_read() {
    let fixture = Fixture::new().await;
    for session in ["x", "y", "z"] {
        fixture.conversation(session, 1).await;
    }
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let mut events = broadcaster.subscribe();
    // Too soon after the first word for another, but the last is always told.
    let pace = Pace {
        quiet: SHORT,
        scan: LONG,
        tell: LONG,
    };
    let _process = fixture
        .process(
            &ConnectionManager::new(),
            pace,
            EventEmitter::test_web_only(broadcaster),
        )
        .await;
    let told = told_until(&mut events, status(3, 3)).await;
    assert_eq!(told, [status(0, 3), status(3, 3)]);
    assert_eq!(fixture.kept("answer").await.len(), 3);
}

/// The search was turned on, and the next look is far off.
#[tokio::test]
async fn a_wake_looks_for_what_is_due_at_once() {
    let fixture = Fixture::new().await;
    fixture.conversation("x", 1).await;
    let pace = Pace {
        quiet: LONG,
        scan: LONG,
        tell: LONG,
    };
    let manager = ConnectionManager::new();
    let _process = fixture.process(&manager, pace, EventEmitter::Noop).await;
    assert_eq!(fixture.due().await.len(), 1);
    // The other tests' processes hear it as well: again until this one did.
    for _ in 0..500 {
        wake();
        tokio::time::sleep(Duration::from_millis(10)).await;
        if !fixture.kept("answer").await.is_empty() {
            return;
        }
    }
    panic!("nobody looked");
}
