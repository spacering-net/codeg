//! codeg-mcp and codeg together, over the socket (a named pipe on Windows): a
//! line on the companion's stdin, through the listener and the engine to the
//! database, and the line that comes back on its stdout. No agent runs behind
//! the engine.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_acp::sources;
use codeg_lib::acp::browser_tools::NoBrowserTabs;
use codeg_lib::acp::chat_authoring::{
    AuthoringContext, AuthoringOutcome, ChatAuthoringAccess, NewAutomationSpec, NewWorkTaskSpec,
};
use codeg_lib::acp::collab::sessions::Look;
use codeg_lib::acp::collab::testing::{self, Standing};
use codeg_lib::acp::collab::{Collab, LiveStarts, Me, Timing};
use codeg_lib::acp::computer_tools::NoComputerDesktop;
use codeg_lib::acp::connection::AgentAvailabilityLookup;
use codeg_lib::acp::delegation::assistants::{AssistantLookup, DelegatableAssistant};
use codeg_lib::acp::delegation::listener::{
    DelegationListener, GivenTools, ParentSessionLookup, TokenEntry, TokenRegistry,
};
use codeg_lib::acp::delegation::transport::{AskAnswer, ThreadReply};
use codeg_lib::acp::feedback::{PendingFeedback, SessionFeedbackAccess};
use codeg_lib::acp::question::{QuestionSpec, RegisteredQuestion, SessionQuestionAccess};
use codeg_lib::acp::result_tool::NoResultTool;
use codeg_lib::acp::session_info::{SessionInfo, SessionInfoAccess};
use codeg_lib::acp::work_task_tools::{TaskReportAck, WorkTaskToolAccess};
use codeg_lib::db::entities::collab_message::MessageState;
use codeg_lib::db::entities::conversation;
use codeg_lib::db::service::{collab_service, pending_question_service};
use codeg_lib::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use codeg_lib::db::AppDatabase;
use codeg_lib::models::personal_agent_bots::BotAvatar;
use codeg_lib::models::AgentType;
use codeg_mcp::companion::{
    dispatch_line, CompanionContext, CompanionFeatures, InflightCalls, LineAction, SpawnedCall,
};
use codeg_mcp::relay::relay;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// What the listener needs and these tests don't use.
struct Unused;

#[async_trait]
impl SessionFeedbackAccess for Unused {
    async fn read_pending_feedback(&self, _: &str) -> Vec<PendingFeedback> {
        Vec::new()
    }
    async fn commit_feedback_delivered(&self, _: &str, _: Vec<String>) {}
}

#[async_trait]
impl SessionInfoAccess for Unused {
    async fn resolve(&self, session_id: i32, _: u32, _: Option<u32>) -> SessionInfo {
        SessionInfo::not_found(session_id)
    }
}

#[async_trait]
impl WorkTaskToolAccess for Unused {
    async fn report_progress(&self, _: &str, _: &str) -> TaskReportAck {
        TaskReportAck::rejected("no engine")
    }
    async fn complete(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[ThreadReply],
    ) -> TaskReportAck {
        TaskReportAck::rejected("no engine")
    }
}

#[async_trait]
impl ChatAuthoringAccess for Unused {
    async fn create_automation(
        &self,
        _: AuthoringContext,
        _: NewAutomationSpec,
    ) -> AuthoringOutcome {
        AuthoringOutcome::rejected("automation", "no authoring")
    }
    async fn create_work_task(&self, _: AuthoringContext, _: NewWorkTaskSpec) -> AuthoringOutcome {
        AuthoringOutcome::rejected("work_task", "no authoring")
    }
}

/// The conversation of each connection.
#[derive(Default)]
struct Conversations(Mutex<HashMap<String, i32>>);

#[async_trait]
impl ParentSessionLookup for Conversations {
    async fn current_conversation_id(&self, connection_id: &str) -> Option<i32> {
        self.0.lock().await.get(connection_id).copied()
    }
}

/// A user who answers with what is put in here, or not at all.
#[derive(Default)]
struct User {
    answer: Mutex<Option<AskAnswer>>,
    asked: AtomicUsize,
    /// Calls that were gone before the answer.
    given_up: AtomicUsize,
}

