//! opencode driver: `client`. What the driver asks of its OpenCode server.
//!
//! [`OpenCodeApi`] is everything the driver calls, one method per route.
//! [`Client`] sends it over HTTP; in tests `scripted::ScriptedApi` plays the
//! server.
//!
//! What every implementation keeps to:
//!
//! - A call returns when OpenCode has answered it. What it leads to comes as
//!   events, and may come before the answer does.
//! - [`create_session`] and [`prompt`] are sent again by themselves when their
//!   answer got lost: they carry an id of Codeg's, and OpenCode (2.6.6 and
//!   later) does each once. No other call is; it ends as [`ApiError::Unclear`],
//!   and the caller finds out what became of it.
//! - While OpenCode still loads a folder it answers 503, and the call waits.
//! - Loopback only, never through a proxy. No error and no log line holds the
//!   server's password, a key of the user's configuration, a message or a form's
//!   answer.
//!
//! [`create_session`]: OpenCodeApi::create_session
//! [`prompt`]: OpenCodeApi::prompt

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use reqwest::Method;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::Instant;
use urlencoding::encode;

use super::events::{Feed, Frames};
use super::types::{
    log_synced, readable, AgentInfo, CommandInfo, CommandInput, ConfigEntry, Delivery, FormAnswer,
    FormInfo, GoalState, InboxInfo, JobInfo, LocationRef, McpServerConfig, McpServerInfo,
    MessageOrder, MessagePage, MessageQuery, ModelInfo, ModelRef, PermissionReply,
    PermissionRequest, PluginInfo, PromptInput, ProviderInfo, Revert, ServerInfo, SessionCreate,
    SessionInfo, ShellOutput, SkillInfo, VcsInfo, GLOBAL_SESSION,
};
use crate::acp::stderr_tail::sanitize_diagnostic;
use crate::runtime_store::error_chain;

/// The user name OpenCode's server takes with its password.
pub const SERVER_USER: &str = "opencode";

/// What became of a call.
pub type ApiResult<T> = Result<T, ApiError>;

/// Why a call has no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// OpenCode said no.
    #[error("{message}")]
    Refused {
        /// The HTTP status.
        status: u16,
        tag: ErrorTag,
        /// OpenCode's words.
        message: String,
    },
    /// It never got to OpenCode: its server is gone.
    #[error("OpenCode's server can't be reached: {0}")]
    NotSent(String),
    /// It was sent and no answer came. OpenCode may have done it.
    #[error("OpenCode did not answer: {0}")]
    Unclear(String),
    /// OpenCode did it, and answered something Codeg can't read.
    #[error("OpenCode's answer can't be read: {0}")]
    Unreadable(String),
}

impl ApiError {
    /// What a refusal's body says: `{_tag, message, …}`. A credential in its
    /// words is masked.
    pub fn refused(status: u16, body: &str) -> Self {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Body {
            #[serde(rename = "_tag")]
            tag: String,
            message: String,
            /// The part of the request its schema doesn't take.
            kind: Option<String>,
        }
        let read: Body = serde_json::from_str(body).unwrap_or_default();
        let message = match (read.message.trim(), &read.kind) {
            ("", _) => format!("OpenCode answered HTTP {status}"),
            // The schema's words quote what was sent: only where stays.
            (message, Some(kind)) => {
                let places = message.lines().map(str::trim);
                let places: Vec<&str> = places.filter(|line| line.starts_with("at [")).collect();
                let place = format!("{kind} {}", places.join(", "));
                format!("OpenCode doesn't take this request ({})", place.trim_end())
            }
            (message, None) => sanitize_diagnostic(message),
        };
        Self::Refused {
            status,
            tag: ErrorTag::of(&read.tag),
            message,
        }
    }

    /// OpenCode's name for the refusal.
    pub fn tag(&self) -> Option<ErrorTag> {
        match self {
            Self::Refused { tag, .. } => Some(*tag),
            _ => None,
        }
    }

    /// Whether it is certain that OpenCode did nothing. An error of its own in
    /// the middle of the work (a 500) isn't.
    pub fn did_nothing(&self) -> bool {
        match self {
            Self::Refused { status, .. } => *status < 500 || *status == 503,
            Self::NotSent(_) => true,
            Self::Unclear(_) | Self::Unreadable(_) => false,
        }
    }
}

/// `_tag` of a refusal, for those the driver tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorTag {
    SessionNotFound,
    /// The session holds no such message.
    MessageNotFound,
    /// Answered already, here or elsewhere, or its call was stopped.
    PermissionNotFound,
    FormNotFound,
    FormAlreadySettled,
    /// An answer the form doesn't take: it still waits.
    FormInvalidAnswer,
    CommandNotFound,
    /// The command ran and failed: its message is the reply.
    CommandExecution,
    ModelNotFound,
    /// Not while the session runs.
    SessionBusy,
    /// The id is taken by another message.
    Conflict,
    InvalidRequest,
    ServiceUnavailable,
    /// Any other, or none.
    Other,
}

impl ErrorTag {
    pub fn of(tag: &str) -> Self {
        match tag {
            "SessionNotFoundError" => Self::SessionNotFound,
            "MessageNotFoundError" => Self::MessageNotFound,
            "PermissionNotFoundError" => Self::PermissionNotFound,
            "FormNotFoundError" => Self::FormNotFound,
            "FormAlreadySettledError" => Self::FormAlreadySettled,
            "FormInvalidAnswerError" => Self::FormInvalidAnswer,
            "CommandNotFoundError" => Self::CommandNotFound,
            "CommandExecutionError" => Self::CommandExecution,
            "ModelNotFoundError" => Self::ModelNotFound,
            "SessionBusyError" => Self::SessionBusy,
            "ConflictError" => Self::Conflict,
            "InvalidRequestError" => Self::InvalidRequest,
            "ServiceUnavailableError" => Self::ServiceUnavailable,
            _ => Self::Other,
        }
    }
}

/// Everything the driver asks of its server (module docs). `session` is a
/// session's id. A call with an `at` is answered for that folder: a session's
/// own ([`SessionInfo::location`]), which needn't be the one the server was
/// started in.
#[async_trait]
pub trait OpenCodeApi: Send + Sync {
    // -- the server and its folders

    /// `GET /api/info`. It names the user's computer, too: not for a log.
    async fn info(&self) -> ApiResult<ServerInfo>;

    /// `GET /api/location`: the id of the project the folder is in, which its
    /// worktrees share, or [`GLOBAL_PROJECT`].
    ///
    /// [`GLOBAL_PROJECT`]: super::types::GLOBAL_PROJECT
    async fn project(&self, at: &LocationRef) -> ApiResult<String>;

    /// `GET /api/plugin`. Empty until the folder's plugins are loaded, and
    /// nothing else waits for them: until then its models, agents and commands
    /// aren't all there.
    async fn plugins(&self, at: &LocationRef) -> ApiResult<Vec<PluginInfo>>;

    /// `GET /api/config`: what the folder's configuration is made of, from the
    /// lowest to the highest priority ([`keeps_snapshots`] reads it).
    ///
    /// [`keeps_snapshots`]: super::keeps_snapshots
    async fn config(&self, at: &LocationRef) -> ApiResult<Vec<ConfigEntry>>;

    /// `GET /api/vcs`. Git is a plugin: until the folder's are loaded a
    /// repository looks like any other folder.
    async fn vcs(&self, at: &LocationRef) -> ApiResult<VcsInfo>;

    /// `GET /api/model`.
    async fn models(&self, at: &LocationRef) -> ApiResult<Vec<ModelInfo>>;

