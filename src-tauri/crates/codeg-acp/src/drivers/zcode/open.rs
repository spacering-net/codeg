//! zcode driver: `open`. A place on a server, and the conversation that is opened
//! there.
//!
//! - A new one is created. ZCode saves nothing of it before its first message:
//!   one nobody ever wrote in can't be opened again
//!   ([`SessionTarget::NOT_FOUND`]).
//! - One that exists is brought into memory with the MCP servers of this
//!   connection ([`mcp`](super::mcp)). It may be there from before, or as a fork,
//!   with other ones, so it is [closed](ZCodeApi::close_session) there first.
//!   Then it is this connection's alone, as a new one is: closing it would end
//!   another's ([`Hold::claim`](super::pool::Hold::claim)).
//! - One that only Codeg has a record of ([`ZCodeHistory`]) goes on in a new
//!   session, with a handoff. Whoever opens it wrote nothing yet, so an empty
//!   session stands in for it, and turns the first message down for that reason.
//!
//! Only then is it followed. The first frame says what it runs on, which is changed
//! to what the user chose and the launch allows ([`opens_on`]) before the first
//! message can be sent.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use codeg_history::acp::agent_mentions::{
    render_extension_context_frame, MAX_EXTENSION_CONTEXT_BODY_BYTES,
};
use codeg_history::parsers::zcode::recorded::ZCodeHistory;
use codeg_history::segments::env_of_launch;
use codeg_protocol::agent::{Failure, FailureClass, SessionPatch};
use tokio::sync::watch;

use super::account::Limit;
use super::client::NO_SESSION;
use super::goal::holds_queue;
use super::items::{has_its_goal, Projector, ProjectorCx};
use super::limits::api_failure;
use super::options::{commands, creates, opens_on, options, outcomes, runs_on, Catalog};
use super::pool::{Lease, StartError};
use super::session::{
    failed, patch, request_failure, run_actor, transport_failure, Connection, Conversation, Shared,
};
use super::stop::STATE_WAIT;
use super::store::database;
use super::transport::{ApiError, ApiResult, ZCodeApi};
use super::types::{
    new_command_id, Command, CommandResult, Config, CreateSession, McpServerConfig, SessionInfo,
    Workspace,
};
use super::{commands as menus, declared_caps, mcp, Live, ZCodeDriver};
use crate::acp::ext_launch::frame_bodies;
use crate::driver::shell::SessionTarget;
use crate::driver::{DriverError, OpenSession, SessionOpened};
use crate::drivers::error_output;

/// How long ZCode may take to say what is in a conversation.
const SNAPSHOT_WAIT: Duration = Duration::from_secs(20);
/// How long ZCode may take to close one that wasn't opened to the end.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How many rows are read at most to find the message that set the goal.
pub(super) const GOAL_ROWS: usize = 2_000;
/// ZCode's word for a conversation it has nothing of.
pub(super) const NOT_SAVED: &str = "-32004";
/// ZCode's words for something in a call that isn't as it should be.
const NOT_TAKEN: [&str; 2] = ["-32602", "proto.invalidPayload"];
/// Whose frame Codeg's instructions are in.
const INSTRUCTIONS: &str = "codeg.instructions";

/// What to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    New,
    Existing(String),
}

fn not_started(error: &StartError) -> DriverError {
    let mut failure = transport_failure(error.to_string());
    // Those two are the user's to change.
    failure.retryable = !matches!(error, StartError::Spawn(_) | StartError::TooOld { .. });
    DriverError::failed(failure)
}

/// Why nothing can be done in a conversation another session stands in for. A
/// message goes on in a new one for it.
pub(super) fn only_recorded() -> DriverError {
    let mut failure = Failure::new(
        FailureClass::Request,
        "ZCode doesn't have this conversation, only Codeg does. Write a message to go on with it \
         in a new session",
    );
    failure.history_incompatible = true;
    DriverError::failed(failure)
}

