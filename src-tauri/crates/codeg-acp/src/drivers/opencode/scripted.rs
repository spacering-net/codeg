//! opencode driver: `scripted`. An OpenCode server that a test plays.
//!
//! [`ScriptedApi`] writes down every call and answers it from a script. An
//! answer is the JSON OpenCode would send, without the `{data: …}` around it,
//! so what a test scripts is read as the real thing is:
//!
//! ```ignore
//! let api = ScriptedApi::new();
//! api.fail("prompt", ApiError::Unclear("timed out".to_owned()));
//! let release = api.hold("interrupt");
//! // … what is tested …
//! assert_eq!(api.names(), ["prompt", "interrupt"]);
//! ```
//!
//! A call is named after its method. One that the script says nothing of is
//! answered as an idle server with nothing in it would, whose folder is a git
//! repository: empty lists, the session asked for, the message sent.
//!
//! [`ScriptedStarter`] starts such a server for a driver, and
//! [`ScriptedServer`] sends its events.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};

use super::client::{ApiError, ApiResult, OpenCodeApi};
use super::events::Inbound;
use super::server::{ServerHandle, ServerStarter, StartError, Started};
use super::types::{
    new_session_id, AgentInfo, CommandInfo, CommandInput, ConfigEntry, Delivery, Event, FormAnswer,
    FormInfo, GoalState, InboxInfo, JobInfo, LocationRef, McpServerConfig, McpServerInfo,
    MessageOrder, MessagePage, MessageQuery, ModelInfo, ModelRef, PermissionReply,
    PermissionRequest, PluginInfo, PromptInput, ProviderInfo, Revert, ServerInfo, SessionCreate,
    SessionInfo, ShellOutput, SkillInfo, VcsInfo,
};
use crate::acp::stderr_tail::StderrTail;
use crate::driver::process::LaunchSpec;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A call as it was made: its method, and its arguments by their names.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: &'static str,
    pub args: Value,
}

/// What is scripted for one call.
#[derive(Default)]
struct Step {
    /// It waits until the test lets it go on.
    held: Option<oneshot::Receiver<()>>,
    /// `None` is the default one.
    answer: Option<ApiResult<Value>>,
}

/// The API of a server a test plays (module docs).
#[derive(Default)]
pub struct ScriptedApi {
    calls: Mutex<Vec<Call>>,
    script: Mutex<HashMap<String, VecDeque<Step>>>,
    /// Notified with every call.
    called: Notify,
}

impl ScriptedApi {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer the next call of `name` that nothing is scripted for yet.
    pub fn answer(&self, name: &str, answer: Value) {
        self.push(name, Ok(answer));
    }

    /// The same, with an error.
    pub fn fail(&self, name: &str, error: ApiError) {
        self.push(name, Err(error));
    }

    /// Hold the next call of `name` that nothing is scripted for yet until the
    /// sender is used or dropped. The answer that is scripted next, before the
    /// call is made, is its own, whatever other calls come in meanwhile.
    #[must_use = "the call goes on once this is dropped"]
    pub fn hold(&self, name: &str) -> oneshot::Sender<()> {
        let (release, held) = oneshot::channel();
        let step = Step {
            held: Some(held),
            answer: None,
        };
        let mut script = lock(&self.script);
        script.entry(name.to_owned()).or_default().push_back(step);
        release
    }