    /// `GET /api/model/default`: what a session without a model runs on.
    async fn default_model(&self, at: &LocationRef) -> ApiResult<Option<ModelInfo>>;

    /// `GET /api/provider`: those with something to offer.
    async fn providers(&self, at: &LocationRef) -> ApiResult<Vec<ProviderInfo>>;

    /// `GET /api/agent`, a new session's first.
    async fn agents(&self, at: &LocationRef) -> ApiResult<Vec<AgentInfo>>;

    /// `GET /api/command`.
    async fn commands(&self, at: &LocationRef) -> ApiResult<Vec<CommandInfo>>;

    /// `GET /api/skill`.
    async fn skills(&self, at: &LocationRef) -> ApiResult<Vec<SkillInfo>>;

    /// `GET /api/mcp`.
    async fn mcp_servers(&self, at: &LocationRef) -> ApiResult<Vec<McpServerInfo>>;

    /// `PUT /api/experimental/mcp/:server`: add a server to the folder, for as
    /// long as its services run (`location.shutdown` drops it). It takes the
    /// place of one with the same name. The answer comes while it still starts:
    /// [`mcp_servers`](Self::mcp_servers) says when its tools are there.
    async fn add_mcp_server(
        &self,
        at: &LocationRef,
        name: &str,
        config: &McpServerConfig,
    ) -> ApiResult<()>;

    // -- sessions

    /// `POST /api/session`. With an id OpenCode has, that session as it is.
    async fn create_session(&self, session: &SessionCreate) -> ApiResult<SessionInfo>;

    /// `GET /api/session/:id`.
    async fn session(&self, session: &str) -> ApiResult<SessionInfo>;

    /// `GET /api/session?parentID=`: its sub-agents' sessions, newest first.
    async fn child_sessions(&self, session: &str) -> ApiResult<Vec<SessionInfo>>;

    /// `GET /api/session/active`: the sessions this server is running now.
    async fn active_sessions(&self) -> ApiResult<Vec<String>>;

    /// `PATCH /api/session/:id`.
    async fn rename_session(&self, session: &str, title: &str) -> ApiResult<()>;

    /// `DELETE /api/session/:id`.
    async fn delete_session(&self, session: &str) -> ApiResult<()>;

    /// `POST …/agent`, from the next model call on.
    async fn select_agent(&self, session: &str, agent: &str) -> ApiResult<()>;

    /// `POST …/model`, from the next model call on. The variant is the effort.
    async fn select_model(&self, session: &str, model: &ModelRef) -> ApiResult<()>;

    /// `PUT /api/experimental/session/:id/instructions/entries/:key`: text the
    /// model always has, also after a compaction.
    async fn set_instructions(&self, session: &str, key: &str, text: &str) -> ApiResult<()>;

    /// `POST …/fork`: a new session with the messages up to `before`, without
    /// it; with all of them when `None`.
    async fn fork_session(&self, session: &str, before: Option<&str>) -> ApiResult<SessionInfo>;

    // -- what a session holds

    /// `GET …/message`: one page.
    async fn messages(&self, session: &str, query: &MessageQuery) -> ApiResult<MessagePage>;

    /// `GET /api/experimental/session/:id/log`, asked for its end alone: the
    /// place of the session's latest event ([`Durable::seq`]), `None` before its
    /// first. One that wasn't seen was missed, and what it said is in the
    /// [`messages`](Self::messages) only: OpenCode doesn't keep its events.
    ///
    /// [`Durable::seq`]: super::types::Durable::seq
    async fn last_seq(&self, session: &str) -> ApiResult<Option<u64>>;

    // -- sending

    /// `POST …/prompt`, a steer too ([`Delivery::Steer`]). It is in the inbox
    /// then, and starts an execution when the session is idle. With an id the
    /// session has, that message as it is, and nothing starts.
    async fn prompt(&self, session: &str, prompt: &PromptInput) -> ApiResult<InboxInfo>;

    /// `POST …/command`. Ends when the command has: what it sends, if anything,
    /// was enqueued by then.
    async fn command(&self, session: &str, command: &CommandInput) -> ApiResult<()>;

    /// `POST …/compact`. A compaction that waits already is joined, and its item
    /// comes back: go by the id of the answer, which is `id` only for a new one.
    /// Asking again after a lost answer may queue a second one, or be refused
    /// (`Conflict`) when `id` is done. What became of it is in the events
    /// (`inbox.enqueued`, `compaction.*`) or in the messages.
    async fn compact(&self, session: &str, id: &str, delivery: Delivery) -> ApiResult<InboxInfo>;

    /// `POST …/interrupt`: whether there was an execution to stop. Its end
    /// comes as an event. What waits in the inbox stays there.
    async fn interrupt(&self, session: &str) -> ApiResult<bool>;

    /// `POST …/background`: the commands and sub-agents the session waits for
    /// go on in the background, and it goes on without them.
    async fn background(&self, session: &str) -> ApiResult<()>;

    /// `GET …/inbox`: what was sent and isn't delivered yet.
    async fn inbox(&self, session: &str) -> ApiResult<Vec<InboxInfo>>;

    /// `DELETE …/inbox/:id`. Nothing happens for an item that isn't there any
    /// more: whether it was cancelled or delivered, an event says.
    async fn cancel_inbox(&self, session: &str, id: &str) -> ApiResult<()>;

    /// `PATCH …/inbox/:id`.
    async fn set_delivery(&self, session: &str, id: &str, delivery: Delivery) -> ApiResult<()>;

    // -- rewinding

    /// `POST …/revert/stage`: hide `message` and everything after it, and with
    /// `files` put back what the agent changed since. Refused while the session
    /// runs. In a folder without snapshots ([`keeps_snapshots`]) no file comes
    /// back, which shows only in the answer: it has no [`Revert::snapshot`].
    /// Clear it then, since committing would take the messages alone.
    ///
    /// [`keeps_snapshots`]: super::keeps_snapshots
    async fn stage_revert(&self, session: &str, message: &str, files: bool) -> ApiResult<Revert>;

    /// `POST …/revert/commit`: delete what is hidden. The next prompt does it
    /// too.
    async fn commit_revert(&self, session: &str) -> ApiResult<()>;

    /// `DELETE …/revert`: show it again, the files as they were.
    async fn clear_revert(&self, session: &str) -> ApiResult<()>;

    // -- requests

    /// `GET /api/permission/request`: what waits for an answer in the folder,
    /// in any session of this server.
    async fn permissions(&self, at: &LocationRef) -> ApiResult<Vec<PermissionRequest>>;

    /// `POST …/permission/:id/reply`. A rejection with a `message` is told to
    /// the agent, which goes on; one without ends the execution as an interrupt
    /// does.
    async fn reply_permission(
        &self,
        session: &str,
        request: &str,
        reply: PermissionReply,
        message: Option<&str>,
    ) -> ApiResult<()>;

    /// `GET /api/form`: the questions and forms that wait in the folder, also
    /// those of its MCP servers ([`GLOBAL_SESSION`]).
    ///
    /// [`GLOBAL_SESSION`]: super::types::GLOBAL_SESSION
    async fn forms(&self, at: &LocationRef) -> ApiResult<Vec<FormInfo>>;

    /// `POST /api/session/:session/form/:id/reply`. `session` is the form's; an
    /// MCP server's is found by its folder.
    async fn reply_form(
        &self,
        at: &LocationRef,
        session: &str,
        form: &str,
        answer: &FormAnswer,
    ) -> ApiResult<()>;