/// Codeg's instructions as they go along with a message, in as few frames as they
/// fit in: ZCode has no place for them.
fn frames(instructions: &str) -> Vec<String> {
    let parts: Vec<&str> = instructions.split("\n\n").collect();
    let bodies = frame_bodies(&parts, MAX_EXTENSION_CONTEXT_BODY_BYTES).into_iter();
    bodies.filter_map(|body| render_extension_context_frame(INSTRUCTIONS, &body)).collect()
}

/// Create a conversation in the folder `cwd`: its id.
async fn create(
    api: &dyn ZCodeApi,
    open: &OpenSession,
    limit: Option<&Limit>,
    servers: &[McpServerConfig],
) -> ApiResult<String> {
    let create = Command::CreateSession(Box::new(CreateSession {
        workspace_id: Workspace::new(open.cwd.to_string_lossy()).workspace_key,
        config: creates(&open.initial_options, limit),
        mcp_servers: servers.to_vec(),
    }));
    let id = new_command_id();
    let mut answer = api.command(None, &id, &create, None).await;
    if matches!(answer, Err(ApiError::Unclear(_))) {
        // The same command: there is one conversation at most.
        answer = api.command(None, &id, &create, None).await;
    }
    match answer?.result {
        Some(CommandResult::CreateSession { session_id }) => Ok(session_id),
        _ => Err(ApiError::Unclear("it named no session".to_owned())),
    }
}

/// Bring the conversation `session` into memory, as it is saved.
async fn reopen(
    api: &dyn ZCodeApi,
    session: &str,
    servers: &[McpServerConfig],
) -> ApiResult<SessionInfo> {
    api.close_session(session).await?;
    api.resume_session(session, servers).await
}

/// Have `target` in memory with the MCP servers `servers`: its id and what it
/// offers.
async fn open_with(
    api: &dyn ZCodeApi,
    open: &OpenSession,
    limit: Option<&Limit>,
    target: &Target,
    servers: &[McpServerConfig],
) -> ApiResult<(String, SessionInfo)> {
    match target {
        Target::New => {
            let session = create(api, open, limit, servers).await?;
            let info = api.read_session(&session).await?;
            Ok((session, info))
        }
        Target::Existing(session) => {
            let info = reopen(api, session, servers).await?;
            Ok((session.clone(), info))
        }
    }
}

/// Why the conversation wasn't opened.
fn not_opened(error: &ApiError) -> DriverError {
    let mut failure = api_failure(error);
    if matches!(error.reason(), Some(NOT_SAVED | NO_SESSION)) {
        failure.native_code = Some(SessionTarget::NOT_FOUND.to_owned());
    }
    DriverError::failed(failure)
}

impl ZCodeDriver {
    /// Whether only Codeg has a record of the conversation `id`.
    pub(super) async fn is_only_recorded(&self, id: &str) -> bool {
        let Some(records) = self.records.clone() else {
            return false;
        };
        let env = env_of_launch(&self.launch.env_set, &self.launch.env_remove);
        let id = id.to_owned();
        let read = tokio::task::spawn_blocking(move || {
            ZCodeHistory::of(&env, records).is_only_recorded(&id)
        });
        // Where that can't be read, ZCode says what it has.
        matches!(read.await, Ok(Ok(true)))
    }

    /// Take a place on a server and open `target` there. A failure lets go of it.
    pub(super) async fn open(
        &self,
        open: OpenSession,
        target: Target,
    ) -> Result<(SessionOpened, Arc<Live>), DriverError> {
        let leased = self.pool.lease(&self.launch, &open.cwd).await;
        let lease = leased.map_err(|error| not_started(&error))?;
        error_output::share(&self.ctx.events, &lease.stderr);
        let hold = Arc::clone(&lease.hold);
        let opened = self.open_on(lease, open, target).await;
        if opened.is_err() {
            hold.release().await;
        }
        opened
    }