    fn push(&self, name: &str, answer: ApiResult<Value>) {
        let mut script = lock(&self.script);
        let steps = script.entry(name.to_owned()).or_default();
        let answer = Some(answer);
        match steps.back_mut() {
            Some(step) if step.answer.is_none() => step.answer = answer,
            _ => steps.push_back(Step { held: None, answer }),
        }
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.calls).clone()
    }

    /// The methods called so far, in order.
    pub fn names(&self) -> Vec<&'static str> {
        lock(&self.calls).iter().map(|call| call.name).collect()
    }

    /// The arguments of every call of `name` so far.
    pub fn calls_of(&self, name: &str) -> Vec<Value> {
        lock(&self.calls)
            .iter()
            .filter(|call| call.name == name)
            .map(|call| call.args.clone())
            .collect()
    }

    /// The arguments of the `nth` call of `name`, counted from 1, once it was
    /// made.
    pub async fn called(&self, name: &str, nth: usize) -> Value {
        loop {
            let news = self.called.notified();
            tokio::pin!(news);
            // Before looking: a call made in between isn't missed.
            news.as_mut().enable();
            if let Some(args) = self.calls_of(name).into_iter().nth(nth.saturating_sub(1)) {
                return args;
            }
            news.await;
        }
    }

    /// Write the call down and answer it: as scripted, else with `default`.
    async fn call<T: DeserializeOwned>(
        &self,
        name: &'static str,
        args: Value,
        default: Value,
    ) -> ApiResult<T> {
        let step = lock(&self.script)
            .get_mut(name)
            .and_then(VecDeque::pop_front)
            .unwrap_or_default();
        lock(&self.calls).push(Call { name, args });
        self.called.notify_waiters();
        if let Some(held) = step.held {
            // Dropped is let go, too.
            let _ = held.await;
        }
        let answer = step.answer.unwrap_or(Ok(default))?;
        serde_json::from_value(answer).map_err(|error| {
            ApiError::Unreadable(format!("the script's answer to {name}: {error}"))
        })
    }
}

/// A session as an idle server has it.
fn session(id: &str) -> Value {
    json!({
        "id": id,
        "location": { "directory": "/project" },
        "time": { "created": 1, "updated": 1 },
    })
}

#[async_trait]
impl OpenCodeApi for ScriptedApi {
    async fn info(&self) -> ApiResult<ServerInfo> {
        let info = json!({ "version": "2.6.7", "pid": 1 });
        self.call("info", json!({}), info).await
    }

    async fn project(&self, at: &LocationRef) -> ApiResult<String> {
        self.call("project", json!({ "at": at }), json!("project")).await
    }

    async fn plugins(&self, at: &LocationRef) -> ApiResult<Vec<PluginInfo>> {
        let loaded = json!([{ "id": "opencode.goal", "state": { "status": "active" } }]);
        self.call("plugins", json!({ "at": at }), loaded).await
    }

    async fn config(&self, at: &LocationRef) -> ApiResult<Vec<ConfigEntry>> {
        self.call("config", json!({ "at": at }), json!([])).await
    }

    async fn vcs(&self, at: &LocationRef) -> ApiResult<VcsInfo> {
        let git = json!({ "provider": "git", "branch": {} });
        self.call("vcs", json!({ "at": at }), git).await
    }

    async fn models(&self, at: &LocationRef) -> ApiResult<Vec<ModelInfo>> {
        self.call("models", json!({ "at": at }), json!([])).await
    }

    async fn default_model(&self, at: &LocationRef) -> ApiResult<Option<ModelInfo>> {
        self.call("default_model", json!({ "at": at }), Value::Null)
            .await
    }

    async fn providers(&self, at: &LocationRef) -> ApiResult<Vec<ProviderInfo>> {
        self.call("providers", json!({ "at": at }), json!([])).await
    }

    async fn agents(&self, at: &LocationRef) -> ApiResult<Vec<AgentInfo>> {
        self.call("agents", json!({ "at": at }), json!([])).await
    }

    async fn commands(&self, at: &LocationRef) -> ApiResult<Vec<CommandInfo>> {
        self.call("commands", json!({ "at": at }), json!([])).await
    }

    async fn skills(&self, at: &LocationRef) -> ApiResult<Vec<SkillInfo>> {
        self.call("skills", json!({ "at": at }), json!([])).await
    }

    async fn mcp_servers(&self, at: &LocationRef) -> ApiResult<Vec<McpServerInfo>> {
        self.call("mcp_servers", json!({ "at": at }), json!([]))
            .await
    }

    async fn add_mcp_server(
        &self,
        at: &LocationRef,
        name: &str,
        config: &McpServerConfig,
    ) -> ApiResult<()> {
        let args = json!({ "at": at, "name": name, "config": config });
        self.call("add_mcp_server", args, Value::Null).await
    }

    async fn create_session(&self, session: &SessionCreate) -> ApiResult<SessionInfo> {
        let mut created = json!(session);
        if session.location.is_none() {
            created["location"] = json!({ "directory": "/project" });
        }
        let args = json!({ "session": session });
        self.call("create_session", args, created).await
    }

    async fn session(&self, id: &str) -> ApiResult<SessionInfo> {
        self.call("session", json!({ "session": id }), session(id))
            .await
    }