    /// `DELETE /api/session/:session/form/:id`; `message` tells the one who
    /// asked why.
    async fn cancel_form(
        &self,
        at: &LocationRef,
        session: &str,
        form: &str,
        message: Option<&str>,
    ) -> ApiResult<()>;

    // -- background work

    /// `GET /api/experimental/job`: the background jobs of the session and of
    /// its sub-agents that run, or whose end the agent hasn't read.
    async fn jobs(&self, session: &str) -> ApiResult<Vec<JobInfo>>;

    /// `POST /api/experimental/job/:id/cancel`. The agent is told, unless
    /// `quiet`. Nothing happens for a job that has ended.
    async fn cancel_job(&self, job: &str, quiet: bool) -> ApiResult<()>;

    /// `GET /api/shell/:id/output`: what the shell wrote from byte `cursor` on,
    /// a page of it.
    async fn shell_output(
        &self,
        at: &LocationRef,
        shell: &str,
        cursor: u64,
    ) -> ApiResult<ShellOutput>;

    // -- the goal, and a text without a session

    /// The goal plugin's `get`, refused (400) until the server has loaded the
    /// folder. Pausing, resuming and clearing it are [`command`](Self::command)s.
    async fn goal(&self, at: &LocationRef, session: &str) -> ApiResult<Option<GoalState>>;

    /// `POST /api/experimental/generate/text`: one answer of a model, with no
    /// tools and nothing kept. `None` is the default model of OpenCode's global
    /// configuration, whose folder it is answered for. While the server starts
    /// it doesn't wait for that folder's models: for half a second there is no
    /// model at all (503), or not the one asked for (`ModelNotFound`).
    async fn generate_text(&self, prompt: &str, model: Option<&ModelRef>) -> ApiResult<String>;
}

/// How long the answer to a call may take: what OpenCode has at hand or in its
/// database, …
const QUICK: Duration = Duration::from_secs(30);
/// … what it answers for a folder, whose configuration it may have to load
/// first, …
const FOLDER: Duration = Duration::from_secs(60);
/// … what puts files back, …
const FILES: Duration = Duration::from_secs(5 * 60);
/// … what a model writes, …
const MODEL: Duration = Duration::from_secs(3 * 60);
/// … and a command, which may run programs before it answers.
const COMMAND: Duration = Duration::from_secs(10 * 60);

/// How long a folder may answer 503, and how often it is asked meanwhile.
const LOADING: Duration = Duration::from_secs(30);
const LOADING_FIRST_PAUSE: Duration = Duration::from_millis(50);
const LOADING_MAX_PAUSE: Duration = Duration::from_secs(1);

/// How often a call that carries an id of Codeg's is sent, and the pause before
/// it is sent again.
const TRIES: u32 = 3;
const TRY_PAUSE: Duration = Duration::from_millis(250);

/// The largest place a session's log can be read from: past any event, so that
/// only its end is answered.
const PAST_THE_END: u64 = (1 << 53) - 1;

/// The most entries OpenCode gives in one page.
const PAGE: u32 = 200;

/// The server of one connection, over HTTP.
pub struct Client {
    http: reqwest::Client,
    /// Without a slash at its end.
    base: String,
    password: String,
}

/// A call, before it is sent.
struct Call {
    method: Method,
    path: String,
    query: Vec<(&'static str, String)>,
    body: Option<Value>,
    limit: Duration,
    /// It carries an id of Codeg's: OpenCode does it once, however often it
    /// gets there.
    repeats: bool,
    /// 503 says that a folder still loads, and not something of its own.
    waits: bool,
}

impl Call {
    fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Vec::new(),
            body: None,
            limit: QUICK,
            repeats: false,
            waits: true,
        }
    }

    fn get(path: impl Into<String>) -> Self {
        Self::new(Method::GET, path)
    }

    fn post(path: impl Into<String>, body: Value) -> Self {
        Self::new(Method::POST, path).body(body)
    }

    /// Answered for the folder `at`.
    fn at(self, at: &LocationRef) -> Self {
        self.query("location[directory]", &at.directory)
            .within(FOLDER)
    }

    fn query(mut self, name: &'static str, value: impl ToString) -> Self {
        self.query.push((name, value.to_string()));
        self
    }

    fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    fn within(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }
}

/// The path of `session`, with `rest` after it.
fn of_session(session: &str, rest: &str) -> String {
    format!("/api/session/{}{rest}", encode(session))
}

impl Client {
    /// A client of the server that said it listens at `base`.
    pub fn new(base: &str, password: &str) -> ApiResult<Self> {
        // A configured proxy must never see these requests, nor another server
        // the password. Compressing for the loopback only costs time.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_brotli()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| ApiError::NotSent(error.to_string()))?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            password: password.to_owned(),
        })
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .basic_auth(SERVER_USER, Some(&self.password))
    }

    /// Send `call` and give the body of its answer: again while a folder loads,
    /// and when an answer that can be asked for again got lost.
    async fn send(&self, call: &Call) -> ApiResult<String> {
        let started = Instant::now();
        let mut pause = LOADING_FIRST_PAUSE;
        let mut tries = 1;
        loop {
            let error = match self.send_once(call).await {
                Ok(body) => return Ok(body),
                Err(error) => error,
            };
            match &error {
                ApiError::Refused { status: 503, .. }
                    if call.waits && started.elapsed() < LOADING =>
                {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(LOADING_MAX_PAUSE);
                }
                ApiError::Unclear(_) if call.repeats && tries < TRIES => {
                    tries += 1;
                    tokio::time::sleep(TRY_PAUSE).await;
                }
                // This time nothing was done; the time before, nobody knows.
                ApiError::NotSent(_) | ApiError::Refused { .. } if tries > 1 => {
                    return Err(ApiError::Unclear(error.to_string()));
                }
                _ => return Err(error),
            }
        }
    }

    async fn send_once(&self, call: &Call) -> ApiResult<String> {
        let mut request = self
            .request(call.method.clone(), &call.path)
            .timeout(call.limit);
        if !call.query.is_empty() {
            request = request.query(&call.query);
        }
        if let Some(body) = &call.body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(unanswered)?;
        let status = response.status();
        let body = response.text().await;
        if status.is_success() {
            // Done, but the answer broke off: a call that needs it asks again.
            body.map_err(|error| ApiError::Unclear(describe(error)))
        } else {
            let body = body.unwrap_or_default();
            Err(ApiError::refused(status.as_u16(), &body))
        }
    }

    /// Send a call whose answer says nothing.
    async fn done(&self, call: Call) -> ApiResult<()> {
        self.send(&call).await.map(|_| ())
    }

    /// Send a call and read its answer.
    async fn read<T: DeserializeOwned>(&self, call: Call) -> ApiResult<T> {
        let body = self.send(&call).await?;
        // Where it failed, not what was there: an answer may hold a key.
        serde_json::from_str(&body).map_err(|error| {
            ApiError::Unreadable(format!(
                "{} {} (at character {})",
                call.method,
                call.path,
                error.column()
            ))
        })
    }

    /// The same for `{data: …}`.
    async fn data<T: DeserializeOwned>(&self, call: Call) -> ApiResult<T> {
        let answer: Data<T> = self.read(call).await?;
        Ok(answer.data)
    }

    /// The same for a list, without the entries that can't be read.
    async fn list<T: DeserializeOwned>(&self, call: Call) -> ApiResult<Vec<T>> {
        let answer: List<T> = self.read(call).await?;
        Ok(answer.data)
    }
}

/// A request that has no answer.
fn unanswered(error: reqwest::Error) -> ApiError {
    if error.is_connect() || error.is_builder() {
        ApiError::NotSent(describe(error))
    } else {
        ApiError::Unclear(describe(error))
    }
}