    async fn open_on(
        &self,
        lease: Lease,
        open: OpenSession,
        target: Target,
    ) -> Result<(SessionOpened, Arc<Live>), DriverError> {
        let api = Arc::clone(&lease.api);
        let limit = Limit::of(&self.launch);
        let (session, info) = self.enter(&lease, &open, limit.as_ref(), target).await?;

        let mut projector = Projector::new(ProjectorCx {
            segment: open.segment.clone(),
            session: session.clone(),
            directory: open.cwd.clone(),
            binding: self.launch.credential_binding.clone(),
            database: lease.home.as_ref().map(|_| database(&self.launch)),
        });
        projector.set_mcp_servers(&open.mcp_servers);
        let catalog = Catalog::of(&info, limit.as_ref());
        let mut state = Conversation::new(projector, catalog, info.slash_commands);
        state.one_shot = open.one_shot.is_some();
        if let (Some(instructions), false) = (&open.instructions, state.one_shot) {
            state.instructions = frames(instructions);
        }
        let shared = Shared::new(
            Connection {
                fence: self.fence,
                ctx: self.ctx.clone(),
                binding: self.launch.credential_binding.clone(),
                api: Arc::clone(&api),
                instance: self.launch.instance.to_string(),
            },
            state,
        );
        let (ended_tx, ended) = watch::channel(None);
        tokio::spawn(run_actor(Arc::clone(&shared), lease.inbound, ended_tx));
        let live = Live {
            shared,
            hold: lease.hold,
            open,
            ended,
        };
        match live.settle_in(limit.as_ref(), lease.home).await {
            Ok(opened) => Ok((opened, Arc::new(live))),
            Err(error) => {
                live.shared.lock().closing = true;
                let _ = tokio::time::timeout(CLOSE_WAIT, api.close_session(&session)).await;
                live.shared.silence();
                Err(error)
            }
        }
    }

    /// Create or reopen the conversation: its id and what it offers.
    async fn enter(
        &self,
        lease: &Lease,
        open: &OpenSession,
        limit: Option<&Limit>,
        target: Target,
    ) -> Result<(String, SessionInfo), DriverError> {
        let api = lease.api.as_ref();
        let given = match open.one_shot {
            Some(_) => Vec::new(),
            None => mcp::given(&open.mcp_servers),
        };
        let all = match lease.config.clone() {
            Some(config) => with_the_users(given.clone(), config).await,
            None => given.clone(),
        };
        if let Target::Existing(session) = &target {
            if !lease.hold.claim(session) {
                let why = "This ZCode session is already open in another conversation. Go on \
                           there, or close it there first";
                return Err(request_failure(why));
            }
        }
        let mut entered = open_with(api, open, limit, &target, &all).await;
        let refused = entered.as_ref().err().filter(|error| {
            let is_malformed = NOT_TAKEN.contains(&error.reason().unwrap_or_default());
            is_malformed && all.len() > given.len()
        });
        if let Some(error) = refused {
            // One of the user's own is what ZCode doesn't take.
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::open",
                %error,
                "ZCode didn't open a session with the MCP servers of its own config; it is opened \
                 without them"
            );
            entered = open_with(api, open, limit, &target, &given).await;
        }
        let (session, info) = entered.map_err(|error| not_opened(&error))?;
        if target == Target::New {
            lease.hold.claim(&session);
        }
        Ok((session, info))
    }
}

async fn with_the_users(given: Vec<McpServerConfig>, config: PathBuf) -> Vec<McpServerConfig> {
    let known = given.clone();
    let read = tokio::task::spawn_blocking(move || mcp::with_the_users(&known, &config));
    read.await.unwrap_or(given)
}

impl Shared {
    /// Have the conversation run on `wanted`: once ZCode has all of it.
    pub(super) async fn switch(&self, wanted: &Config) -> ApiResult<()> {
        let now = self.lock().state().config.clone();
        for command in commands(&now, wanted) {
            self.on_base(&new_command_id(), &command).await?;
        }
        Ok(())
    }