#[async_trait]
impl SessionQuestionAccess for User {
    async fn register_question(&self, _: &str, _: Vec<QuestionSpec>) -> Option<RegisteredQuestion> {
        None
    }
    async fn ask(
        &self,
        _: &str,
        _: Vec<QuestionSpec>,
        _: Option<String>,
        _: Option<Duration>,
        gone: CancellationToken,
    ) -> AskAnswer {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(answer) = self.answer.lock().await.clone() {
            return answer;
        }
        gone.cancelled().await;
        self.given_up.fetch_add(1, Ordering::SeqCst);
        AskAnswer::Waiting
    }
    async fn cancel_question(&self, _: &str, _: &str) {}
    async fn cancel_questions_by_parent(&self, _: &str) {}
}

/// The user's only assistant.
struct Reviewer;

impl Reviewer {
    fn get() -> DelegatableAssistant {
        DelegatableAssistant {
            id: 12,
            uid: "u-12".into(),
            name: "Reviewer".into(),
            agent_type: AgentType::Codex,
            agent_instance: None,
            agent_options: Default::default(),
            instructions: "Cite file and line for every finding.".into(),
            avatar: BotAvatar::default_for("u-12"),
            legacy_id: None,
        }
    }
}

#[async_trait]
impl AssistantLookup for Reviewer {
    async fn by_uid(&self, uid: &str) -> Option<DelegatableAssistant> {
        (uid == "u-12").then(Self::get)
    }
    async fn by_legacy_id(&self, _: i32) -> Option<DelegatableAssistant> {
        None
    }
    async fn roster(&self) -> Vec<DelegatableAssistant> {
        vec![Self::get()]
    }
}

#[async_trait]
impl AgentAvailabilityLookup for Reviewer {
    async fn disabled_agent_wire_slugs(&self) -> Vec<String> {
        vec!["grok".into()]
    }
}

/// codeg, listening, with a conversation whose companion has the token `tok`.
struct Host {
    db: AppDatabase,
    /// Where that conversation works, and the socket is.
    dir: tempfile::TempDir,
    address: String,
    collab: Collab,
    tokens: Arc<TokenRegistry>,
    conversations: Arc<Conversations>,
    user: Arc<User>,
    parent: i32,
}

impl Host {
    /// With an engine whose agents are always about to open.
    async fn new() -> Self {
        Self::with(|db, dir| {
            let starts = LiveStarts {
                db: AppDatabase {
                    conn: db.conn.clone(),
                },
                data_dir: dir,
                assistants: Arc::new(Reviewer),
                availability: Arc::new(Reviewer),
            };
            Collab::new(
                db.conn.clone(),
                Arc::new(Standing(Look::Held)),
                Arc::new(starts),
                Me::alone(),
                Timing {
                    tell: Duration::from_millis(50),
                    ..Timing::default()
                },
            )
        })
        .await
    }

    async fn with(engine: impl FnOnce(&AppDatabase, PathBuf) -> Collab) -> Self {
        // Short: a socket's address has to fit in about a hundred bytes, and
        // `$TMPDIR` alone may be longer.
        #[cfg(unix)]
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let address = dir.path().join("e2e.sock");
        #[cfg(windows)]
        let address = PathBuf::from(format!(
            r"\\.\pipe\codeg-e2e-{}-{}",
            std::process::id(),
            dir.path().file_name().unwrap().to_string_lossy()
        ));

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &dir.path().to_string_lossy()).await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let collab = engine(&db, dir.path().to_path_buf());
        let mut config = collab.config();
        config.enabled = true;
        collab.set_config(config);

        let host = Self {
            address: address.to_string_lossy().into_owned(),
            collab,
            tokens: Arc::default(),
            conversations: Arc::default(),
            user: Arc::default(),
            parent,
            db,
            dir,
        };
        host.give("tok", parent).await;
        let listener = DelegationListener::new(
            host.collab.clone(),
            host.tokens.clone(),
            host.conversations.clone(),
            Arc::new(Unused),
            host.user.clone(),
            Arc::new(Unused),
            Arc::new(Unused),
            Arc::new(Unused),
            Arc::new(NoBrowserTabs),
            Arc::new(NoComputerDesktop),
            Arc::new(NoResultTool),
        );
        let bound = DelegationListener::bind(&address).await.expect("bind");
        tokio::spawn(listener.accept_loop(bound, address));
        host
    }

    /// A companion of `conversation` may call with `token` from now on.
    async fn give(&self, token: &str, conversation: i32) {
        let connection_id = format!("{token}-conn");
        let mut conversations = self.conversations.0.lock().await;
        conversations.insert(connection_id.clone(), conversation);
        let entry = TokenEntry {
            parent_connection_id: connection_id,
            working_dir: self.dir.path().to_path_buf(),
            agent_hosts_tools: false,
            given: GivenTools {
                agents: true,
                delegation: true,
                ask: true,
            },
            max_wait: None,
        };
        self.tokens.register(token.into(), entry).await;
    }

    fn companion(&self, token: &str) -> CompanionContext {
        CompanionContext {
            socket_path: self.address.clone(),
            token: token.into(),
            features: CompanionFeatures::parse(Some("delegation,feedback,ask")),
            custom_agents: Vec::new(),
            disabled_agents: Vec::new(),
            result_schema: Default::default(),
        }
    }

    async fn state_of(&self, message: i32) -> MessageState {
        let row = collab_service::message(&self.db.conn, message).await;
        row.expect("read").expect("there").state
    }
}

