//! opencode driver: `open`. A server, and the session it runs.
//!
//! What there is to choose from is known only once the folder's plugins are
//! loaded, so that is waited for, and a while longer for a model the session may
//! run on. The MCP servers start beside it: the first message waits for them,
//! not the opening.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeg_protocol::agent::{
    Failure, FailureClass, InitialOption, NoticeSeverity, ResolvedLaunch, RewindSupport,
};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::client::{ApiError, ApiResult, ErrorTag, OpenCodeApi};
use super::events::{standing, Inbound, Standing};
use super::items::{Projector, ProjectorCx};
use super::limits::api_failure;
use super::options::{lacks_its_model, opens_on, options, outcomes, Catalog, Selection};
use super::server::Started;
use super::session::{
    lock, read_rows, run_actor, transport_failure, Connection, Shared, State, Subject,
};
use super::types::{
    new_session_id, GoalState, LocationRef, McpServerConfig, McpServerInfo, McpStatus,
    PermissionEffect, PermissionRule, SessionCreate, SessionInfo, SessionMessage, GLOBAL_PROJECT,
};
use super::{declared_caps, keeps_snapshots, rewind, Live, OpenCodeDriver};
use crate::acp::error::SOURCE_NOT_IN_EFFECT;
use crate::acp::opencode_source::Limit;
use crate::driver::process::LaunchSpec;
use crate::driver::shell::SessionTarget;
use crate::driver::{DriverError, McpServer, OpenSession, SessionOpened};
use crate::drivers::{error_output, CODEG_MCP_AUTO_ALLOWED, CODEG_MCP_SERVER};

/// How long a folder's plugins may take to load. They are there all at once, and
/// take a computer with much to do well over the usual second or two.
pub(crate) const PLUGINS_WAIT: Duration = Duration::from_secs(60);
/// How long a model may take to turn up after them.
const MODELS_WAIT: Duration = Duration::from_secs(5);
/// How long Codeg's MCP servers may take to start.
const MCP_WAIT: Duration = Duration::from_secs(10);
/// How often OpenCode is asked while something is waited for.
pub(super) const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// Why nothing can run while the plugins aren't there.
pub(crate) const STILL_LOADING: &str =
    "OpenCode hasn't finished loading its plugins. Try again in a moment.";

/// What Codeg's instructions go by among a session's.
const INSTRUCTIONS_KEY: &str = "codeg";

/// The session to open.
pub(super) enum Target {
    New,
    Existing {
        session: String,
        /// Its messages are shown again.
        replay: bool,
    },
}

/// The failure of a call to OpenCode.
pub(super) fn failed(error: ApiError) -> DriverError {
    DriverError::failed(api_failure(&error))
}