    async fn child_sessions(&self, session: &str) -> ApiResult<Vec<SessionInfo>> {
        self.call("child_sessions", json!({ "session": session }), json!([]))
            .await
    }

    async fn active_sessions(&self) -> ApiResult<Vec<String>> {
        self.call("active_sessions", json!({}), json!([])).await
    }

    async fn rename_session(&self, session: &str, title: &str) -> ApiResult<()> {
        let args = json!({ "session": session, "title": title });
        self.call("rename_session", args, Value::Null).await
    }

    async fn delete_session(&self, session: &str) -> ApiResult<()> {
        self.call("delete_session", json!({ "session": session }), Value::Null)
            .await
    }

    async fn select_agent(&self, session: &str, agent: &str) -> ApiResult<()> {
        let args = json!({ "session": session, "agent": agent });
        self.call("select_agent", args, Value::Null).await
    }

    async fn select_model(&self, session: &str, model: &ModelRef) -> ApiResult<()> {
        let args = json!({ "session": session, "model": model });
        self.call("select_model", args, Value::Null).await
    }

    async fn set_instructions(&self, session: &str, key: &str, text: &str) -> ApiResult<()> {
        let args = json!({ "session": session, "key": key, "text": text });
        self.call("set_instructions", args, Value::Null).await
    }

    async fn fork_session(&self, id: &str, before: Option<&str>) -> ApiResult<SessionInfo> {
        let args = json!({ "session": id, "before": before });
        self.call("fork_session", args, session(&new_session_id()))
            .await
    }

    async fn messages(&self, session: &str, query: &MessageQuery) -> ApiResult<MessagePage> {
        let args = json!({
            "session": session,
            "newest_first": query.order == MessageOrder::NewestFirst,
            "limit": query.limit,
            "cursor": query.cursor,
        });
        self.call("messages", args, json!({ "data": [] })).await
    }

    async fn last_seq(&self, session: &str) -> ApiResult<Option<u64>> {
        self.call("last_seq", json!({ "session": session }), Value::Null)
            .await
    }

    async fn prompt(&self, session: &str, prompt: &PromptInput) -> ApiResult<InboxInfo> {
        let queued = json!({
            "id": prompt.id,
            "sessionID": session,
            "type": "user",
            "delivery": prompt.delivery,
            "payload": { "text": prompt.text },
        });
        let args = json!({ "session": session, "prompt": prompt });
        self.call("prompt", args, queued).await
    }

    async fn command(&self, session: &str, command: &CommandInput) -> ApiResult<()> {
        let args = json!({ "session": session, "command": command });
        self.call("command", args, Value::Null).await
    }

    async fn compact(&self, session: &str, id: &str, delivery: Delivery) -> ApiResult<InboxInfo> {
        let queued = json!({
            "id": id,
            "sessionID": session,
            "type": "compaction",
            "delivery": delivery,
            "payload": {},
        });
        let args = json!({ "session": session, "id": id, "delivery": delivery });
        self.call("compact", args, queued).await
    }

    async fn interrupt(&self, session: &str) -> ApiResult<bool> {
        self.call("interrupt", json!({ "session": session }), json!(false))
            .await
    }

    async fn background(&self, session: &str) -> ApiResult<()> {
        self.call("background", json!({ "session": session }), Value::Null)
            .await
    }

    async fn inbox(&self, session: &str) -> ApiResult<Vec<InboxInfo>> {
        self.call("inbox", json!({ "session": session }), json!([]))
            .await
    }

    async fn cancel_inbox(&self, session: &str, id: &str) -> ApiResult<()> {
        let args = json!({ "session": session, "id": id });
        self.call("cancel_inbox", args, Value::Null).await
    }

    async fn set_delivery(&self, session: &str, id: &str, delivery: Delivery) -> ApiResult<()> {
        let args = json!({ "session": session, "id": id, "delivery": delivery });
        self.call("set_delivery", args, Value::Null).await
    }

    async fn stage_revert(&self, session: &str, message: &str, files: bool) -> ApiResult<Revert> {
        let args = json!({ "session": session, "message": message, "files": files });
        let mut staged = json!({ "messageID": message });
        if files {
            staged["snapshot"] = json!("tree");
        }
        self.call("stage_revert", args, staged).await
    }

