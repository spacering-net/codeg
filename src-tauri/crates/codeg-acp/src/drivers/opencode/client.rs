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

use async_trait::async_trait;
use serde::Deserialize;

use super::types::{
    AgentInfo, CommandInfo, CommandInput, ConfigEntry, Delivery, FormAnswer, FormInfo, GoalState,
    InboxInfo, JobInfo, LocationRef, McpServerConfig, McpServerInfo, MessagePage, MessageQuery,
    ModelInfo, ModelRef, PermissionReply, PermissionRequest, PluginInfo, PromptInput, ProviderInfo,
    Revert, ServerInfo, SessionCreate, SessionInfo, ShellOutput, SkillInfo, VcsInfo,
};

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
    /// What a refusal's body says: `{_tag, message, …}`.
    pub fn refused(status: u16, body: &str) -> Self {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Body {
            #[serde(rename = "_tag")]
            tag: String,
            message: String,
        }
        let read: Body = serde_json::from_str(body).unwrap_or_default();
        let message = match read.message.trim() {
            "" => format!("OpenCode answered HTTP {status}"),
            message => message.to_owned(),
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

/// The server of one connection, over HTTP.
pub struct Client {
    http: reqwest::Client,
    /// Without a slash at its end.
    base: String,
    password: String,
}

impl Client {
    /// A client of the server that said it listens at `base`.
    pub fn new(base: &str, password: &str) -> ApiResult<Self> {
        // A configured proxy must never see these requests.
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|error| ApiError::NotSent(error.to_string()))?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            password: password.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn only_what_never_got_there_is_certain_not_to_be_done() {
        assert!(ApiError::NotSent("refused".to_owned()).did_nothing());
        assert!(!ApiError::Unclear("timed out".to_owned()).did_nothing());
        assert!(!ApiError::Unreadable("not JSON".to_owned()).did_nothing());
    }
}