pub(super) fn request_failure(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

/// The server's process: the environment (removals first, then the launch's
/// variables) and the folder it runs in.
fn launch_spec(launch: &ResolvedLaunch, folder: &Path) -> LaunchSpec {
    let removed = launch.env_remove.iter().map(|name| (name.clone(), String::new()));
    let set = launch.env_set.iter().map(|(name, value)| (name.clone(), value.clone()));
    LaunchSpec {
        program: launch.program.clone(),
        args: launch.args.clone(),
        env: removed.chain(set).collect(),
        current_dir: Some(folder.to_path_buf()),
    }
}

/// What the folder `at` offers, and what the session runs on of it. Without any
/// model it is an error, unless the session `may_lack` one.
async fn choose(
    api: &dyn OpenCodeApi,
    at: &LocationRef,
    has: &Selection,
    initial: &[InitialOption],
    limit: Option<&Limit>,
    may_lack: bool,
) -> Result<(Catalog, Selection), DriverError> {
    let deadline = Instant::now() + PLUGINS_WAIT;
    let is_loaded = loop {
        if !api.plugins(at).await.map_err(failed)?.is_empty() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(LOOK_AGAIN).await;
    };
    let deadline = Instant::now() + MODELS_WAIT;
    loop {
        let catalog = Catalog::read(api, at).await.map_err(failed)?;
        let is_last = Instant::now() >= deadline;
        // A limited launch never has another provider's.
        let may_come = !is_last && limit.is_none() && lacks_its_model(&catalog, has, initial);
        match opens_on(&catalog, has, initial, limit) {
            Ok(selection) if !may_come => return Ok((catalog, selection)),
            Err(_) if is_last && may_lack => {
                let agent = has.agent.clone();
                return Ok((catalog, Selection { model: None, agent }));
            }
            // Without its plugins the lack of a model says nothing.
            Err(_) if is_last && !is_loaded => return Err(request_failure(STILL_LOADING)),
            Err(why) if is_last => {
                let mut failure = Failure::new(FailureClass::Request, why);
                if limit.is_some() {
                    failure.native_code = Some(SOURCE_NOT_IN_EFFECT.to_owned());
                }
                return Err(DriverError::failed(failure));
            }
            _ => tokio::time::sleep(LOOK_AGAIN).await,
        }
    }
}

/// The session `id`, which must be there.
async fn existing(api: &dyn OpenCodeApi, id: &str) -> Result<SessionInfo, DriverError> {
    api.session(id).await.map_err(|error| {
        let mut failure = api_failure(&error);
        if error.tag() == Some(ErrorTag::SessionNotFound) {
            failure.native_code = Some(SessionTarget::NOT_FOUND.to_owned());
        }
        DriverError::failed(failure)
    })
}

/// See to it that the session `info` is one of the folder `at`: that it works
/// there, or in another folder of the same project, such as a worktree. Any other
/// folder's plugins and settings are none the user opened it with.
async fn belongs(
    api: &dyn OpenCodeApi,
    info: &SessionInfo,
    at: &LocationRef,
) -> Result<(), DriverError> {
    let its = &info.location;
    if its == at || resolved(its).await == resolved(at).await {
        return Ok(());
    }
    let project = api.project(at).await.map_err(failed)?;
    if project != GLOBAL_PROJECT && info.project_id.as_ref() == Some(&project) {
        return Ok(());
    }
    Err(request_failure(format!(
        "The session belongs to another folder ({}) and can't be opened in {}",
        its.directory, at.directory
    )))
}

/// The folder `at`, whatever links lead there.
async fn resolved(at: &LocationRef) -> PathBuf {
    let folder = PathBuf::from(&at.directory);
    tokio::fs::canonicalize(&folder).await.unwrap_or(folder)
}

/// What the session `info` is set to.
fn selection_of(info: &SessionInfo) -> Selection {
    Selection {
        model: info.model.clone(),
        agent: info.agent.clone(),
    }
}

/// Set `session`, which runs on `has`, to `wanted`.
async fn select(
    api: &dyn OpenCodeApi,
    session: &str,
    has: &Selection,
    wanted: &Selection,
) -> ApiResult<()> {
    if let Some(model) = wanted.model.as_ref().filter(|_| wanted.model != has.model) {
        api.select_model(session, model).await?;
    }
    if let Some(agent) = wanted.agent.as_ref().filter(|_| wanted.agent != has.agent) {
        api.select_agent(session, agent).await?;
    }
    Ok(())
}

/// codeg-mcp's tools that run without asking ([`CODEG_MCP_AUTO_ALLOWED`]), when
/// it is among `servers`. OpenCode takes them with a new session only.
fn allowed(servers: &[McpServer]) -> Vec<PermissionRule> {
    let is_codegs = |server: &McpServer| McpServerConfig::of(server).0 == CODEG_MCP_SERVER;
    if !servers.iter().any(is_codegs) {
        return Vec::new();
    }
    let tools = CODEG_MCP_AUTO_ALLOWED.iter();
    let rules = tools.map(|tool| PermissionRule {
        action: format!("{CODEG_MCP_SERVER}_{tool}"),
        resource: "*".to_owned(),
        effect: PermissionEffect::Allow,
    });
    rules.collect()
}

/// A session as it is before the driver takes it on.
pub(super) struct Found {
    pub info: SessionInfo,
    /// The place of its latest event.
    pub seq: u64,
    pub rows: Vec<SessionMessage>,
    pub standing: Standing,
    pub goal: Option<GoalState>,
}

impl Found {
    /// What there is of `info`, whose events are read from before on.
    pub(super) async fn read(api: &dyn OpenCodeApi, info: SessionInfo) -> ApiResult<Self> {
        let places = std::slice::from_ref(&info.location);
        Ok(Self {
            seq: api.last_seq(&info.id).await.ok().flatten().unwrap_or_default(),
            rows: read_rows(api, &info.id).await?,
            standing: standing(api, &info.id, places).await?,
            goal: api.goal(&info.location, &info.id).await.ok().flatten(),
            info,
        })
    }

    /// The session, on `selection` of what its folder offers, its items keyed
    /// under the segment of `open`.
    pub(super) fn state(
        &self,
        driver: &OpenCodeDriver,
        open: &OpenSession,
        chosen: (Catalog, Selection),
    ) -> State {
        let at = self.info.location.clone();
        let mut state = driver.state(self.info.id.clone(), at, open, chosen);
        state.title = self.info.title.clone();
        state.seq = self.seq;
        state
    }
}

impl OpenCodeDriver {
    /// A session `id` in the folder `at`.
    fn state(
        &self,
        id: String,
        at: LocationRef,
        open: &OpenSession,
        (catalog, selection): (Catalog, Selection),
    ) -> State {
        let projector = Projector::new(ProjectorCx {
            segment: open.segment.clone(),
            session: id.clone(),
            directory: at.directory.clone().into(),
            binding: self.launch.credential_binding.clone(),
        });
        State::new(Subject {
            session: id,
            at,
            projector,
            catalog,
            selection,
        })
    }

    /// Start a server and open `target` on it.
    pub(super) async fn open(
        &self,
        open: OpenSession,
        target: Target,
    ) -> Result<SessionOpened, DriverError> {
        // One text is written with OpenCode's own configuration. Opening the
        // conversation's folder for it would pause the goals that other servers
        // run there.
        let folder = match open.one_shot {
            Some(_) => std::env::temp_dir(),
            None => open.cwd.clone(),
        };
        let started = self
            .starter
            .start(&launch_spec(&self.launch, &folder))
            .await
            .map_err(|error| DriverError::failed(transport_failure(error.to_string())))?;
        let server = Arc::clone(&started.server);
        *lock(&self.started) = Some(Arc::clone(&server));
        error_output::share(&self.ctx.events, &started.stderr);
        let at = LocationRef::new(folder.to_string_lossy());
        let opened = match open.one_shot {
            Some(_) => self.open_one_shot(started, open, at).await,
            None => self.open_session(started, open, at, target).await,
        };
        match opened {
            Ok((opened, live)) => {
                self.live.send_replace(Some(live));
                Ok(opened)
            }
            Err(error) => {
                server.stop().await;
                Err(error)
            }
        }
    }

    /// No session of OpenCode's, only what a text is written on.
    async fn open_one_shot(
        &self,
        started: Started,
        open: OpenSession,
        at: LocationRef,
    ) -> Result<(SessionOpened, Arc<Live>), DriverError> {
        let limit = Limit::of(&self.launch.env_set, false);
        let (has, initial) = (Selection::default(), &open.initial_options);
        let api = started.api.as_ref();
        let chosen = choose(api, &at, &has, initial, limit.as_ref(), false).await?;
        let mut state = self.state(new_session_id(), at, &open, chosen);
        state.one_shot = true;
        let shared = self.connect(&started, state);
        Ok(run(shared, started.inbound, open, limit))
    }

    async fn open_session(
        &self,
        started: Started,
        open: OpenSession,
        at: LocationRef,
        target: Target,
    ) -> Result<(SessionOpened, Arc<Live>), DriverError> {
        let api = started.api.as_ref();
        let (known, replay) = match target {
            Target::New => (None, false),
            Target::Existing { session, replay } => {
                let info = existing(api, &session).await?;
                belongs(api, &info, &at).await?;
                (Some(info), replay)
            }
        };
        let limit = Limit::of(&self.launch.env_set, known.is_some());
        let has = known.as_ref().map_or_else(Selection::default, selection_of);
        // One that exists goes on where it was.
        let at = known.as_ref().map_or(at, |info| info.location.clone());
        let is_new = known.is_none();
        // One that exists can be read all the same. A message to it is told what
        // is the matter ([`Live::settle_model`]).
        let may_lack = !is_new && limit.is_none();
        let initial = &open.initial_options;
        let chosen = choose(api, &at, &has, initial, limit.as_ref(), may_lack).await?;
        let info = match known {
            Some(info) => {
                select(api, &info.id, &has, &chosen.1).await.map_err(failed)?;
                info
            }
            None => {
                let create = SessionCreate {
                    id: new_session_id(),
                    agent: chosen.1.agent.clone(),
                    model: chosen.1.model.clone(),
                    location: Some(at),
                    permissions: allowed(&open.mcp_servers),
                    ..SessionCreate::default()
                };
                api.create_session(&create).await.map_err(failed)?
            }
        };

        let (session, at) = (info.id.clone(), info.location.clone());
        started.server.follow(&session, &at);
        let mut problem = None;
        if let Some(text) = &open.instructions {
            let set = api.set_instructions(&session, INSTRUCTIONS_KEY, text).await;
            problem = set.err();
        }
        let mut found = match Found::read(api, info).await {
            Ok(found) => found,
            Err(error) => {
                if is_new {
                    let _ = api.delete_session(&session).await;
                }
                return Err(failed(error));
            }
        };
        let (commands, skills) = tokio::join!(api.commands(&at), api.skills(&at));
        let keeps_files = keeps_snapshots(api, &at).await.unwrap_or(false);

        let mut state = found.state(self, &open, chosen);
        state.commands = commands.unwrap_or_default();
        state.skills = skills.unwrap_or_default();
        state.fresh = is_new;
        state.unmounted = true;
        if replay {
            found.standing.messages = vec![(session, found.rows.clone())];
        }
        let shared = self.connect(&started, state);
        shared.opened(&found.standing, &found.rows, found.goal);
        shared.update(|state| {
            let shown = state.staged(found.info.revert.as_ref());
            let problem = problem.map(|error| {
                let text = format!("OpenCode didn't take Codeg's instructions: {error}");
                state.notice(NoticeSeverity::Warning, text)
            });
            shown.into_iter().chain(problem).collect()
        });
        let (mut opened, live) = run(shared, started.inbound, open, limit);
        if !keeps_files {
            let rewind = opened.capabilities.rewind;
            opened.capabilities.rewind = rewind.min(RewindSupport::Conversation);
        }
        if !is_new {
            let info = &found.info;
            let staged = info.revert.as_ref().map(|revert| &revert.message_id);
            if staged.is_none_or(|message| !rewind::is_ours(&info.id, message)) {
                // One of Codeg's from before was decided meanwhile.
                rewind::forget(&info.id);
            }
            // One that stays staged is looked at again before a message.
            let _ = live.unstage().await;
        }
        let mounting = Arc::clone(&live);
        tokio::spawn(async move { mounting.mount().await });
        Ok((opened, live))
    }

    fn connect(&self, started: &Started, state: State) -> Arc<Shared> {
        let connection = Connection {
            fence: self.fence,
            ctx: self.ctx.clone(),
            binding: self.launch.credential_binding.clone(),
            api: Arc::clone(&started.api),
            server: Arc::clone(&started.server),
            instance: self.launch.instance.to_string(),
        };
        Shared::new(connection, state)
    }
}

/// Read what the server says from here on, and tell what was opened.
fn run(
    shared: Arc<Shared>,
    inbound: mpsc::UnboundedReceiver<Inbound>,
    open: OpenSession,
    limit: Option<Limit>,
) -> (SessionOpened, Arc<Live>) {
    let opened = {
        let state = shared.lock();
        SessionOpened {
            session_id: state.session.clone(),
            capabilities: declared_caps(),
            options: options(&state.catalog, &state.selection),
            initial_options: outcomes(&open.initial_options, &state.selection, limit.is_some()),
        }
    };
    let (ended_tx, ended) = watch::channel(None);
    tokio::spawn(run_actor(Arc::clone(&shared), inbound, ended_tx));
    let live = Live {
        shared,
        open,
        limit,
        mounted: tokio::sync::Mutex::default(),
        ended,
    };
    (opened, Arc::new(live))
}

impl Live {
    /// See to it that the session has a model to run on: one that was opened while
    /// the folder offered none takes what there is by now.
    pub(super) async fn settle_model(&self) -> Result<(), DriverError> {
        let shared = &self.shared;
        let (session, at) = {
            let state = shared.lock();
            if state.selection.model.is_some() {
                return Ok(());
            }
            (state.session.clone(), state.at.clone())
        };
        let api = shared.api.as_ref();
        let has = selection_of(&existing(api, &session).await?);
        let catalog = Catalog::read(api, &at).await.map_err(failed)?;
        let selection = opens_on(&catalog, &has, &[], None).map_err(request_failure)?;
        select(api, &session, &has, &selection).await.map_err(failed)?;
        shared.update(|state| {
            state.catalog = catalog;
            state.select(selection)
        });
        Ok(())
    }

    /// See to it that Codeg's MCP servers run in the session's folder, and wait
    /// until they do: OpenCode drops them with the folder's services.
    pub(super) async fn mount(&self) {
        if self.open.mcp_servers.is_empty() {
            return;
        }
        let mut mounted = self.mounted.lock().await;
        let at = {
            let mut state = self.shared.lock();
            if !std::mem::take(&mut state.unmounted) {
                return;
            }
            state.at.clone()
        };
        let api = self.shared.api.as_ref();
        // One that is there already and isn't Codeg's has to go.
        let there = match mounted.as_ref() == Some(&at) {
            true => api.mcp_servers(&at).await.unwrap_or_default(),
            false => Vec::new(),
        };
        let runs = |name: &str| {
            let up = |server: &McpServerInfo| {
                matches!(server.status, McpStatus::Connected | McpStatus::Pending)
            };
            there.iter().any(|server| server.name == name && up(server))
        };
        let mut added = Vec::new();
        let mut problems = Vec::new();
        for server in &self.open.mcp_servers {
            let (name, config) = McpServerConfig::of(server);
            if runs(name) {
                continue;
            }
            match api.add_mcp_server(&at, name, &config).await {
                Ok(()) => added.push(name),
                Err(error) => problems.push(format!("{name}: {error}")),
            }
        }
        problems.extend(started_up(api, &at, &added).await);
        *mounted = Some(at);
        for problem in problems {
            let text = format!("OpenCode can't use an MCP server Codeg gave it: {problem}");
            self.shared
                .update(|state| vec![state.notice(NoticeSeverity::Warning, text)]);
        }
    }
}

/// Wait until the MCP servers `names` have started: what is wrong with those
/// that haven't.
async fn started_up(api: &dyn OpenCodeApi, at: &LocationRef, names: &[&str]) -> Vec<String> {
    let deadline = Instant::now() + MCP_WAIT;
    while !names.is_empty() {
        let Ok(mut servers) = api.mcp_servers(at).await else {
            break;
        };
        servers.retain(|server| names.contains(&server.name.as_str()));
        let pending = servers.iter().any(|server| server.status == McpStatus::Pending);
        if !pending || Instant::now() >= deadline {
            return servers.iter().filter_map(problem).collect();
        }
        tokio::time::sleep(LOOK_AGAIN).await;
    }
    Vec::new()
}

/// Why the tools of `server` aren't there.
fn problem(server: &McpServerInfo) -> Option<String> {
    let why = match &server.status {
        McpStatus::Failed { error } | McpStatus::NeedsAuth { error } => error.as_str(),
        McpStatus::Disabled => "it is turned off",
        McpStatus::Pending => "it takes too long to start",
        McpStatus::Connected | McpStatus::Unknown => return None,
    };
    Some(format!("{}: {why}", server.name))
}
