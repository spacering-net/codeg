//! The agent is played by the test, on a connection without a process.

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::*;
use crate::acp::connection::ConnectionCommand;
use crate::acp::delegation::types::AgentDelegationDefaults;
use crate::acp::emit::emit_with_state;
use crate::acp::types::{AcpEvent, PromptInputBlock, TurnCompletionOrigin};
use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
use crate::models::agent::AgentType;
use crate::models::AssistantLabelSnapshot;
use crate::web::event_bridge::EventEmitter;

const CONNECTION: &str = "polish";

struct Agent {
    manager: ConnectionManager,
    commands: mpsc::Receiver<ConnectionCommand>,
}

impl Agent {
    async fn new() -> Self {
        let manager = ConnectionManager::new();
        let commands = manager
            .insert_test_connection_live(
                CONNECTION,
                AgentType::ClaudeCode,
                None,
                EventEmitter::Noop,
            )
            .await;
        Self { manager, commands }
    }

    /// Prepare this agent. It "starts" after `delay`.
    fn prepare(&self, sessions: &Sessions, delay: Duration) -> String {
        let manager = self.manager.clone_ref();
        sessions
            .start(rules(), move |cancel| async move {
                tokio::time::sleep(delay).await;
                if cancel.is_cancelled() {
                    // What `one_shot::open` does when it is stopped.
                    let _ = manager.disconnect(CONNECTION).await;
                    return Err(OneShotError::Cancelled);
                }
                OneShotSession::on_test_connection(&manager, CONNECTION).await
            })
            .expect("prepared")
    }

    /// Answer the one prompt with `answer`; hands back the prompt.
    fn answers(self, answer: &str) -> JoinHandle<String> {
        self.answers_until(answer, "end_turn")
    }

    /// The same, with the turn ending for `stop_reason`.
    fn answers_until(self, answer: &str, stop_reason: &str) -> JoinHandle<String> {
        let Self {
            manager,
            mut commands,
        } = self;
        let answer = answer.to_string();
        let stop_reason = stop_reason.to_string();
        tokio::spawn(async move {
            let Some(ConnectionCommand::Prompt { blocks, .. }) = commands.recv().await else {
                panic!("a prompt comes first");
            };
            let state = manager.get_state(CONNECTION).await.expect("connected");
            for event in [
                AcpEvent::ContentDelta {
                    text: answer,
                    parent_tool_use_id: None,
                    message_id: None,
                },
                AcpEvent::TurnComplete {
                    origin: TurnCompletionOrigin::Prompt,
                    agents_at_work: false,
                    failure: None,
                    session_id: "s".to_string(),
                    stop_reason,
                    agent_type: "claude_code".to_string(),
                },
            ] {
                emit_with_state(&state, &EventEmitter::Noop, event).await;
            }
            match blocks.into_iter().next() {
                Some(PromptInputBlock::Text { text }) => text,
                _ => panic!("the prompt is text"),
            }
        })
    }

    async fn is_running(&self) -> bool {
        // Let what a drop spawned run first.
        tokio::time::sleep(Duration::from_millis(10)).await;
        self.manager.get_state(CONNECTION).await.is_some()
    }
}

fn rules() -> Rules {
    Rules {
        terms: vec!["Codeg".to_string()],
        instructions: "Use British spelling.".to_string(),
    }
}

fn request(id: &str, text: &str) -> PolishRequest {
    PolishRequest {
        polish_id: id.to_string(),
        text: text.to_string(),
        before: "Before. ".to_string(),
        after: String::new(),
    }
}

async fn code_of(sessions: &Sessions, id: &str) -> VoiceErrorCode {
    sessions
        .run(request(id, "make it 42 sorry 24"))
        .await
        .expect_err("fails")
        .code
}