    /// Whether the conversation runs on `wanted`, or does so in a moment.
    pub(super) async fn is_switched(&self, wanted: &Config) -> bool {
        let is_so = |state: &Conversation| runs_on(&state.state().config, wanted);
        self.wait_until(STATE_WAIT, is_so).await
    }

    /// Have the message here that set the goal, which may be from before the rows
    /// there are: without it the goal has no cards.
    async fn find_goal(self: &Arc<Self>) {
        let is_done = |state: &Conversation| {
            let is_wanted = holds_queue(state.state()) && !has_its_goal(&state.rows);
            (!is_wanted || state.rows.iter().count() >= GOAL_ROWS).then_some(())
        };
        let found = tokio::time::timeout(SNAPSHOT_WAIT, self.find(is_done)).await;
        if !matches!(found, Ok(Ok(_))) {
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::open",
                "ZCode didn't give the message that set a session's goal"
            );
        }
    }

    /// A goal ZCode was at when its process went away is still told as one that
    /// runs, and nobody goes on with it. It is paused, for the user to resume.
    async fn pause_left(&self) {
        let is_left = {
            let state = self.lock();
            state.has_goal() && state.is_idle()
        };
        if !is_left {
            return;
        }
        if let Err(error) = self.pause_goal().await {
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::open",
                %error,
                "ZCode didn't pause a goal nobody works on"
            );
        }
        self.wait_until(STATE_WAIT, |state| !state.has_goal()).await;
    }
}

impl Live {
    /// Learn what is in the conversation, and have it run on what it is to.
    async fn settle_in(
        &self,
        limit: Option<&Limit>,
        home: Option<PathBuf>,
    ) -> Result<SessionOpened, DriverError> {
        let shared = &self.shared;
        shared.api.follow(&shared.session, None).await.map_err(failed)?;
        let is_known = |state: &Conversation| state.rows.is_caught_up() || state.is_gone();
        if !shared.wait_until(SNAPSHOT_WAIT, is_known).await {
            let why = "ZCode didn't say what is in the session";
            return Err(DriverError::failed(transport_failure(why)));
        }
        if shared.lock().is_gone() {
            return Err(DriverError::failed(self.exited().await));
        }

        let initial = &self.open.initial_options;
        let wanted = {
            let state = shared.lock();
            opens_on(&state.catalog, &state.state().config, initial).map_err(request_failure)?
        };
        let switched = shared.switch(&wanted).await;
        let is_so = shared.is_switched(&wanted).await;
        let provider = shared.lock().state().config.provider.clone();
        if let Some(limit) = limit.filter(|limit| limit.provider != provider) {
            // It would run on somebody else's credit.
            switched.map_err(failed)?;
            let why = format!("ZCode didn't take the session to {}", limit.name);
            return Err(request_failure(why));
        }
        if !is_so {
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::open",
                error = ?switched.err(),
                "ZCode didn't take all of a session's options"
            );
        }