    async fn commit_revert(&self, session: &str) -> ApiResult<()> {
        self.call("commit_revert", json!({ "session": session }), Value::Null)
            .await
    }

    async fn clear_revert(&self, session: &str) -> ApiResult<()> {
        self.call("clear_revert", json!({ "session": session }), Value::Null)
            .await
    }

    async fn permissions(&self, at: &LocationRef) -> ApiResult<Vec<PermissionRequest>> {
        self.call("permissions", json!({ "at": at }), json!([]))
            .await
    }

    async fn reply_permission(
        &self,
        session: &str,
        request: &str,
        reply: PermissionReply,
        message: Option<&str>,
    ) -> ApiResult<()> {
        let args = json!({
            "session": session, "request": request, "reply": reply, "message": message,
        });
        self.call("reply_permission", args, Value::Null).await
    }

    async fn forms(&self, at: &LocationRef) -> ApiResult<Vec<FormInfo>> {
        self.call("forms", json!({ "at": at }), json!([])).await
    }

    async fn reply_form(
        &self,
        at: &LocationRef,
        session: &str,
        form: &str,
        answer: &FormAnswer,
    ) -> ApiResult<()> {
        let args = json!({ "at": at, "session": session, "form": form, "answer": answer });
        self.call("reply_form", args, Value::Null).await
    }

    async fn cancel_form(
        &self,
        at: &LocationRef,
        session: &str,
        form: &str,
        message: Option<&str>,
    ) -> ApiResult<()> {
        let args = json!({ "at": at, "session": session, "form": form, "message": message });
        self.call("cancel_form", args, Value::Null).await
    }

    async fn jobs(&self, session: &str) -> ApiResult<Vec<JobInfo>> {
        self.call("jobs", json!({ "session": session }), json!([]))
            .await
    }

    async fn cancel_job(&self, job: &str, quiet: bool) -> ApiResult<()> {
        let args = json!({ "job": job, "quiet": quiet });
        self.call("cancel_job", args, Value::Null).await
    }

    async fn shell_output(
        &self,
        at: &LocationRef,
        shell: &str,
        cursor: u64,
    ) -> ApiResult<ShellOutput> {
        let args = json!({ "at": at, "shell": shell, "cursor": cursor });
        let nothing = json!({ "output": "", "cursor": cursor, "size": cursor });
        self.call("shell_output", args, nothing).await
    }

    async fn goal(&self, at: &LocationRef, session: &str) -> ApiResult<Option<GoalState>> {
        self.call("goal", json!({ "at": at, "session": session }), Value::Null)
            .await
    }

    async fn generate_text(&self, prompt: &str, model: Option<&ModelRef>) -> ApiResult<String> {
        let args = json!({ "prompt": prompt, "model": model });
        self.call("generate_text", args, json!("")).await
    }
}

/// A server a [`ScriptedStarter`] started.
#[derive(Default)]
pub struct ScriptedServer {
    pub api: Arc<ScriptedApi>,
    state: Mutex<ServerState>,
}

#[derive(Default)]
struct ServerState {
    launches: Vec<LaunchSpec>,
    refuse: Option<StartError>,
    /// To the connection that started it last.
    events: Option<mpsc::UnboundedSender<Inbound>>,
    followed: Vec<(String, LocationRef)>,
    stopped: usize,
    killed: usize,
}

impl ScriptedServer {
    /// Tell the driver of `inbound`; `false` when it doesn't listen, or hasn't
    /// started the server.
    pub fn say(&self, inbound: Inbound) -> bool {
        lock(&self.state)
            .events
            .as_ref()
            .is_some_and(|events| events.send(inbound).is_ok())
    }

    /// Send the event `frame`, as OpenCode's stream has it.
    ///
    /// # Panics
    ///
    /// When `frame` is no event.
    pub fn event(&self, frame: Value) -> bool {
        let event = Event::read(frame).expect("an event has a type");
        self.say(Inbound::Event(Box::new(event)))
    }

    /// The next start fails so.
    pub fn refuse(&self, error: StartError) {
        lock(&self.state).refuse = Some(error);
    }

    /// Every launch so far.
    pub fn launches(&self) -> Vec<LaunchSpec> {
        lock(&self.state).launches.clone()
    }

    /// The sessions followed now, with their folders.
    pub fn followed(&self) -> Vec<(String, LocationRef)> {
        lock(&self.state).followed.clone()
    }