async fn started(
    companion: &CompanionContext,
    inflight: Arc<InflightCalls>,
    tool: &str,
    arguments: Value,
) -> SpawnedCall {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
    .to_string();
    let LineAction::Spawn(call) = dispatch_line(companion, inflight, &line).await else {
        panic!("a call of {tool} spawns");
    };
    call
}

/// Call `tool` and read its result off the companion's stdout.
async fn call(companion: &CompanionContext, tool: &str, arguments: Value) -> Value {
    let call = started(companion, Arc::default(), tool, arguments).await;
    let stdout = Mutex::new(Vec::new());
    relay(&stdout, call).await.expect("written");
    let line: Value = serde_json::from_slice(&stdout.into_inner()).expect("one line");
    line["result"].clone()
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("a text")
}

/// The JSON in the text of a result that is no error.
fn said(result: Value) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    serde_json::from_str(text(&result)).expect("JSON")
}

/// What a call that reached an agent says of it, in words.
fn message(said: &Value) -> &str {
    said["message"].as_str().expect("a message")
}

/// A call that names nobody there is hears of the user's assistant, one that
/// names it makes a conversation of its own that runs as it, and the agent that
/// started it finds it by its number, writes to it and stops it.
#[tokio::test]
async fn an_agent_is_started_as_an_assistant_told_listed_and_stopped() {
    let host = Host::new().await;
    let source = sources::testing::add(&host.db, AgentType::Codex, "first").await;
    let companion = host.companion("tok");

    let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let LineAction::Respond(listed) = dispatch_line(&companion, Arc::default(), list).await else {
        panic!("tools/list answers inline");
    };
    let tools = listed.result.unwrap()["tools"].clone();
    let start = &tools[0];
    assert_eq!(start["name"], "start_agent");
    assert!(!start.to_string().contains("Reviewer"), "{start}");
    let brief = |agent: &str| {
        json!({
            "title": "Review the diff", "agent_type": agent, "task": "Look for mistakes."
        })
    };
    let unknown = call(&companion, "start_agent", brief("Reviewer")).await;
    assert_eq!(unknown["isError"], true);
    let refused = text(&unknown);
    assert!(refused.starts_with("There is no agent `Reviewer`. There are: claude_code,"));
    assert!(!refused.contains("grok"), "{refused}");
    assert!(refused.ends_with(" The user's assistants: bot:u-12 (Reviewer)."), "{refused}");

    let brief = brief("bot:u-12");
    let began = said(call(&companion, "start_agent", brief).await);
    assert!(message(&began).starts_with("Starting. "), "{began}");
    let child = conversation::Entity::find()
        .filter(conversation::Column::ParentId.eq(host.parent))
        .one(&host.db.conn)
        .await
        .unwrap()
        .expect("its conversation");
    assert_eq!(began["session_id"], child.id);
    assert_eq!(child.title.as_deref(), Some("Review the diff"));
    assert_eq!(child.agent_type, "codex");
    assert_eq!(child.bot_uid.as_deref(), Some("u-12"));
    assert_eq!(child.agent_instance, Some(source.to_string()));

    let told = json!({ "session_id": child.id, "message": "The tests too." });
    let told = said(call(&companion, "tell_agent", told).await);
    assert!(message(&told).starts_with("Queued: "), "it isn't open yet: {told}");
    let agents = call(&companion, "list_agents", json!({})).await;
    assert_eq!(agents["isError"], false, "{agents}");
    let line = format!("Agents you started:\n  {} · Review the diff · codex · ", child.id);
    assert!(text(&agents).contains(&line), "{agents}");
    let stop = json!({ "session_id": child.id });
    let stopped = said(call(&companion, "stop_agent", stop).await);
    assert_eq!(message(&stopped), "It had not begun, and is gone.");
}