        if self.open.one_shot.is_none() {
            shared.find_goal().await;
            shared.pause_left().await;
            self.tell_menu(home).await;
        }
        let state = shared.lock();
        let config = &state.state().config;
        Ok(SessionOpened {
            session_id: shared.session.clone(),
            capabilities: declared_caps(),
            options: options(&state.catalog, config),
            initial_options: outcomes(initial, &state.catalog, config),
        })
    }

    /// Say what there is to type.
    async fn tell_menu(&self, home: Option<PathBuf>) {
        // Without a home there is nobody whose skills these would be.
        let skills = match home {
            Some(_) => {
                let cwd = self.open.cwd.clone();
                let read = tokio::task::spawn_blocking(move || menus::skills(&cwd));
                read.await.unwrap_or_default()
            }
            None => Vec::new(),
        };
        self.shared.update(|state| {
            vec![patch(SessionPatch {
                commands: Some(menus::menu(&state.commands, &skills)),
                ..SessionPatch::default()
            })]
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::{json, Value};

    use super::*;
    use crate::driver::fake::FakeHost;
    use crate::driver::Fence;
    use crate::drivers::zcode::scripted::{ScriptedPool, ScriptedServer};
    use crate::drivers::zcode::tests::{codeg_mcp, launch, opening};
    use crate::drivers::zcode::ZCodeFactory;
    use crate::drivers::CODEG_MCP_SERVER;

    /// A place on `server` for a user with the ZCode home `home`.
    fn place(server: &Arc<ScriptedServer>, home: &Path) -> Lease {
        Lease {
            home: Some(home.to_path_buf()),
            config: Some(home.join("cli/config.json")),
            ..server.lease()
        }
    }

    /// Open there what the user has as `session`, with Codeg's MCP server: its id
    /// at ZCode.
    async fn enter(lease: &Lease, session: &str) -> Result<String, DriverError> {
        let factory = ZCodeFactory::new(Arc::new(ScriptedPool::new()));
        let driver = factory.driver(Fence(1), launch(), FakeHost::new(Fence(1)).context());
        let open = OpenSession {
            mcp_servers: vec![codeg_mcp()],
            ..opening()
        };
        let target = Target::Existing(session.to_owned());
        let entered = driver.enter(lease, &open, None, target).await?;
        Ok(entered.0)
    }

    /// The same, on a place that is given up after it.
    async fn entered(server: &Arc<ScriptedServer>, home: &Path, session: &str) -> String {
        enter(&place(server, home), session).await.unwrap()
    }

    /// The MCP servers a session was opened with, each time, by their names.
    fn given(server: &ScriptedServer) -> Vec<Vec<String>> {
        let name = |server: &Value| server["name"].as_str().unwrap().to_owned();
        let names = |call: &Value| {
            call["mcp_servers"].as_array().unwrap().iter().map(name).collect()
        };
        server.calls_of("resume_session").iter().map(names).collect()
    }

    #[tokio::test]
    async fn a_session_is_open_in_one_conversation_only() {
        let home = tempfile::tempdir().unwrap();
        let server = Arc::new(ScriptedServer::new());
        let first = place(&server, home.path());
        enter(&first, "sess_1").await.unwrap();
        let calls = server.names().len();
        let error = enter(&place(&server, home.path()), "sess_1").await.unwrap_err();
        assert!(error.to_string().contains("already open"), "{error}");
        assert_eq!(server.names().len(), calls, "the first one keeps it");
    }

    #[tokio::test]
    async fn a_session_opens_without_the_users_mcp_servers_when_zcode_refuses_them() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("cli")).unwrap();
        let config = json!({ "mcp": { "servers": { "files": { "command": "files-mcp" } } } });
        std::fs::write(home.path().join("cli/config.json"), config.to_string()).unwrap();
        let server = Arc::new(ScriptedServer::new());
        entered(&server, home.path(), "sess_1").await;
        let codegs = vec![CODEG_MCP_SERVER.to_owned()];
        let both = vec![CODEG_MCP_SERVER.to_owned(), "files".to_owned()];
        assert_eq!(given(&server), std::slice::from_ref(&both));

        let refusal = |reason: &str| ApiError::Refused {
            reason: reason.to_owned(),
            message: "it is refused".to_owned(),
        };
        server.fail("resume_session", refusal("-32602"));
        entered(&server, home.path(), "sess_1").await;
        assert_eq!(given(&server), [both.clone(), both.clone(), codegs]);

        // Not for another reason: they would be missing without a cause.
        server.fail("resume_session", refusal("-32603"));
        enter(&place(&server, home.path()), "sess_1").await.unwrap_err();
        assert_eq!(given(&server).len(), 4);
        assert_eq!(given(&server).pop(), Some(both));
    }

    #[test]
    fn instructions_go_in_frames_that_hold_them() {
        assert_eq!(frames("Reply in French.").len(), 1);
        assert!(frames("Reply in French.")[0].contains("Reply in French."));
        assert!(frames(" ").is_empty());
        let long = ["x".repeat(20_000), "y".repeat(20_000)].join("\n\n");
        assert_eq!(frames(&long).len(), 2);
    }
}
