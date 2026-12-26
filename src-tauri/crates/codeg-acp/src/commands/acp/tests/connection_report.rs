//! Tests of the diagnostics report's part about a conversation.

use std::sync::Arc;

use codeg_protocol::agent::{AgentInstanceId, Failure, FailureClass, StopReason};

use super::*;
use crate::acp::connection::{hosted, SpawnSeed};
use crate::acp::ext_launch::LaunchPurpose;
use crate::acp::prompt_admission::PromptSource;
use crate::acp::session_state::SessionLastError;
use crate::acp::stderr_tail::StderrTail;
use crate::acp::types::PromptInputBlock;
use crate::commands::acp::connection_report::connection_section;
use crate::driver::fake::{FakeCommand, FakeDriver, FakeStep};
use crate::driver::shell::shell_of;
use crate::driver::shell::testing::{approval, eventually, every_capability, launch, FakeFactory};
use crate::driver::TurnEnd;
use crate::drivers::error_output;

/// A conversation on the account `codex@work`, its CLI a fake.
struct Conversation {
    manager: ConnectionManager,
    connection_id: String,
    driver: Arc<FakeDriver>,
    _home: tempfile::TempDir,
}

impl Conversation {
    async fn open() -> Self {
        let manager = ConnectionManager::new();
        let factory = FakeFactory::new(every_capability());
        let home = tempfile::tempdir().expect("a temp dir");
        let folder = home.path().to_string_lossy().into_owned();
        let instance = AgentInstanceId::new(AgentType::Codex, "work").expect("an id");
        let mut launch = launch();
        launch.instance = instance.clone();
        launch
            .env_set
            .insert("CODEX_HOME".to_string(), folder.clone());
        launch
            .home
            .insert("CODEX_HOME".to_string(), home.path().to_path_buf());
        let connection_id = manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                instance,
                Some(folder),
                None,
                launch,
                "main".to_string(),
                EventEmitter::Noop,
                None,
                BTreeMap::new(),
                SpawnSeed {
                    driver: Some(factory.clone()),
                    ..SpawnSeed::default()
                },
            )
            .await
            .expect("the connection starts")
            .connection_id;
        eventually("the session is open", || {
            hosted::of(&connection_id).is_some_and(|hosted| hosted.is_open())
        })
        .await;
        Self {
            manager,
            connection_id,
            driver: factory.driver(0).await,
            _home: home,
        }
    }

    /// Its CLI writes `lines` to stderr.
    async fn write_errors(&self, lines: &[String]) {
        let (_, emitter) = self
            .manager
            .get_state_and_emitter(&self.connection_id)
            .await
            .expect("it is in the map");
        let shell = shell_of(&self.connection_id).expect("it is live");
        let tail = Arc::new(StderrTail::new());
        for line in lines {
            tail.push(line);
        }
        error_output::share(&shell.event_sink(&emitter), &tail);
    }

    /// Its agent asks for `count` approvals nobody answers.
    async fn ask(&self, count: usize) {
        for index in 0..count {
            let driver = Arc::clone(&self.driver);
            let request = approval(&format!("ask-{index}"), None);
            tokio::spawn(async move { driver.play(vec![FakeStep::OpenRequest(request)]).await });
        }
        let shell = shell_of(&self.connection_id).expect("it is live");
        eventually("the cards are open", || {
            shell.read_transcript(|transcript| transcript.open_requests().len()) == count
        })
        .await;
    }

    /// A turn of its ends with `failure`.
    async fn fail_a_turn(&self, failure: Failure) {
        let prompt = vec![PromptInputBlock::Text {
            text: "work".to_string(),
        }];
        self.manager
            .send_prompt(&self.connection_id, prompt, PromptSource::user())
            .await
            .expect("admitted");
        let turn = || {
            self.driver.commands().into_iter().find_map(|command| match command {
                FakeCommand::Prompt(dispatch) => Some(dispatch.turn),
                _ => None,
            })
        };
        eventually("the prompt reaches the agent", || turn().is_some()).await;
        let end = TurnEnd {
            turn: turn().expect("just seen"),
            stop_reason: StopReason::Error,
            failure: Some(failure),
        };
        self.driver.play(vec![FakeStep::TurnEnded(end)]).await;
        let shell = shell_of(&self.connection_id).expect("it is live");
        eventually("the turn ends", || shell.turn_status().completed == 1).await;
    }

    async fn section(&self) -> DiagSection {
        connection_section(&self.manager, &self.connection_id).await
    }
}