#[tokio::test(start_paused = true)]
async fn a_text_is_polished_and_the_session_is_spent() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let manager = agent.manager.clone_ref();
    // Still starting when the text comes.
    let id = agent.prepare(&sessions, Duration::from_secs(1));
    let prompt = agent.answers("```\nMake it 24.\n```");
    let polished = sessions
        .run(request(&id, "make it 42 sorry 24"))
        .await
        .expect("polished");
    assert_eq!(polished.text, "Make it 24.");

    let prompt = prompt.await.expect("the agent ran");
    assert!(prompt.contains(">make it 42 sorry 24</transcript-"));
    assert!(prompt.contains("<before>Before. </before>"));
    assert!(prompt.contains("exactly like this: Codeg\n"));
    assert!(prompt.contains("Use British spelling."));

    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(manager.get_state(CONNECTION).await.is_none());
    assert!(sessions.entries().is_empty());
    assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::PolishFailed);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_does_not_answer_is_given_up_after_ten_seconds() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::from_secs(3));
    let began = Instant::now();
    assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::TimedOut);
    // Three to start, and ten from the text on.
    assert_eq!(began.elapsed().as_secs(), 13);
    assert!(!agent.is_running().await);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_does_not_start_is_given_up_after_five_seconds() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::from_secs(60));
    let began = Instant::now();
    assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::TimedOut);
    assert_eq!(began.elapsed().as_secs(), 5);
    // Taken down once it has started after all.
    assert!(agent.is_running().await);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!agent.is_running().await);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_cannot_start_is_a_failure() {
    let sessions = Sessions::default();
    let id = sessions
        .start(rules(), |_| async {
            Err(OneShotError::Unavailable("not installed".to_string()))
        })
        .expect("prepared");
    let err = sessions
        .run(request(&id, "hello"))
        .await
        .expect_err("fails");
    assert_eq!(err.code, VoiceErrorCode::PolishFailed);
    assert_eq!(err.message, "not installed");
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_is_none_or_far_too_long_is_a_failure() {
    let essay = "word ".repeat(100);
    for answer in ["", "<transcript></transcript>", essay.as_str()] {
        let sessions = Sessions::default();
        let agent = Agent::new().await;
        let id = agent.prepare(&sessions, Duration::ZERO);
        let prompt = agent.answers(answer);
        assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::PolishFailed);
        prompt.await.expect("the agent was asked");
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_cut_off_at_a_limit_is_a_failure() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::ZERO);
    let prompt = agent.answers_until("Make it", "max_tokens");
    assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::PolishFailed);
    prompt.await.expect("the agent was asked");
}

#[tokio::test(start_paused = true)]
async fn an_empty_text_goes_to_no_agent() {
    let sessions = Sessions::default();
    let mut agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::ZERO);
    let polished = sessions
        .run(request(&id, " "))
        .await
        .expect("nothing to do");
    assert_eq!(polished.text, " ");
    assert!(!agent.is_running().await);
    assert!(matches!(
        agent.commands.recv().await,
        None | Some(ConnectionCommand::Disconnect)
    ));
}

#[tokio::test(start_paused = true)]
async fn cancelling_works_while_the_agent_starts() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::from_secs(1));
    sessions.end(&id);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!agent.is_running().await);
    assert!(sessions.entries().is_empty());

    // Also with the text already waiting for it.
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::from_secs(3));
    let (code, ()) = tokio::join!(code_of(&sessions, &id), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sessions.end(&id);
    });
    assert_eq!(code, VoiceErrorCode::Cancelled);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!agent.is_running().await);
}

#[tokio::test(start_paused = true)]
async fn cancelling_lets_a_waiting_agent_go() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::ZERO);
    assert!(agent.is_running().await);
    sessions.end(&id);
    assert!(!agent.is_running().await);
}

#[tokio::test(start_paused = true)]
async fn cancelling_stops_a_run() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::ZERO);
    let (code, ()) = tokio::join!(code_of(&sessions, &id), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sessions.end(&id);
    });
    assert_eq!(code, VoiceErrorCode::Cancelled);
    assert!(!agent.is_running().await);
}

#[tokio::test(start_paused = true)]
async fn an_agent_nobody_asks_goes_after_two_minutes() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::ZERO);
    tokio::time::sleep(KEEP - Duration::from_secs(1)).await;
    assert!(agent.is_running().await);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!agent.is_running().await);
    assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::PolishFailed);
}

#[tokio::test(start_paused = true)]
async fn a_run_outlives_the_two_minutes_it_began_in() {
    let sessions = Sessions::default();
    let agent = Agent::new().await;
    let id = agent.prepare(&sessions, Duration::ZERO);
    tokio::time::sleep(KEEP - Duration::from_secs(1)).await;
    // To its own end, not the session's.
    let began = Instant::now();
    assert_eq!(code_of(&sessions, &id).await, VoiceErrorCode::TimedOut);
    assert_eq!(began.elapsed().as_secs(), 10);
}