    /// How often it was stopped, and killed.
    pub fn ended(&self) -> (usize, usize) {
        let state = lock(&self.state);
        (state.stopped, state.killed)
    }
}

#[async_trait]
impl ServerHandle for ScriptedServer {
    fn follow(&self, session: &str, at: &LocationRef) {
        let mut state = lock(&self.state);
        state.followed.retain(|(followed, _)| followed != session);
        state.followed.push((session.to_owned(), at.clone()));
    }

    fn unfollow(&self, session: &str) {
        lock(&self.state)
            .followed
            .retain(|(followed, _)| followed != session);
    }

    async fn stop(&self) {
        lock(&self.state).stopped += 1;
    }

    fn kill(&self) {
        lock(&self.state).killed += 1;
    }
}

/// Starts the one [`ScriptedServer`], as often as it is asked to.
#[derive(Default)]
pub struct ScriptedStarter {
    pub server: Arc<ScriptedServer>,
}

impl ScriptedStarter {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ServerStarter for ScriptedStarter {
    async fn start(&self, launch: &LaunchSpec) -> Result<Started, StartError> {
        let (events, inbound) = mpsc::unbounded_channel();
        {
            let mut state = lock(&self.server.state);
            state.launches.push(launch.clone());
            if let Some(error) = state.refuse.take() {
                return Err(error);
            }
            state.events = Some(events);
        }
        Ok(Started {
            api: Arc::clone(&self.server.api) as Arc<dyn OpenCodeApi>,
            inbound,
            server: Arc::clone(&self.server) as Arc<dyn ServerHandle>,
            version: "2.6.7".to_owned(),
            stderr: Arc::new(StderrTail::default()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::opencode::types::EventBody;

    fn hello() -> PromptInput {
        PromptInput {
            id: "msg_1".to_owned(),
            text: "hello".to_owned(),
            files: Vec::new(),
            skills: Vec::new(),
            metadata: None,
            delivery: Delivery::Steer,
        }
    }

    #[tokio::test]
    async fn a_call_is_answered_from_the_script_and_written_down() {
        let api = ScriptedApi::new();
        api.fail("prompt", ApiError::Unclear("timed out".to_owned()));

        let lost = api.prompt("ses_a", &hello()).await;
        assert_eq!(lost, Err(ApiError::Unclear("timed out".to_owned())));
        let queued = api.prompt("ses_a", &hello()).await.unwrap();
        assert_eq!((queued.id.as_str(), queued.item.text()), ("msg_1", Some("hello")));

        api.answer("interrupt", json!(true));
        assert_eq!(api.interrupt("ses_a").await, Ok(true));
        assert_eq!(api.interrupt("ses_a").await, Ok(false));

        assert_eq!(api.names(), ["prompt", "prompt", "interrupt", "interrupt"]);
        assert_eq!(
            api.calls_of("prompt")[0],
            json!({
                "session": "ses_a",
                "prompt": { "id": "msg_1", "text": "hello", "delivery": "steer" },
            })
        );
    }

    #[tokio::test]
    async fn every_call_the_script_leaves_out_has_an_answer() {
        let (api, at) = (ScriptedApi::new(), LocationRef::new("/project"));
        let model = ModelRef::parse("p/m").unwrap();
        let create = SessionCreate {
            id: "ses_1".to_owned(),
            model: Some(model.clone()),
            ..SessionCreate::default()
        };
        let command = CommandInput {
            name: "goal".to_owned(),
            text: "pause".to_owned(),
            files: Vec::new(),
            delivery: Delivery::Steer,
        };
        let config = McpServerConfig::Local {
            command: Vec::new(),
            environment: Default::default(),
            codemode: false,
            timeout: None,
        };
        let (reply, answer) = (PermissionReply::Once, FormAnswer::default());

        assert_eq!(api.info().await.unwrap().version, "2.6.7");
        assert_eq!(api.project(&at).await.unwrap(), "project");
        assert_eq!(api.plugins(&at).await.unwrap().len(), 1);
        api.config(&at).await.unwrap();
        api.vcs(&at).await.unwrap();
        api.models(&at).await.unwrap();
        api.default_model(&at).await.unwrap();
        api.providers(&at).await.unwrap();
        api.agents(&at).await.unwrap();
        api.commands(&at).await.unwrap();
        api.skills(&at).await.unwrap();
        api.mcp_servers(&at).await.unwrap();
        api.add_mcp_server(&at, "x", &config).await.unwrap();
        let created = api.create_session(&create).await.unwrap();
        assert_eq!((created.id.as_str(), created.model), ("ses_1", Some(model.clone())));
        assert_eq!(api.session("ses_1").await.unwrap().id, "ses_1");
        api.child_sessions("ses_1").await.unwrap();
        api.active_sessions().await.unwrap();
        api.rename_session("ses_1", "Title").await.unwrap();
        api.select_agent("ses_1", "plan").await.unwrap();
        api.select_model("ses_1", &model).await.unwrap();
        api.set_instructions("ses_1", "codeg", "text").await.unwrap();
        api.fork_session("ses_1", None).await.unwrap();
        api.messages("ses_1", &MessageQuery::default()).await.unwrap();
        api.last_seq("ses_1").await.unwrap();
        api.prompt("ses_1", &hello()).await.unwrap();
        api.command("ses_1", &command).await.unwrap();
        let steer = Delivery::Steer;
        api.compact("ses_1", "msg_2", steer).await.unwrap();
        api.interrupt("ses_1").await.unwrap();
        api.background("ses_1").await.unwrap();
        api.inbox("ses_1").await.unwrap();
        api.cancel_inbox("ses_1", "msg_1").await.unwrap();
        api.set_delivery("ses_1", "msg_1", steer).await.unwrap();
        let staged = api.stage_revert("ses_1", "msg_1", true).await.unwrap();
        assert!(staged.snapshot.is_some());
        api.commit_revert("ses_1").await.unwrap();
        api.clear_revert("ses_1").await.unwrap();
        api.permissions(&at).await.unwrap();
        api.reply_permission("ses_1", "per_1", reply, None).await.unwrap();
        api.forms(&at).await.unwrap();
        api.reply_form(&at, "ses_1", "frm_1", &answer).await.unwrap();
        api.cancel_form(&at, "ses_1", "frm_1", None).await.unwrap();
        api.jobs("ses_1").await.unwrap();
        api.cancel_job("job_1", true).await.unwrap();
        api.shell_output(&at, "sh_1", 0).await.unwrap();
        api.goal(&at, "ses_1").await.unwrap();
        api.generate_text("Say hi", None).await.unwrap();
        api.delete_session("ses_1").await.unwrap();
    }

    #[tokio::test]
    async fn a_held_call_waits_until_it_is_let_go_and_keeps_its_answer() {
        let api = Arc::new(ScriptedApi::new());
        let release = api.hold("interrupt");
        api.answer("interrupt", json!(true));

        let stopping = tokio::spawn({
            let api = Arc::clone(&api);
            async move { api.interrupt("ses_a").await }
        });
        assert_eq!(api.called("interrupt", 1).await, json!({ "session": "ses_a" }));
        assert!(!stopping.is_finished());
        assert_eq!(api.interrupt("ses_b").await, Ok(false), "the answer is another call's");
        release.send(()).unwrap();
        assert_eq!(stopping.await.unwrap(), Ok(true));
    }

    #[tokio::test]
    async fn a_started_server_says_what_the_test_says() {
        let starter = ScriptedStarter::new();
        let server = Arc::clone(&starter.server);
        let gone = json!({ "id": "evt_1", "type": "session.deleted", "data": {} });
        assert!(!server.event(gone.clone()), "nobody listens yet");

        server.refuse(StartError::TimedOut);
        let launch = LaunchSpec::new("opencode");
        assert!(matches!(starter.start(&launch).await, Err(StartError::TimedOut)));

        let mut started = starter.start(&launch).await.unwrap();
        assert!(server.event(gone));
        let Some(Inbound::Event(event)) = started.inbound.recv().await else {
            panic!("no event");
        };
        assert_eq!(event.body, EventBody::Deleted);

        let at = LocationRef::new("/project");
        started.server.follow("ses_a", &at);
        started.server.follow("ses_b", &at);
        started.server.unfollow("ses_a");
        started.server.stop().await;
        assert_eq!(server.followed(), [("ses_b".to_owned(), at)]);
        assert_eq!((server.launches().len(), server.ended()), (2, (1, 0)));
    }
}