/// Without the address, whose query may hold what the user wrote.
fn describe(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "it took too long".to_owned()
    } else {
        error_chain(&error.without_url())
    }
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct List<T> {
    #[serde(deserialize_with = "readable")]
    data: Vec<T>,
}

/// A page of `GET /api/session`.
#[derive(Deserialize)]
struct SessionPage {
    #[serde(deserialize_with = "readable")]
    data: Vec<SessionInfo>,
    #[serde(default)]
    cursor: Cursor,
}

#[derive(Default, Deserialize)]
struct Cursor {
    next: Option<String>,
}

#[async_trait]
impl OpenCodeApi for Client {
    async fn info(&self) -> ApiResult<ServerInfo> {
        self.read(Call::get("/api/info")).await
    }

    async fn project(&self, at: &LocationRef) -> ApiResult<String> {
        #[derive(Deserialize)]
        struct Location {
            project: Project,
        }
        #[derive(Deserialize)]
        struct Project {
            id: String,
        }

        let location: Location = self.read(Call::get("/api/location").at(at)).await?;
        Ok(location.project.id)
    }

    async fn plugins(&self, at: &LocationRef) -> ApiResult<Vec<PluginInfo>> {
        self.list(Call::get("/api/plugin").at(at)).await
    }

    async fn config(&self, at: &LocationRef) -> ApiResult<Vec<ConfigEntry>> {
        #[derive(Deserialize)]
        #[serde(transparent)]
        struct Entries(#[serde(deserialize_with = "readable")] Vec<ConfigEntry>);

        let entries: Entries = self.read(Call::get("/api/config").at(at)).await?;
        Ok(entries.0)
    }

    async fn vcs(&self, at: &LocationRef) -> ApiResult<VcsInfo> {
        self.data(Call::get("/api/vcs").at(at)).await
    }

    async fn models(&self, at: &LocationRef) -> ApiResult<Vec<ModelInfo>> {
        self.list(Call::get("/api/model").at(at)).await
    }

    async fn default_model(&self, at: &LocationRef) -> ApiResult<Option<ModelInfo>> {
        // `data` is left out when there is none.
        #[derive(Deserialize)]
        struct Answer {
            data: Option<ModelInfo>,
        }

        let get = Call::get("/api/model/default");
        let answer: Answer = self.read(get.at(at)).await?;
        Ok(answer.data)
    }

    async fn providers(&self, at: &LocationRef) -> ApiResult<Vec<ProviderInfo>> {
        self.list(Call::get("/api/provider").at(at)).await
    }

    async fn agents(&self, at: &LocationRef) -> ApiResult<Vec<AgentInfo>> {
        self.list(Call::get("/api/agent").at(at)).await
    }

    async fn commands(&self, at: &LocationRef) -> ApiResult<Vec<CommandInfo>> {
        self.list(Call::get("/api/command").at(at)).await
    }

    async fn skills(&self, at: &LocationRef) -> ApiResult<Vec<SkillInfo>> {
        self.list(Call::get("/api/skill").at(at)).await
    }

    async fn mcp_servers(&self, at: &LocationRef) -> ApiResult<Vec<McpServerInfo>> {
        self.list(Call::get("/api/mcp").at(at)).await
    }

    async fn add_mcp_server(
        &self,
        at: &LocationRef,
        name: &str,
        config: &McpServerConfig,
    ) -> ApiResult<()> {
        let path = format!("/api/experimental/mcp/{}", encode(name));
        let add = Call::new(Method::PUT, path).body(json!({ "config": config }));
        self.done(add.at(at)).await
    }

    async fn create_session(&self, session: &SessionCreate) -> ApiResult<SessionInfo> {
        let mut create = Call::post("/api/session", json!(session)).within(FOLDER);
        create.repeats = true;
        self.data(create).await
    }

    async fn session(&self, session: &str) -> ApiResult<SessionInfo> {
        self.data(Call::get(of_session(session, ""))).await
    }

    async fn child_sessions(&self, session: &str) -> ApiResult<Vec<SessionInfo>> {
        let list = || Call::get("/api/session").query("limit", PAGE);
        let mut children = Vec::new();
        let mut next = list().query("parentID", session).query("order", "desc");
        loop {
            let page: SessionPage = self.read(next).await?;
            if page.data.is_empty() {
                return Ok(children);
            }
            children.extend(page.data);
            let Some(cursor) = page.cursor.next else {
                return Ok(children);
            };
            // It carries the filter and the order.
            next = list().query("cursor", cursor);
        }
    }

    async fn active_sessions(&self) -> ApiResult<Vec<String>> {
        let running: BTreeMap<String, IgnoredAny> =
            self.data(Call::get("/api/session/active")).await?;
        Ok(running.into_keys().collect())
    }

    async fn rename_session(&self, session: &str, title: &str) -> ApiResult<()> {
        let rename = Call::new(Method::PATCH, of_session(session, ""));
        self.done(rename.body(json!({ "title": title }))).await
    }

    async fn delete_session(&self, session: &str) -> ApiResult<()> {
        let delete = Call::new(Method::DELETE, of_session(session, ""));
        self.done(delete.within(FOLDER)).await
    }

    async fn select_agent(&self, session: &str, agent: &str) -> ApiResult<()> {
        let path = of_session(session, "/agent");
        self.done(Call::post(path, json!({ "agent": agent }))).await
    }

    async fn select_model(&self, session: &str, model: &ModelRef) -> ApiResult<()> {
        let path = of_session(session, "/model");
        self.done(Call::post(path, json!({ "model": model }))).await
    }

    async fn set_instructions(&self, session: &str, key: &str, text: &str) -> ApiResult<()> {
        let path = format!(
            "/api/experimental/session/{}/instructions/entries/{}",
            encode(session),
            encode(key)
        );
        let set = Call::new(Method::PUT, path).body(json!({ "value": text }));
        self.done(set).await
    }

    async fn fork_session(&self, session: &str, before: Option<&str>) -> ApiResult<SessionInfo> {
        let boundary = match before {
            Some(message) => json!({ "before": message }),
            None => json!({}),
        };
        let fork = Call::post(of_session(session, "/fork"), boundary);
        self.data(fork.within(FOLDER)).await
    }

    async fn messages(&self, session: &str, query: &MessageQuery) -> ApiResult<MessagePage> {
        let page = Call::get(of_session(session, "/message"))
            .query("limit", query.limit.unwrap_or(PAGE))
            .within(FOLDER);
        // A cursor carries the order, and is refused next to one.
        let page = match (&query.cursor, query.order) {
            (Some(cursor), _) => page.query("cursor", cursor),
            (None, MessageOrder::OldestFirst) => page.query("order", "asc"),
            (None, MessageOrder::NewestFirst) => page.query("order", "desc"),
        };
        self.read(page).await
    }

    async fn last_seq(&self, session: &str) -> ApiResult<Option<u64>> {
        let path = format!("/api/experimental/session/{}/log", encode(session));
        let log = Call::get(path).query("after", PAST_THE_END);
        let body = self.send(&log).await?;
        Frames::default()
            .push(body.as_bytes())
            .iter()
            .find_map(log_synced)
            .ok_or_else(|| ApiError::Unreadable("a session's log without its end".to_owned()))
    }

    async fn prompt(&self, session: &str, prompt: &PromptInput) -> ApiResult<InboxInfo> {
        let mut send = Call::post(of_session(session, "/prompt"), json!(prompt)).within(FOLDER);
        send.repeats = true;
        self.data(send).await
    }

    async fn command(&self, session: &str, command: &CommandInput) -> ApiResult<()> {
        let run = Call::post(of_session(session, "/command"), json!(command));
        self.done(run.within(COMMAND)).await
    }

    async fn compact(&self, session: &str, id: &str, delivery: Delivery) -> ApiResult<InboxInfo> {
        let body = json!({ "id": id, "delivery": delivery });
        let compact = Call::post(of_session(session, "/compact"), body);
        self.data(compact.within(FOLDER)).await
    }

    async fn interrupt(&self, session: &str) -> ApiResult<bool> {
        #[derive(Deserialize)]
        struct Answer {
            interrupted: bool,
        }

        let interrupt = Call::new(Method::POST, of_session(session, "/interrupt"));
        let answer: Answer = self.read(interrupt).await?;
        Ok(answer.interrupted)
    }

    async fn background(&self, session: &str) -> ApiResult<()> {
        let path = of_session(session, "/background");
        self.done(Call::new(Method::POST, path)).await
    }

    async fn inbox(&self, session: &str) -> ApiResult<Vec<InboxInfo>> {
        self.list(Call::get(of_session(session, "/inbox"))).await
    }

    async fn cancel_inbox(&self, session: &str, id: &str) -> ApiResult<()> {
        let path = of_session(session, &format!("/inbox/{}", encode(id)));
        self.done(Call::new(Method::DELETE, path)).await
    }

    async fn set_delivery(&self, session: &str, id: &str, delivery: Delivery) -> ApiResult<()> {
        let path = of_session(session, &format!("/inbox/{}", encode(id)));
        let change = Call::new(Method::PATCH, path).body(json!({ "delivery": delivery }));
        self.done(change).await
    }

    async fn stage_revert(&self, session: &str, message: &str, files: bool) -> ApiResult<Revert> {
        let body = json!({ "messageID": message, "files": files });
        let stage = Call::post(of_session(session, "/revert/stage"), body);
        self.data(stage.within(FILES)).await
    }

    async fn commit_revert(&self, session: &str) -> ApiResult<()> {
        let path = of_session(session, "/revert/commit");
        self.done(Call::new(Method::POST, path).within(FOLDER))
            .await
    }

    async fn clear_revert(&self, session: &str) -> ApiResult<()> {
        let path = of_session(session, "/revert");
        self.done(Call::new(Method::DELETE, path).within(FILES))
            .await
    }

    async fn permissions(&self, at: &LocationRef) -> ApiResult<Vec<PermissionRequest>> {
        self.list(Call::get("/api/permission/request").at(at)).await
    }

    async fn reply_permission(
        &self,
        session: &str,
        request: &str,
        reply: PermissionReply,
        message: Option<&str>,
    ) -> ApiResult<()> {
        let path = of_session(session, &format!("/permission/{}/reply", encode(request)));
        let mut body = json!({ "decision": reply });
        if let Some(message) = message {
            body["message"] = json!(message);
        }
        self.done(Call::post(path, body).within(FOLDER)).await
    }

    async fn forms(&self, at: &LocationRef) -> ApiResult<Vec<FormInfo>> {
        self.list(Call::get("/api/form").at(at)).await
    }

    async fn reply_form(
        &self,
        at: &LocationRef,
        session: &str,
        form: &str,
        answer: &FormAnswer,
    ) -> ApiResult<()> {
        let path = of_session(session, &format!("/form/{}/reply", encode(form)));
        let reply = Call::post(path, json!({ "answer": answer }));
        self.done(in_its_folder(reply, session, at)).await
    }

    async fn cancel_form(
        &self,
        at: &LocationRef,
        session: &str,
        form: &str,
        message: Option<&str>,
    ) -> ApiResult<()> {
        let path = of_session(session, &format!("/form/{}", encode(form)));
        let mut cancel = Call::new(Method::DELETE, path);
        if let Some(message) = message {
            cancel = cancel.query("message", message);
        }
        self.done(in_its_folder(cancel, session, at)).await
    }

    async fn jobs(&self, session: &str) -> ApiResult<Vec<JobInfo>> {
        let jobs = Call::get("/api/experimental/job").query("sessionID", session);
        self.list(jobs.query("descendants", true)).await
    }

    async fn cancel_job(&self, job: &str, quiet: bool) -> ApiResult<()> {
        let path = format!("/api/experimental/job/{}/cancel", encode(job));
        let cancel = Call::new(Method::POST, path);
        self.done(cancel.query("quiet", quiet)).await
    }

    async fn shell_output(
        &self,
        at: &LocationRef,
        shell: &str,
        cursor: u64,
    ) -> ApiResult<ShellOutput> {
        let path = format!("/api/shell/{}/output", encode(shell));
        self.data(Call::get(path).query("cursor", cursor).at(at))
            .await
    }

    async fn goal(&self, at: &LocationRef, session: &str) -> ApiResult<Option<GoalState>> {
        // `output` is left out, or `null`, when there is none.
        #[derive(Deserialize)]
        struct Answer {
            output: Option<GoalState>,
        }

        let body = json!({ "input": { "sessionID": session } });
        let get = Call::post("/api/rpc/opencode.goal/get", body);
        let answer: Answer = self.read(get.at(at)).await?;
        Ok(answer.output)
    }

    async fn generate_text(&self, prompt: &str, model: Option<&ModelRef>) -> ApiResult<String> {
        #[derive(Deserialize)]
        struct Written {
            text: String,
        }

        let mut body = json!({ "prompt": prompt });
        if let Some(model) = model {
            body["model"] = json!(model);
        }
        let mut write = Call::post("/api/experimental/generate/text", body).within(MODEL);
        // It has no model, which may be for good.
        write.waits = false;
        let written: Written = self.data(write).await?;
        Ok(written.text)
    }
}

/// An answer to a form finds the folder by its session; that of an MCP server
/// has none.
fn in_its_folder(answer: Call, session: &str, at: &LocationRef) -> Call {
    if session == GLOBAL_SESSION {
        answer.at(at)
    } else {
        answer.within(FOLDER)
    }
}

#[async_trait]
impl Feed for Client {
    async fn open(&self) -> ApiResult<BoxStream<'static, Result<Vec<u8>, String>>> {
        let request = self.request(Method::GET, "/api/event");
        let response = request.send().await.map_err(unanswered)?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(ApiError::refused(status.as_u16(), &body));
        }
        let bytes = response.bytes_stream();
        Ok(bytes
            .map(|piece| piece.map(|bytes| bytes.to_vec()).map_err(describe))
            .boxed())
    }
}