#[tokio::test(start_paused = true)]
async fn one_too_many_lets_the_longest_waiting_one_go() {
    let sessions = Sessions::default();
    let mut agents = Vec::new();
    for _ in 0..=MAX_SESSIONS {
        let agent = Agent::new().await;
        let id = agent.prepare(&sessions, Duration::ZERO);
        tokio::time::sleep(Duration::from_secs(1)).await;
        agents.push((agent, id));
    }
    let (oldest, oldest_id) = agents.remove(0);
    assert!(!oldest.is_running().await);
    assert_eq!(
        code_of(&sessions, &oldest_id).await,
        VoiceErrorCode::PolishFailed
    );
    for (agent, _) in &agents {
        assert!(agent.is_running().await);
    }

    // And ending one leaves the others alone.
    let (last, last_id) = agents.pop().expect("prepared");
    sessions.end(&last_id);
    assert!(!last.is_running().await);
    let (other, other_id) = agents.pop().expect("prepared");
    let prompt = other.answers("Make it 24.");
    let polished = sessions
        .run(request(&other_id, "make it 42 sorry 24"))
        .await
        .expect("polished");
    assert_eq!(polished.text, "Make it 24.");
    prompt.await.expect("the agent ran");
}

fn polish_settings(consented: Option<&str>) -> PolishSettings {
    PolishSettings {
        enabled: true,
        agent: Some(AssistantAgentConfig {
            agent_type: AgentType::ClaudeCode,
            agent_instance: None,
            agent_options: AgentDelegationDefaults::default(),
            label_snapshot: AssistantLabelSnapshot {
                agent: "Claude Code".to_string(),
                mode: None,
                options: Vec::new(),
            },
        }),
        instructions: String::new(),
        consented_agent: consented.map(str::to_string),
    }
}

#[test]
fn only_the_agent_the_user_agreed_to_is_used() {
    let agreed = polish_settings(Some("claude_code"));
    assert_eq!(
        agreed_agent(&agreed).expect("agreed").agent_type,
        AgentType::ClaudeCode
    );
    for settings in [
        polish_settings(None),
        polish_settings(Some("codex")),
        polish_settings(Some("claude_code@work")),
        PolishSettings {
            enabled: false,
            ..agreed.clone()
        },
        PolishSettings {
            agent: None,
            ..agreed.clone()
        },
    ] {
        let err = agreed_agent(&settings).expect_err("refused");
        assert_eq!(err.code, VoiceErrorCode::PolishNotConfigured);
    }
}

#[tokio::test]
async fn nothing_is_prepared_while_polishing_is_off() {
    let db = fresh_in_memory_db().await;
    let err = prepare(&db, &ConnectionManager::new(), Path::new("/nonexistent"), None)
        .await
        .expect_err("off by default");
    assert_eq!(err.code, VoiceErrorCode::PolishNotConfigured);
}

/// What the project allows that the text was dictated in holds here too.
#[tokio::test]
async fn the_agent_goes_by_the_folder_it_was_dictated_in() {
    use codeg_acp::sources::testing;

    const KIND: AgentType = AgentType::ClaudeCode;
    let db = fresh_in_memory_db().await;
    let dir = tempfile::tempdir().unwrap();
    let folder = seed_folder(&db, "/work/dictated-in").await;
    testing::add(&db, KIND, "work").await;
    let allowed = testing::add(&db, KIND, "allowed").await;
    folder_service::set_source_limits(&db.conn, folder, KIND, std::slice::from_ref(&allowed))
        .await
        .unwrap();
    testing::turn_off(&db, &allowed).await;
    let settings = crate::voice::VoiceSettings {
        polish: polish_settings(Some("claude_code")),
        ..Default::default()
    };
    crate::voice::settings::save(&db.conn, settings).await.unwrap();

    let manager = ConnectionManager::new();
    let prepared = prepare(&db, &manager, dir.path(), Some("/work/dictated-in"))
        .await
        .expect("prepared");
    let err = run(request(&prepared.polish_id, "make it 42"))
        .await
        .expect_err("none is allowed");
    assert!(err.message.contains("This folder doesn't allow"), "{}", err.message);
}