fn check<'a>(section: &'a DiagSection, label: &str) -> &'a DiagCheck {
    section
        .checks
        .iter()
        .find(|check| check.label == label)
        .unwrap_or_else(|| panic!("no {label:?} in {section:?}"))
}

const ERRORS: &str = "CLI error output, last lines";

#[tokio::test]
async fn a_report_tells_what_a_conversation_is_at() {
    let conversation = Conversation::open().await;
    let quiet = conversation.section().await;
    assert_eq!(check(&quiet, "unanswered requests").value, "none");
    assert_eq!(check(&quiet, "last failure").value, "none");
    assert_eq!(check(&quiet, ERRORS).value, "not available");

    let mut failure = Failure::new(FailureClass::Request, "invalid api_key=hunter2 refused");
    failure.native_code = Some("badRequest".to_string());
    conversation.fail_a_turn(failure).await;
    conversation.ask(1).await;
    conversation
        .write_errors(&[
            "retrying".to_string(),
            "Authorization: Bearer hunter2".to_string(),
        ])
        .await;

    let asked = conversation.driver.commands().len();
    let section = conversation.section().await;
    assert_eq!(check(&section, "agent").value, "Codex CLI");
    assert_eq!(check(&section, "account").value, "codex@work");
    assert_eq!(check(&section, "CLI").value, "fake-agent");
    assert_eq!(check(&section, "CLI version").value, "unknown");
    let connection = &check(&section, "connection").value;
    assert!(connection.contains(", last event "), "{connection}");
    let waiting = &check(&section, "unanswered requests").value;
    assert!(
        waiting.starts_with("approval (tool), waiting at least "),
        "{waiting}"
    );
    // What was asked stays in the conversation.
    assert!(!format!("{section:?}").contains("Run `ls`?"), "{section:?}");
    assert_eq!(
        check(&section, "last failure").value,
        "[request, badRequest] invalid api_key=*** refused"
    );
    let errors = check(&section, ERRORS);
    assert_eq!(errors.value, "retrying\nAuthorization: ***");
    let hint = errors.hint.as_deref().expect("one server for all of them");
    assert!(hint.contains("all Codex conversations"), "{hint}");
    assert_eq!(
        conversation.driver.commands().len(),
        asked,
        "nothing is asked of the CLI"
    );
}

#[tokio::test]
async fn a_report_stays_short() {
    let conversation = Conversation::open().await;
    let lines: Vec<String> = (0..100)
        .map(|index| format!("{index} {}", "e".repeat(80)))
        .collect();
    conversation.write_errors(&lines).await;
    let section = conversation.section().await;
    let told: Vec<&str> = check(&section, ERRORS).value.lines().collect();
    assert_eq!(told, lines[80..].iter().map(String::as_str).collect::<Vec<_>>());

    let long: Vec<String> = (0..100)
        .map(|index| format!("{index} {}", "é".repeat(5000)))
        .collect();
    conversation.write_errors(&long).await;
    conversation.ask(12).await;
    let state = conversation
        .manager
        .get_state(&conversation.connection_id)
        .await
        .expect("it is in the map");
    state.write().await.last_error = Some(SessionLastError {
        message: "é".repeat(100_000),
        code: None,
        details: None,
    });

    let section = conversation.section().await;
    let waiting = &check(&section, "unanswered requests").value;
    assert_eq!(waiting.lines().count(), 11, "{waiting}");
    assert!(waiting.ends_with("and 2 more"), "{waiting}");
    let errors = check(&section, ERRORS).value.lines().next_back();
    assert!(errors.is_some_and(|line| line.starts_with("99 ")), "{errors:?}");
    let size: usize = section.checks.iter().map(|check| check.value.len()).sum();
    assert!(size < 16 * 1024, "{size}");
}

#[tokio::test]
async fn a_connection_that_ended_is_told_as_such() {
    let section = connection_section(&ConnectionManager::new(), "gone").await;
    assert_eq!(section.checks.len(), 1);
    assert_eq!(check(&section, "connection").value, "ended");
}