/// A server a test plays over real HTTP.
#[cfg(test)]
pub(super) mod stub {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// A request as it came in.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Asked {
        /// `GET /api/info`, with the query as it was sent.
        pub line: String,
        pub authorization: String,
        /// `Null` without one.
        pub body: Value,
    }

    /// What becomes of a request.
    pub enum Act {
        /// It is answered; `Null` is no body.
        Say(u16, Value),
        /// The same with a body that isn't JSON.
        SayText(u16, &'static str),
        /// The connection closes without an answer.
        HangUp,
        /// The connection closes in the middle of one.
        BreakOff,
        /// This is said, and the connection stays open. Only a test that starts
        /// a program needs it, and those run on Unix.
        #[cfg(unix)]
        Stream(String),
    }

    /// One request per connection, each answered by what is scripted next.
    #[derive(Clone, Default)]
    pub struct Stub {
        asked: Arc<Mutex<Vec<Asked>>>,
        script: Arc<Mutex<VecDeque<Act>>>,
    }

    impl Stub {
        /// A stub that listens, and its address.
        pub async fn start() -> (Self, String) {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let base = format!("http://{}", listener.local_addr().expect("an address"));
            let stub = Self::default();
            let server = stub.clone();
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    server.serve(socket).await;
                }
            });
            (stub, base)
        }

        pub fn then(&self, act: Act) {
            self.script.lock().unwrap().push_back(act);
        }

        /// What was asked since the last look.
        pub fn asked(&self) -> Vec<Asked> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }

        async fn serve(&self, mut socket: TcpStream) {
            let Some(asked) = request(&mut socket).await else {
                return;
            };
            self.asked.lock().unwrap().push(asked);
            let act = self.script.lock().unwrap().pop_front();
            let (status, body) = match act {
                Some(Act::Say(status, Value::Null)) => (status, String::new()),
                Some(Act::Say(status, body)) => (status, body.to_string()),
                Some(Act::SayText(status, body)) => (status, body.to_owned()),
                Some(Act::HangUp) => return,
                Some(Act::BreakOff) => {
                    let begun = "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"data\":";
                    let _ = socket.write_all(begun.as_bytes()).await;
                    return;
                }
                #[cfg(unix)]
                Some(Act::Stream(said)) => {
                    let answer = format!("HTTP/1.1 200 OK\r\n\r\n{said}");
                    let _ = socket.write_all(answer.as_bytes()).await;
                    // Until the other side goes.
                    tokio::spawn(async move {
                        let _ = socket.read(&mut [0; 1]).await;
                    });
                    return;
                }
                None => (500, "nothing is scripted".to_owned()),
            };
            let answer = format!(
                "HTTP/1.1 {status} -\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    }

    async fn request(socket: &mut TcpStream) -> Option<Asked> {
        let mut read = Vec::new();
        let head_end = loop {
            if let Some(at) = read.windows(4).position(|end| end == b"\r\n\r\n") {
                break at;
            }
            if socket.read_buf(&mut read).await.ok()? == 0 {
                return None;
            }
        };
        let head = String::from_utf8_lossy(&read[..head_end]).into_owned();
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
            })
        };
        let length: usize = match header("content-length") {
            Some(length) => length.parse().ok()?,
            None => 0,
        };
        let body_start = head_end + 4;
        while read.len() < body_start + length {
            if socket.read_buf(&mut read).await.ok()? == 0 {
                return None;
            }
        }
        let line = head.lines().next()?.trim_end_matches(" HTTP/1.1");
        Some(Asked {
            line: line.to_owned(),
            authorization: header("authorization").unwrap_or_default(),
            body: serde_json::from_slice(&read[body_start..]).unwrap_or(Value::Null),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use base64::Engine as _;

    use super::stub::{Act, Stub};
    use super::*;

    const PASSWORD: &str = "pw-7f3a";

    async fn server() -> (Stub, Client) {
        let (stub, base) = Stub::start().await;
        let client = Client::new(&base, PASSWORD).unwrap();
        (stub, client)
    }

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

    fn queued() -> Value {
        json!({ "data": {
            "id": "msg_1", "sessionID": "ses_a", "type": "user", "delivery": "steer",
            "payload": { "text": "hello" },
        } })
    }

    #[test]
    fn a_refusal_is_known_by_its_tag_and_says_opencodes_words() {
        let body = r#"{"_tag":"SessionBusyError","sessionID":"ses_a","message":"Session is busy"}"#;
        let refused = ApiError::refused(409, body);
        assert_eq!(refused.tag(), Some(ErrorTag::SessionBusy));
        assert_eq!(refused.to_string(), "Session is busy");
        assert!(refused.did_nothing());

        let broken = ApiError::refused(500, "<html>");
        assert_eq!(broken.tag(), Some(ErrorTag::Other));
        assert_eq!(broken.to_string(), "OpenCode answered HTTP 500");
        assert!(!broken.did_nothing());
    }

    #[test]
    fn a_refusal_repeats_neither_what_was_sent_nor_a_key() {
        let body = json!({
            "_tag": "InvalidRequestError",
            "message": "Expected string, got \"the user's words\"\n  at [\"answer\"][\"q0\"]",
            "kind": "Payload",
        });
        let refused = ApiError::refused(400, &body.to_string());
        assert_eq!(refused.tag(), Some(ErrorTag::InvalidRequest));
        assert_eq!(
            refused.to_string(),
            "OpenCode doesn't take this request (Payload at [\"answer\"][\"q0\"])"
        );

        let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
        let body = json!({
            "_tag": "ProviderRequestError",
            "message": format!("Incorrect API key provided: {key}"),
        });
        let refused = ApiError::refused(502, &body.to_string()).to_string();
        assert!(refused.starts_with("Incorrect API key"), "{refused}");
        assert!(!refused.contains(key), "{refused}");
    }

    #[test]
    fn only_what_never_got_there_is_certain_not_to_be_done() {
        assert!(ApiError::NotSent("refused".to_owned()).did_nothing());
        assert!(!ApiError::Unclear("timed out".to_owned()).did_nothing());
        assert!(!ApiError::Unreadable("not JSON".to_owned()).did_nothing());
    }

    /// What `call` asks for when it is answered with `answer`.
    async fn asked<T>(
        stub: &Stub,
        answer: Value,
        call: impl Future<Output = ApiResult<T>>,
    ) -> (String, Value) {
        stub.then(Act::Say(200, answer));
        if let Err(error) = call.await {
            panic!("{error}");
        }
        let asked = stub.asked().pop().expect("a request");
        (asked.line, asked.body)
    }

    #[tokio::test]
    async fn a_folders_calls_name_it_and_read_past_the_place_they_are_answered_with() {
        let (stub, client) = server().await;
        let at = LocationRef::new("/my project");
        let query = "location%5Bdirectory%5D=%2Fmy+project";

        let models = json!({
            "location": { "directory": "/my project" },
            "data": [{ "id": "m", "providerID": "p", "name": "M" }, { "id": 7 }],
        });
        stub.then(Act::Say(200, models));
        let read = client.models(&at).await.unwrap();
        assert_eq!(read.len(), 1, "one that can't be read is left out");
        let request = stub.asked().remove(0);
        assert_eq!(request.line, format!("GET /api/model?{query}"));
        let credentials = base64::engine::general_purpose::STANDARD
            .encode(format!("{SERVER_USER}:{PASSWORD}"));
        assert_eq!(request.authorization, format!("Basic {credentials}"));

        stub.then(Act::Say(200, json!({ "location": {} })));
        assert_eq!(client.default_model(&at).await, Ok(None));
        stub.then(Act::Say(200, json!([{ "type": "directory", "path": "/x" }])));
        assert_eq!(client.config(&at).await.unwrap().len(), 1);
        stub.then(Act::Say(200, json!({ "output": null })));
        assert_eq!(client.goal(&at, "ses_a").await, Ok(None));
        let project = json!({ "id": "p1", "directory": "/x", "canonical": "/x" });
        stub.then(Act::Say(200, json!({ "directory": "/x", "project": project })));
        assert_eq!(client.project(&at).await, Ok("p1".to_owned()));
        let lines: Vec<String> = stub.asked().into_iter().map(|asked| asked.line).collect();
        assert_eq!(
            lines,
            [
                format!("GET /api/model/default?{query}"),
                format!("GET /api/config?{query}"),
                format!("POST /api/rpc/opencode.goal/get?{query}"),
                format!("GET /api/location?{query}"),
            ]
        );

        let none = || json!({ "data": [] });
        for (path, line) in [
            ("plugin", asked(&stub, none(), client.plugins(&at)).await.0),
            ("provider", asked(&stub, none(), client.providers(&at)).await.0),
            ("agent", asked(&stub, none(), client.agents(&at)).await.0),
            ("command", asked(&stub, none(), client.commands(&at)).await.0),
            ("skill", asked(&stub, none(), client.skills(&at)).await.0),
            ("mcp", asked(&stub, none(), client.mcp_servers(&at)).await.0),
            ("vcs", asked(&stub, json!({ "data": {} }), client.vcs(&at)).await.0),
            ("form", asked(&stub, none(), client.forms(&at)).await.0),
            (
                "permission/request",
                asked(&stub, none(), client.permissions(&at)).await.0,
            ),
        ] {
            assert_eq!(line, format!("GET /api/{path}?{query}"));
        }

        let output = json!({ "data": { "output": "x", "cursor": 8, "size": 8 } });
        let (line, _) = asked(&stub, output, client.shell_output(&at, "sh_1", 7)).await;
        assert_eq!(line, format!("GET /api/shell/sh_1/output?cursor=7&{query}"));

        let config = McpServerConfig::Local {
            command: vec!["codeg-mcp".to_owned()],
            environment: BTreeMap::new(),
            codemode: false,
            timeout: None,
        };
        let add = client.add_mcp_server(&at, "codeg mcp", &config);
        let (line, body) = asked(&stub, Value::Null, add).await;
        assert_eq!(line, format!("PUT /api/experimental/mcp/codeg%20mcp?{query}"));
        assert_eq!(body["config"]["command"], json!(["codeg-mcp"]));
    }

    #[tokio::test]
    async fn a_sessions_calls_are_the_requests_opencode_takes() {
        let (stub, client) = server().await;
        let at = LocationRef::new("/project");
        let session = || json!({ "data": { "id": "ses_a", "location": { "directory": "/p" } } });
        let nothing = || Value::Null;
        let model = ModelRef::parse("p/m").unwrap();

        let get = asked(&stub, session(), client.session("ses_a")).await;
        assert_eq!(get, ("GET /api/session/ses_a".to_owned(), Value::Null));
        let rename = asked(&stub, nothing(), client.rename_session("ses_a", "New")).await;
        assert_eq!(rename, ("PATCH /api/session/ses_a".to_owned(), json!({ "title": "New" })));
        let delete = asked(&stub, nothing(), client.delete_session("ses_a")).await;
        assert_eq!(delete.0, "DELETE /api/session/ses_a");
        let agent = asked(&stub, nothing(), client.select_agent("ses_a", "plan")).await;
        assert_eq!(agent, ("POST /api/session/ses_a/agent".to_owned(), json!({ "agent": "plan" })));
        let select = asked(&stub, nothing(), client.select_model("ses_a", &model)).await;
        assert_eq!(select.0, "POST /api/session/ses_a/model");
        assert_eq!(select.1, json!({ "model": { "providerID": "p", "id": "m" } }));
        let set = client.set_instructions("ses_a", "codeg", "Be brief.");
        let set = asked(&stub, nothing(), set).await;
        assert_eq!(
            set.0,
            "PUT /api/experimental/session/ses_a/instructions/entries/codeg"
        );
        assert_eq!(set.1, json!({ "value": "Be brief." }));
        let fork = asked(&stub, session(), client.fork_session("ses_a", Some("msg_2"))).await;
        assert_eq!(fork, ("POST /api/session/ses_a/fork".to_owned(), json!({ "before": "msg_2" })));
        let whole = asked(&stub, session(), client.fork_session("ses_a", None)).await;
        assert_eq!(whole.1, json!({}));

        let command = CommandInput {
            name: "goal".to_owned(),
            text: "pause".to_owned(),
            files: Vec::new(),
            delivery: Delivery::Steer,
        };
        let run = asked(&stub, nothing(), client.command("ses_a", &command)).await;
        assert_eq!(run.0, "POST /api/session/ses_a/command");
        assert_eq!(run.1, json!({ "name": "goal", "text": "pause", "delivery": "steer" }));
        let compact = client.compact("ses_a", "msg_1", Delivery::Steer);
        let compact = asked(&stub, queued(), compact).await;
        assert_eq!(compact.0, "POST /api/session/ses_a/compact");
        assert_eq!(compact.1, json!({ "id": "msg_1", "delivery": "steer" }));
        let stopped = json!({ "interrupted": true });
        let stop = asked(&stub, stopped, client.interrupt("ses_a")).await;
        assert_eq!(stop, ("POST /api/session/ses_a/interrupt".to_owned(), Value::Null));
        let background = asked(&stub, nothing(), client.background("ses_a")).await;
        assert_eq!(background.0, "POST /api/session/ses_a/background");
        let inbox = asked(&stub, json!({ "data": [] }), client.inbox("ses_a")).await;
        assert_eq!(inbox.0, "GET /api/session/ses_a/inbox");
        let cancel = asked(&stub, nothing(), client.cancel_inbox("ses_a", "msg_1")).await;
        assert_eq!(cancel.0, "DELETE /api/session/ses_a/inbox/msg_1");
        let later = client.set_delivery("ses_a", "msg_1", Delivery::Queue);
        let later = asked(&stub, nothing(), later).await;
        assert_eq!(later.0, "PATCH /api/session/ses_a/inbox/msg_1");
        assert_eq!(later.1, json!({ "delivery": "queue" }));

        let staged = json!({ "data": { "messageID": "msg_2", "snapshot": "tree" } });
        let stage = asked(&stub, staged, client.stage_revert("ses_a", "msg_2", true)).await;
        assert_eq!(stage.0, "POST /api/session/ses_a/revert/stage");
        assert_eq!(stage.1, json!({ "messageID": "msg_2", "files": true }));
        let commit = asked(&stub, nothing(), client.commit_revert("ses_a")).await;
        assert_eq!(commit.0, "POST /api/session/ses_a/revert/commit");
        let clear = asked(&stub, nothing(), client.clear_revert("ses_a")).await;
        assert_eq!(clear.0, "DELETE /api/session/ses_a/revert");

        let reject = client.reply_permission("ses_a", "per_1", PermissionReply::Reject, Some("no"));
        let reject = asked(&stub, nothing(), reject).await;
        assert_eq!(reject.0, "POST /api/session/ses_a/permission/per_1/reply");
        assert_eq!(reject.1, json!({ "decision": "reject", "message": "no" }));
        let answer = FormAnswer(BTreeMap::from([("q0".to_owned(), json!("B"))]));
        let reply = client.reply_form(&at, "ses_a", "frm_1", &answer);
        let reply = asked(&stub, nothing(), reply).await;
        assert_eq!(reply.0, "POST /api/session/ses_a/form/frm_1/reply");
        assert_eq!(reply.1, json!({ "answer": { "q0": "B" } }));
        let refuse = client.cancel_form(&at, GLOBAL_SESSION, "frm_1", Some("not now"));
        let refuse = asked(&stub, nothing(), refuse).await;
        assert_eq!(
            refuse.0,
            "DELETE /api/session/global/form/frm_1\
             ?message=not+now&location%5Bdirectory%5D=%2Fproject",
            "an MCP server's form is found by its folder"
        );

        let jobs = asked(&stub, json!({ "data": [] }), client.jobs("ses_a")).await;
        assert_eq!(jobs.0, "GET /api/experimental/job?sessionID=ses_a&descendants=true");
        let end = asked(&stub, nothing(), client.cancel_job("sh_1", true)).await;
        assert_eq!(end.0, "POST /api/experimental/job/sh_1/cancel?quiet=true");
        let written = json!({ "data": { "text": "A title" } });
        let write = asked(&stub, written, client.generate_text("hi", Some(&model))).await;
        assert_eq!(write.0, "POST /api/experimental/generate/text");
        assert_eq!(
            write.1,
            json!({ "prompt": "hi", "model": { "providerID": "p", "id": "m" } })
        );

        let running = json!({ "data": { "ses_a": { "type": "running" } } });
        stub.then(Act::Say(200, running));
        assert_eq!(client.active_sessions().await.unwrap(), ["ses_a"]);
    }

    #[tokio::test]
    async fn a_list_in_pages_is_followed_by_its_cursor_alone() {
        let (stub, client) = server().await;
        let child = |id: &str| json!({ "id": id, "location": { "directory": "/p" } });
        stub.then(Act::Say(
            200,
            json!({ "data": [child("ses_2")], "cursor": { "next": "c1" } }),
        ));
        stub.then(Act::Say(
            200,
            json!({ "data": [child("ses_1")], "cursor": { "next": null } }),
        ));
        let children = client.child_sessions("ses_a").await.unwrap();
        let ids: Vec<&str> = children.iter().map(|child| child.id.as_str()).collect();
        assert_eq!(ids, ["ses_2", "ses_1"]);

        let page = json!({ "data": [], "cursor": {} });
        let newest = MessageQuery {
            order: MessageOrder::NewestFirst,
            limit: Some(5),
            cursor: None,
        };
        let after = MessageQuery {
            cursor: Some("c2".to_owned()),
            ..newest.clone()
        };
        stub.then(Act::Say(200, page.clone()));
        client.messages("ses_a", &newest).await.unwrap();
        stub.then(Act::Say(200, page));
        client.messages("ses_a", &after).await.unwrap();

        let lines: Vec<String> = stub.asked().into_iter().map(|asked| asked.line).collect();
        assert_eq!(
            lines,
            [
                "GET /api/session?limit=200&parentID=ses_a&order=desc",
                "GET /api/session?limit=200&cursor=c1",
                "GET /api/session/ses_a/message?limit=5&order=desc",
                "GET /api/session/ses_a/message?limit=5&cursor=c2",
            ]
        );
    }

    #[tokio::test]
    async fn the_end_of_a_sessions_log_is_its_latest_place() {
        let (stub, client) = server().await;
        let end = "data: {\"type\":\"log.synced\",\"aggregateID\":\"ses_a\",\"seq\":29}\n\n";
        stub.then(Act::SayText(200, end));
        assert_eq!(client.last_seq("ses_a").await, Ok(Some(29)));
        assert_eq!(
            stub.asked()[0].line,
            "GET /api/experimental/session/ses_a/log?after=9007199254740991"
        );
        stub.then(Act::SayText(
            200,
            "data: {\"type\":\"log.synced\",\"aggregateID\":\"ses_a\"}\n\n",
        ));
        assert_eq!(client.last_seq("ses_a").await, Ok(None));
        stub.then(Act::SayText(200, ""));
        let cut = client.last_seq("ses_a").await;
        assert!(matches!(cut, Err(ApiError::Unreadable(_))), "{cut:?}");
    }

    #[tokio::test]
    async fn a_message_whose_answer_got_lost_is_sent_again_with_the_same_id() {
        let (stub, client) = server().await;
        stub.then(Act::HangUp);
        stub.then(Act::BreakOff);
        stub.then(Act::Say(200, queued()));
        assert_eq!(client.prompt("ses_a", &hello()).await.unwrap().id, "msg_1");
        let asked = stub.asked();
        assert_eq!(asked.len(), 3);
        assert_eq!(asked[0].line, "POST /api/session/ses_a/prompt");
        assert_eq!(asked[0].body["id"], "msg_1");
        assert!(asked.iter().all(|again| *again == asked[0]), "{asked:?}");

        for _ in 0..TRIES {
            stub.then(Act::HangUp);
        }
        let lost = client.prompt("ses_a", &hello()).await;
        assert!(matches!(lost, Err(ApiError::Unclear(_))), "{lost:?}");
        assert_eq!(stub.asked().len(), TRIES as usize);
    }

    #[tokio::test]
    async fn a_refusal_says_nothing_of_the_time_before() {
        let (stub, client) = server().await;
        let gone = json!({ "_tag": "SessionNotFoundError", "message": "Session not found" });
        stub.then(Act::BreakOff);
        stub.then(Act::Say(404, gone.clone()));
        let lost = client.prompt("ses_a", &hello()).await.unwrap_err();
        assert!(matches!(lost, ApiError::Unclear(_)), "{lost:?}");
        assert!(!lost.did_nothing());
        assert_eq!(stub.asked().len(), 2);

        stub.then(Act::Say(404, gone));
        let refused = client.prompt("ses_a", &hello()).await.unwrap_err();
        assert_eq!(refused.tag(), Some(ErrorTag::SessionNotFound));
        assert!(refused.did_nothing());
    }

    #[tokio::test]
    async fn a_call_without_an_id_of_codegs_is_sent_once() {
        let (stub, client) = server().await;
        stub.then(Act::HangUp);
        let lost = client.interrupt("ses_a").await;
        assert!(matches!(lost, Err(ApiError::Unclear(_))), "{lost:?}");
        assert_eq!(stub.asked().len(), 1);

        stub.then(Act::SayText(200, "{}"));
        let odd = client.interrupt("ses_a").await;
        assert!(matches!(odd, Err(ApiError::Unreadable(_))), "{odd:?}");
        assert_eq!(stub.asked().len(), 1);
    }

    #[tokio::test]
    async fn a_folder_that_loads_is_waited_for_and_a_missing_model_is_not() {
        let (stub, client) = server().await;
        let loading = json!({ "_tag": "ServiceUnavailableError", "message": "Loading" });
        let busy = || Act::Say(503, loading.clone());
        stub.then(busy());
        stub.then(busy());
        stub.then(Act::Say(200, json!({ "data": [] })));
        let at = LocationRef::new("/project");
        assert_eq!(client.agents(&at).await, Ok(Vec::new()));
        assert_eq!(stub.asked().len(), 3);

        stub.then(busy());
        let refused = client.generate_text("hi", None).await.unwrap_err();
        assert_eq!(refused.tag(), Some(ErrorTag::ServiceUnavailable));
        assert_eq!(stub.asked().len(), 1);
    }

    #[tokio::test]
    async fn a_server_that_is_gone_got_nothing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let client = Client::new(&base, PASSWORD).unwrap();
        let error = client.prompt("ses_a", &hello()).await.unwrap_err();
        assert!(matches!(error, ApiError::NotSent(_)), "{error:?}");
        assert!(error.did_nothing());
    }

    #[tokio::test]
    async fn no_error_shows_the_password_or_what_the_user_wrote() {
        let (stub, client) = server().await;
        let at = LocationRef::new("/project");
        let mut errors = Vec::new();
        stub.then(Act::HangUp);
        let cancel = client.cancel_form(&at, "ses_a", "frm_1", Some("because of Bob"));
        errors.push(cancel.await.unwrap_err());
        stub.then(Act::BreakOff);
        errors.push(client.background("ses_a").await.unwrap_err());
        stub.then(Act::SayText(401, ""));
        errors.push(client.info().await.unwrap_err());
        stub.then(Act::SayText(200, "{\"version\":\"because of Bob\"}"));
        errors.push(client.info().await.unwrap_err());
        for error in errors {
            let told = format!("{error} {error:?}");
            assert!(!told.contains(PASSWORD), "{told}");
            assert!(!told.contains("Bob"), "{told}");
        }
    }
}