#[tokio::test]
async fn a_stranger_is_refused() {
    let host = Host::new().await;
    let refused = call(&host.companion("nope"), "list_agents", json!({})).await;
    assert_eq!(refused["isError"], true);
    assert_eq!(text(&refused), "This session has ended.");
}

fn question() -> Value {
    json!({ "questions": [{
        "question": "Which approach?", "header": "Approach", "multiSelect": false,
        "options": [
            { "label": "Incremental", "description": "" },
            { "label": "Rewrite", "description": "" }
        ]
    }] })
}

/// An answer counts as received once the companion wrote it out: nothing is
/// left to go to the agent as a message.
#[tokio::test]
async fn an_answer_goes_back_with_the_call_that_asked() {
    let host = Host::new().await;
    let id = pending_question_service::new_id();
    pending_question_service::ask(&host.db.conn, &id, host.parent, "[]".into(), None)
        .await
        .unwrap();
    let answered = host.collab.answered(&id, "{}".into(), "Rewrite".into());
    let message = answered.await.unwrap().expect("the first answer");
    *host.user.answer.lock().await = Some(AskAnswer::Answered {
        outcome: json!({
            "declined": false,
            "answers": [{ "question": "Which approach?", "header": "Approach",
                          "multi_select": false, "selected": ["Rewrite"] }]
        }),
        delivery_id: message.delivery_id,
    });
    assert_eq!(host.state_of(message.id).await, MessageState::Sending);

    let companion = host.companion("tok");
    let answer = call(&companion, "ask_user_question", question()).await;
    assert!(text(&answer).contains("Rewrite"), "{answer}");
    assert_eq!(host.state_of(message.id).await, MessageState::Delivered);

    // One the user hasn't answered in time comes later.
    *host.user.answer.lock().await = Some(AskAnswer::Waiting);
    let waiting = call(&companion, "ask_user_question", question()).await;
    assert!(text(&waiting).contains("has not answered yet"), "{waiting}");
}

/// A call the agent takes back says nothing more, and codeg hears that nobody
/// waits for the answer.
#[tokio::test]
async fn a_question_taken_back_is_not_waited_for() {
    let host = Host::new().await;
    let companion = host.companion("tok");
    let inflight = Arc::new(InflightCalls::new());
    let asks = started(
        &companion,
        inflight.clone(),
        "ask_user_question",
        question(),
    )
    .await;
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let written = stdout.clone();
    let asking = tokio::spawn(async move { relay(&written, asks).await });
    let soon = |count: fn(&User) -> &AtomicUsize| {
        let user = host.user.clone();
        async move {
            let until = async {
                while count(&user).load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), until)
                .await
                .expect("in time");
        }
    };
    soon(|user| &user.asked).await;

    let cancel = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#;
    dispatch_line(&companion, inflight, cancel).await;
    asking.await.unwrap().unwrap();
    assert!(stdout.lock().await.is_empty());
    soon(|user| &user.given_up).await;
}

/// What an agent writes to one that picks its messages up itself comes with the
/// next `check_user_feedback`, and is then delivered.
#[tokio::test]
async fn a_message_comes_with_check_user_feedback() {
    let host = Host::with(|db, _| testing::picks_up(&db.conn, "tok-conn")).await;
    let ui = testing::start_under(&host.db.conn, host.parent, "ui").await;
    host.give("ui", ui).await;

    let writer = host.companion("ui");
    let parent = host.parent;
    let telling = tokio::spawn(async move {
        let message = json!({ "session_id": parent, "message": "The API is up." });
        call(&writer, "tell_agent", message).await
    });
    let companion = host.companion("tok");
    let checking = async {
        loop {
            let checked = call(&companion, "check_user_feedback", json!({})).await;
            if checked["structuredContent"].get("agent_messages").is_some() {
                break checked;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let checked = tokio::time::timeout(Duration::from_secs(10), checking)
        .await
        .expect("it comes");
    assert!(text(&checked).contains("not from the user"), "{checked}");
    assert!(text(&checked).contains("The API is up."), "{checked}");
    let told = said(telling.await.unwrap());
    assert!(message(&told).starts_with("Delivered. "), "{told}");
}
