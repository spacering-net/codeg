//! The agent's processes under one ACP connection: what starts one for a
//! launch ([`Recipe`]), and the thread that runs them one after another
//! ([`AgentThread`]).
//!
//! A move of the conversation replaces the process and nothing else: the
//! connection, its state, its transcript and an open turn stay. What the old
//! process had open or running ends with it ([`AgentThread::leave_process`]).

use agent_client_protocol::DynConnectTo;
use codeg_protocol::agent::{
    InitialOption, InitialOptionOutcome, InitialOptionResult, OptionKind, OptionValue,
    ResolvedLaunch,
};
use futures::future::{FutureExt, LocalBoxFuture};
use futures::stream::{FuturesUnordered, StreamExt};

use super::held_turn::HeldTurn;
use super::session_host::{remember_models, SessionHost};
use super::*;
use crate::acp::dialect::{AcpDialect, Spawn};
use crate::acp::ext_launch::LaunchExtensions;
use crate::acp::ext_permission::PermissionSettlement;
use crate::acp::types::async_task_state_is_terminal;
use crate::driver::shell::{AcpOrder, HostError, SessionSwap, SessionTarget};
use crate::driver::turn::SessionEnd;

/// How long the old process gets to end before it is killed once more.
const EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a process that takes another's place gets until its session is
/// open: a turn and the messages sent meanwhile wait for it. An agent that
/// loads a long conversation reads all of it first.
const REPLACE_WAIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 5 } else { 180 });

/// Stands in for the agent's process in tests: what a launch connects to.
#[cfg(test)]
pub(crate) type ScriptedAgent =
    Arc<dyn Fn(&ResolvedLaunch) -> DynConnectTo<Client> + Send + Sync>;

// ---------------------------------------------------------------------------
// Starting one
// ---------------------------------------------------------------------------

/// What every process of a connection is started with, whatever launch it
/// runs on.
pub(super) struct Recipe {
    pub(super) agent_type: AgentType,
    /// The directory of the launch settings, the process and the session.
    pub(super) cwd: PathBuf,
    pub(super) extensions: LaunchExtensions,
    /// Fixed by the owner at creation; an adapter reads it from its launch
    /// environment (`apply_prompt_suggestion_env_policy`).
    pub(super) wants_prompt_suggestions: bool,
    /// The running process's pid ([`AgentConnection::child_pid`]).
    pub(super) child_pid: Arc<std::sync::atomic::AtomicU32>,
    /// The agent's last stderr output, filled by the `with_debug` callback
    /// `build_agent` installs and read when a turn ends with nothing said.
    pub(super) stderr_tail: Arc<StderrTail>,
    #[cfg(test)]
    pub(super) scripted: Option<ScriptedAgent>,
}

/// A process ready to be connected to, and what of its environment the
/// connection needs.
pub(super) struct Process {
    agent: DynConnectTo<Client>,
    terminal_base_env: BTreeMap<String, String>,
    fs_policy: FsAccessPolicy,
    host_tools: HostToolsPolicy,
    /// For finding the config file its MCP servers are read from
    /// (`load_mcp_servers_for_agent_with_env`).
    mcp_env: crate::parsers::AgentEnv,
}

/// The environment of one launch.
struct LaunchEnv {
    runtime: BTreeMap<String, String>,
    /// The view the agent's launch knobs are read from.
    knobs: BTreeMap<String, String>,
    /// The built-in CLI this launch runs: the agent itself for a built-in, the
    /// product a custom agent's recipe launches for a custom one (see
    /// `acp::agent_family`). The knobs are read by it; everything that
    /// identifies the AGENT (the scratch dir, the settings row) keeps the
    /// custom identity.
    family: AgentType,
}

impl LaunchEnv {
    fn dialect(&self) -> &'static dyn AcpDialect {
        crate::acp::dialect::dialect_for_family(self.family)
    }

    fn spawn<'a>(&'a self, recipe: &'a Recipe, session_id: Option<&'a str>) -> Spawn<'a> {
        Spawn {
            agent: recipe.agent_type,
            family: self.family,
            knob_env: &self.knobs,
            runtime_env: &self.runtime,
            cwd: &recipe.cwd,
            session_id,
        }
    }
}

impl Recipe {
    fn env(&self, launch: &ResolvedLaunch) -> LaunchEnv {
        let agent_type = self.agent_type;
        let runtime = acp_spawn_env(launch);
        let family = crate::acp::agent_family::builtin_family(agent_type);
        // The same knob view `build_agent` launches with (the recipe's env plus
        // the row for a custom agent, the launch's own env for a built-in), so
        // what the handshake assumes matches what the child was started with.
        //
        // For a custom agent that view starts from the env `build_agent` is
        // handed (the row plus the launch's extension overrides), so the auth
        // method the handshake asks for is the one the child was started with.
        let knobs = if agent_type.is_custom() {
            let meta = registry::get_agent_meta(agent_type);
            let launch_env = crate::acp::ext_launch::agent_env(&runtime, &self.extensions);
            launch_knob_env(agent_type, family, &meta.distribution, &launch_env).into_owned()
        } else {
            runtime.clone()
        };
        LaunchEnv {
            runtime,
            knobs,
            family,
        }
    }

    /// A custom agent that is Claude Code's adapter.
    fn is_claude_adapter(&self) -> bool {
        crate::acp::reported_usage::is_official_claude_adapter(
            self.agent_type,
            &registry::get_agent_meta(self.agent_type).distribution,
        )
    }

    /// What `launch` freezes for the session its process opens, `session_id`
    /// or a new one: the emit path and the preference replay read it.
    pub(super) fn note_launch(
        &self,
        launch: &ResolvedLaunch,
        session_id: Option<&str>,
        state: &mut SessionState,
    ) {
        let env = self.env(launch);
        state.env_pinned_config_option_ids =
            env_pinned_config_option_ids(self.agent_type, &env.knobs);
        // Whose sign-in, quota and limits the agent will tell about. A custom
        // agent that is Claude Code's adapter was bound to the Claude login its
        // row names, which the recipe's own env can change. Any other custom
        // agent is bound to itself, recipe included.
        let started = if self.is_claude_adapter() {
            std::borrow::Cow::Borrowed(&env.knobs)
        } else {
            crate::acp::ext_launch::agent_env(&env.runtime, &self.extensions)
        };
        state.standard = StandardSession::default();
        state.standard.launch = Some(LaunchIdentity::of(launch, &env.runtime, &started));
        // The dialect's launch facts (the sign-in it asks for, the store its
        // history lives in).
        env.dialect()
            .seed_session_state(&env.spawn(self, session_id), state);
    }

    /// Get a process for `launch` ready. It starts when it is connected to.
    pub(super) async fn start(
        &self,
        launch: &ResolvedLaunch,
        session_id: Option<&str>,
        state: &Arc<RwLock<SessionState>>,
        emitter: &EventEmitter,
    ) -> Result<Process, AcpError> {
        let env = self.env(launch);
        let agent_type = self.agent_type;
        // The dialect's own pre-launch work (Hermes aligns its `.env` with its
        // config). Best-effort; never blocks launch.
        if let Some(work) = env.dialect().before_spawn(&env.spawn(self, session_id)) {
            work.await;
        }
        let agent = self.connect(launch, &env, state, emitter).await?;
        let mut terminal_base_env = terminal_env_from_runtime(&env.runtime);
        // Also surface a codeg-installed OfficeCLI on the terminal's PATH: agents
        // run office skills' `officecli …` through this `terminal/create` tool,
        // not as a child of the agent process, so the agent-env injection alone
        // wouldn't reach them right after install (before install.ps1's User-PATH
        // change lands).
        prepend_officecli_path(&mut terminal_base_env);
        prepend_own_cli_path(&mut terminal_base_env);
        Ok(Process {
            agent,
            terminal_base_env,
            // Built here because they need the launch's full environment: a
            // relocation like `GROK_HOME` must move the allowed root along with
            // the agent's state, and only the git credential keys survive into
            // `terminal_base_env`.
            fs_policy: FsAccessPolicy::from_env(&self.cwd, agent_type, &env.runtime),
            // Whether codeg hosts the `fs/*` + `terminal/*` channels at all, or
            // hands them back to the agent so the agent's OWN sandbox covers
            // them (#436).
            host_tools: HostToolsPolicy::from_env(&env.runtime),
            // A `CODEX_HOME` or `CLAUDE_CONFIG_DIR` in the per-agent env moves
            // the file.
            mcp_env: crate::parsers::AgentEnv::from_overrides(env.runtime),
        })
    }

    async fn connect(
        &self,
        #[cfg_attr(not(test), allow(unused_variables))] launch: &ResolvedLaunch,
        env: &LaunchEnv,
        state: &Arc<RwLock<SessionState>>,
        emitter: &EventEmitter,
    ) -> Result<DynConnectTo<Client>, AcpError> {
        #[cfg(test)]
        if let Some(scripted) = &self.scripted {
            return Ok(scripted(launch));
        }
        let agent_type = self.agent_type;
        // Extension seam (§7.2, D7): the launch's extension env reaches the
        // process here; the config fingerprint stays on the launch's own.
        let process_env = crate::acp::ext_launch::agent_env(&env.runtime, &self.extensions);
        // Per-launch temp directory, created BEFORE the spawn because it has to
        // exist by the time the child looks: a self-extracting agent binary
        // creates only its own leaf under whatever `TMP` names, so pointing at a
        // directory that is not there yet is a failed launch rather than a
        // graceful fallback. `None` (isolation off, not applied to this agent on
        // this platform, or the directory could not be created) means the child
        // inherits the ambient temp dir exactly as it did before.
        let scratch = crate::acp::scratch_dir::create(agent_type);
        let agent = match build_agent(
            agent_type,
            &process_env,
            &self.cwd,
            &self.stderr_tail,
            scratch.as_ref().map(|s| s.path()),
            self.wants_prompt_suggestions,
        )
        .await
        {
            Ok(agent) => agent,
            Err(e) => {
                // No process was spawned, so nothing will ever fire `on_exit`
                // for it. Hand the directory back here or it waits for a sweep.
                if let Some(scratch) = scratch {
                    scratch.release();
                }
                return Err(e);
            }
        };
        // A custom agent that is the official claude-agent-acp reports its
        // account's rate limits as it goes: note which usage report they belong
        // to and the login it starts on. Off the launch path — it reads the
        // keychain. The env is the one the process actually gets (extension env
        // on top), so the binding reads the login the agent itself uses.
        // An extension's agent is left out: its declaration's own env (which can
        // name another login) is applied inside `ext_agent`, out of sight here,
        // and the usage page lists no extension agents anyway.
        if !agent_type.is_extension_agent() && self.is_claude_adapter() {
            crate::driver::shell::bind_usage_limits(
                state,
                emitter,
                agent_type,
                process_env.into_owned(),
            );
        }
        let agent = agent
            // The shutdown path `kill_tree`s this pid synchronously, as a
            // backstop when the connection's thread is torn down by process exit
            // before `ChildGuard::drop` can run.
            .on_spawn({
                let child_pid = Arc::clone(&self.child_pid);
                move |pid| child_pid.store(pid, Ordering::SeqCst)
            })
            // Paired with `on_spawn`: publish 0 again once the process has been
            // reaped, so the shutdown backstop can never `kill_tree` a pid the OS
            // has already handed to someone else. Fires ONLY on a real reap — a
            // connection that merely ended keeps its pid published, because
            // `driver::process`'s `ChildGuard` signals the tree without waiting
            // and the agent may still be running.
            //
            // That "only on a real reap" is also why the scratch directory is
            // released HERE and not from `ConnectionCleanupGuard`: the guard drops
            // when the driver thread unwinds, which can be well before the agent is
            // actually gone. Even so a reaped parent does not prove its descendants
            // let go of the extracted files, so `release` retries on a ladder rather
            // than deleting once and hoping.
            //
            // If this callback is instead DROPPED without ever firing — a
            // connection that never reported a reap — `LaunchScratch`'s own `Drop`
            // performs the same cleanup and logs that it had to. Nothing here is
            // the last line of defence.
            .on_exit({
                let child_pid = Arc::clone(&self.child_pid);
                // `on_exit` is `Fn`, so the one-shot move needs interior mutability.
                let scratch = std::sync::Mutex::new(scratch);
                move || {
                    child_pid.store(0, Ordering::SeqCst);
                    if let Ok(mut held) = scratch.lock() {
                        if let Some(scratch) = held.take() {
                            scratch.release();
                        }
                    }
                }
            });
        Ok(DynConnectTo::new(agent))
    }

    /// Wait for the process to end, killing it when it takes too long; whether
    /// it did.
    async fn ended(&self) -> bool {
        let gone = || self.child_pid.load(Ordering::SeqCst) == 0;
        let until = tokio::time::Instant::now() + EXIT_WAIT;
        while !gone() {
            if tokio::time::Instant::now() >= until {
                let child_pid = Arc::clone(&self.child_pid);
                let _ = tokio::task::spawn_blocking(move || {
                    crate::acp::manager::kill_tree_and_wait(&child_pid)
                })
                .await;
                return gone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Running them
// ---------------------------------------------------------------------------

/// The session a process opens: which, and with what.
pub(super) struct Opens {
    pub(super) session_id: Option<String>,
    pub(super) mode_id: Option<String>,
    pub(super) config_values: BTreeMap<String, String>,
}

impl Opens {
    /// As a swap asks for it. An agent with config options shows its mode as
    /// one of them (`mode_is_option`), and takes it there.
    fn of(swap: &SessionSwap, mode_is_option: bool) -> Self {
        let mut mode_id = None;
        let mut config_values = BTreeMap::new();
        for InitialOption { id, value } in &swap.initial_options {
            let value = text_of(value);
            if id == MODE_OPTION_ID {
                mode_id = Some(value.clone());
                if !mode_is_option {
                    continue;
                }
            }
            config_values.insert(id.clone(), value);
        }
        let session_id = match &swap.session {
            SessionTarget::New => None,
            SessionTarget::Load { session_id, .. }
            | SessionTarget::Resume { session_id, .. }
            | SessionTarget::Copied { session_id, .. } => Some(session_id.clone()),
        };
        Self {
            session_id,
            mode_id,
            config_values,
        }
    }

    /// The other way round: what the connection itself opened with.
    pub(super) fn options(&self) -> Vec<InitialOption> {
        let mode = self
            .mode_id
            .iter()
            .filter(|_| !self.config_values.contains_key(MODE_OPTION_ID))
            .map(|mode_id| (MODE_OPTION_ID, mode_id));
        self.config_values
            .iter()
            .map(|(id, value)| (id.as_str(), value))
            .chain(mode)
            .map(|(id, value)| InitialOption {
                id: id.to_owned(),
                value: OptionValue::String(value.clone()),
            })
            .collect()
    }
}

/// The thread of one ACP connection: its agent's process, and whichever a move
/// of the conversation puts in its place.
pub(super) struct AgentThread {
    pub(super) recipe: Recipe,
    pub(super) working_dir: Option<String>,
    pub(super) host: Arc<SessionHost>,
    pub(super) mirror: Arc<Mirror>,
    /// [`AgentConnection::handshake`]: the connection is let go.
    pub(super) handshake: CancellationToken,
    pub(super) terminal_shell_config: TerminalShellRuntimeConfig,
    pub(super) delegation: Option<DelegationInjection>,
}

impl AgentThread {
    fn shell(&self) -> &ConnectionShell {
        &self.host.shell
    }

    fn state(&self) -> &Arc<RwLock<SessionState>> {
        &self.host.state
    }

    fn held_turn(&self) -> HeldTurn<'_> {
        HeldTurn {
            shell: self.shell(),
            state: self.state(),
            emitter: &self.host.emitter,
            agent_type: self.recipe.agent_type,
            delegation: self.delegation.as_ref(),
        }
    }

    /// Run `process` for the session it `opens`, then whatever takes its place,
    /// until the connection ends.
    pub(super) async fn run(&mut self, process: Process, opens: Opens) -> Result<(), AcpError> {
        let mut result = self.attend(async move { Ok(process) }, &opens).await;
        loop {
            // Said to the session once.
            self.recipe.extensions.notices.clear();
            if self.shell().is_releasing() {
                if let Err(e) = result {
                    tracing::warn!(target: "codeg_lib::acp::connection",
                        "[ACP][{}] the agent ended with an error as it was let go of: {e}",
                        self.shell().connection_id()
                    );
                }
                let mode = self.mode().await;
                self.leave_process().await;
                self.shell().released(mode);
            } else if self.shell().opens_swap() && !self.handshake.is_cancelled() {
                let error = result.err().unwrap_or_else(|| {
                    AcpError::protocol("the agent ended before its session was open")
                });
                self.leave_process().await;
                self.shell().refuse_open(error);
            } else {
                return result;
            }
            let Some(swap) = self.wait_for_open().await? else {
                return Ok(());
            };
            let opens = Opens::of(&swap, self.mode_is_option().await);
            result = self
                .attend(self.start(&swap, opens.session_id.as_deref()), &opens)
                .await;
        }
    }

    /// The mode the agent is in.
    async fn mode(&self) -> Option<String> {
        let state = self.state().read().await;
        let mode = state.modes.as_ref().map(|modes| modes.current_mode_id.clone());
        mode.filter(|mode| !mode.is_empty())
    }

    /// Whether the agent offers its modes among its config options.
    async fn mode_is_option(&self) -> bool {
        let state = self.state().read().await;
        let offered = state.config_options.as_deref().unwrap_or_default();
        offered.iter().any(|option| option.id == MODE_OPTION_ID)
    }

    /// Run the process `starting` gets ready. While it opens its session in
    /// another's place nothing else answers the connection's commands: the
    /// prompts wait, and the rest is served here. One that takes longer than
    /// [`REPLACE_WAIT`] for it is given up on.
    async fn attend(
        &self,
        starting: impl std::future::Future<Output = Result<Process, AcpError>>,
        opens: &Opens,
    ) -> Result<(), AcpError> {
        let shell = self.shell();
        let mut run = Box::pin(async move { self.run_process(starting.await?, opens).await });
        let mut overdue = std::pin::pin!(tokio::time::sleep(REPLACE_WAIT));
        // Polled next to the process: what it holds of the state's lock, it
        // gives back only as it goes on.
        let mut beside: FuturesUnordered<LocalBoxFuture<'_, ()>> = FuturesUnordered::new();
        let result = loop {
            tokio::select! {
                biased;
                order = shell.while_opening(shell.next_order()) => {
                    if let AcpOrder::Settled(record, held) = order {
                        let held_turn = self.held_turn();
                        beside.push(
                            async move { held_turn.settled(*record, held).await }.boxed_local(),
                        );
                    }
                }
                command = shell.while_opening(shell.next_command(Take::StopFirst)),
                    if !self.handshake.is_cancelled() =>
                {
                    match command {
                        None | Some(ConnectionCommand::Disconnect) => self.handshake.cancel(),
                        Some(command) => beside.push(self.control(command).boxed_local()),
                    }
                }
                Some(()) = beside.next(), if !beside.is_empty() => {}
                result = &mut run => break result,
                () = shell.while_opening(overdue.as_mut()) => {
                    break Err(AcpError::protocol(format!(
                        "the agent didn't open its session within {} seconds",
                        REPLACE_WAIT.as_secs()
                    )));
                }
            }
        };
        // The process ends with it, and what it held is free.
        drop(run);
        while beside.next().await.is_some() {}
        result
    }

    async fn run_process(&self, process: Process, opens: &Opens) -> Result<(), AcpError> {
        run_connection(
            process.agent,
            self.shell().connection_id().to_owned(),
            self.recipe.agent_type,
            self.working_dir.clone(),
            opens.session_id.clone(),
            self.shell(),
            self.handshake.clone(),
            self.host.emitter.clone(),
            Arc::clone(self.state()),
            process.terminal_base_env,
            self.terminal_shell_config.clone(),
            opens.mode_id.clone(),
            opens.config_values.clone(),
            self.delegation.clone(),
            process.fs_policy,
            process.host_tools,
            process.mcp_env,
            Arc::clone(&self.recipe.stderr_tail),
            &self.recipe.extensions,
        )
        .await
    }

    /// Another process, for `swap`: what its launch freezes takes the place of
    /// what the last one's did.
    async fn start(
        &self,
        swap: &SessionSwap,
        session_id: Option<&str>,
    ) -> Result<Process, AcpError> {
        if self.recipe.child_pid.load(Ordering::SeqCst) != 0 {
            return Err(AcpError::protocol(
                "the agent's last process is still running, so no other can start",
            ));
        }
        let had_commands = {
            let mut state = self.state().write().await;
            self.recipe.note_launch(&swap.launch, session_id, &mut state);
            state.usage_limits_binding = None;
            // Closed with the last process.
            state.ext_host_tools = Default::default();
            !state.available_commands.is_empty()
        };
        self.mirror.process_starts(&swap.launch, &swap.segment);
        if had_commands {
            let commands = Vec::new();
            self.tell(AcpEvent::AvailableCommands { commands }).await;
        }
        self.recipe
            .start(&swap.launch, session_id, self.state(), &self.host.emitter)
            .await
    }

    /// Stand without a process until the next one is asked for; `None` when the
    /// connection is let go instead.
    async fn wait_for_open(&self) -> Result<Option<Box<SessionSwap>>, AcpError> {
        let shell = self.shell();
        loop {
            tokio::select! {
                biased;
                order = shell.next_order() => match order {
                    AcpOrder::Open(swap) => return Ok(Some(swap)),
                    AcpOrder::Settled(record, held) => {
                        self.held_turn().settled(*record, held).await;
                    }
                    // The shell answers both itself while no session is open.
                    AcpOrder::Release(_) | AcpOrder::Attempt(_) => {}
                },
                command = shell.next_command(Take::StopFirst) => match command {
                    None | Some(ConnectionCommand::Disconnect) => return Ok(None),
                    Some(command) => self.control(command).await,
                },
                () = tokio::time::sleep_until(shell.released_until()) => {
                    return Err(AcpError::protocol(HostError::Abandoned.to_string()));
                }
            }
        }
    }

    /// A control command while no session is there to take it.
    async fn control(&self, command: ConnectionCommand) {
        match command {
            // What it answers went with the process that asked.
            ConnectionCommand::RespondPermission { reply, .. } => {
                let _ = reply.send(PermissionSettlement::NotFound);
            }
            ConnectionCommand::RespondPermissionDecision { reply, .. } => {
                let _ = reply.send((PermissionSettlement::NotFound, None));
            }
            ConnectionCommand::StopAsyncTask { reply, .. } => {
                let _ = reply.send(Ok(false));
            }
            command if command.stops_turn() => self.held_turn().stop(command).await,
            _ => {}
        }
    }

    async fn tell(&self, event: AcpEvent) {
        emit_with_state(self.state(), &self.host.emitter, event).await;
    }

    /// The process ended, or is to: wait until it is gone, and end what it had
    /// open or running. The children it delegated to run on, as they do past a
    /// turn's end.
    async fn leave_process(&self) {
        let conn_id = self.shell().connection_id();
        if !self.recipe.ended().await {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{conn_id}] the agent's process outlived its connection");
        }
        let mut over = Vec::new();
        let token = {
            let mut state = self.state().write().await;
            state.goal_active = false;
            if let Some(permission) = &state.pending_permission {
                over.push(AcpEvent::PermissionResolved {
                    request_id: permission.request_id.clone(),
                    option_id: None,
                    origin: None,
                });
            }
            if state.remote_control.is_some() {
                over.push(AcpEvent::RemoteControl {
                    remote_control: None,
                });
            }
            if state.prompt_suggestion.is_some() {
                over.push(AcpEvent::PromptSuggestion { text: None });
            }
            let running = state
                .async_tasks
                .values()
                .filter(|task| !async_task_state_is_terminal(&task.state));
            over.extend(running.map(|task| AcpEvent::AsyncTask {
                delta: stopped(task.task_id.clone()),
            }));
            if state.background_outstanding > 0 {
                over.push(AcpEvent::BackgroundActivity {
                    session_id: state.external_id.clone().unwrap_or_default(),
                    turns: Vec::new(),
                    outstanding: 0,
                    outstanding_tasks: Vec::new(),
                    settled: Vec::new(),
                    watermark: 0,
                });
            }
            state.delegation_token.take()
        };
        for event in over {
            self.tell(event).await;
        }
        if let Some(inj) = &self.delegation {
            if let Some(token) = token {
                inj.tokens.revoke(&token).await;
                crate::acp::ext_tools::release_launch_tools(&token);
            }
            inj.questions.cancel_questions_by_parent(conn_id).await;
            inj.plan_approvals
                .cancel_plan_approvals_by_parent(conn_id)
                .await;
        }
        crate::acp::ext_launch::release_fork_credentials(conn_id);
        self.mirror.process_gone();
    }

    /// The connection ends: a turn that still waited ends with it, as its last
    /// attempt did.
    pub(super) async fn settle(&self) {
        let shell = self.shell();
        if shell.holds_turn() {
            shell
                .turns()
                .session_ended(SessionEnd::Closed { failure: None });
        }
        while let Some(order) = shell.settled() {
            if let AcpOrder::Settled(record, held) = order {
                self.held_turn().settled(*record, held).await;
            }
        }
    }

    /// Have the agent forget the session an option probe opened on it, once the
    /// process is gone. Not one somebody has sent a message in after all: that
    /// is a conversation like any other.
    pub(super) async fn discard_probed_session(&self) {
        let session_id = {
            let state = self.state().read().await;
            if state.owner_window_label != PROBE_OWNER || state.known_conversation_id().is_some() {
                return;
            }
            state.external_id.clone()
        };
        let turns = self.shell().turn_status();
        if turns.open.is_some() || turns.last_terminal.is_some() {
            return;
        }
        let Some(session_id) = session_id else { return };
        let env = self.recipe.env(&self.host.launch());
        let spawn = env.spawn(&self.recipe, None);
        let Some(discard) = env.dialect().discard_session(&spawn, &session_id) else {
            return;
        };
        if self.recipe.ended().await {
            discard.await;
        } else {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{}] session {session_id} of an option probe is left: \
                 the agent's process is still running",
                self.shell().connection_id()
            );
        }
    }
}

/// The background task `task_id` ended with its process.
fn stopped(task_id: String) -> AsyncTaskDelta {
    AsyncTaskDelta {
        task_id,
        spawned: false,
        name: None,
        task_type: None,
        description: None,
        show_in_transcript: None,
        can_stop: None,
        state: Some("stopped".to_owned()),
        summary: None,
        last_tool_name: None,
        usage: None,
        output_file_path: None,
        tool_call_id: None,
        phase: None,
        current_agent: None,
    }
}

// ---------------------------------------------------------------------------
// Its session
// ---------------------------------------------------------------------------

/// The process's session is open. What it offers takes the place of what the
/// last process did, and whoever moved the conversation here goes on. The
/// options it was to open with and doesn't offer yet come back.
pub(super) async fn session_opened(
    session: &AgentSession,
    shell: &ConnectionShell,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    mirror: Option<&Mirror>,
) -> LateOptions {
    let had_modes = shell.opens_swap() && state.read().await.modes.is_some();
    if had_modes && session.modes().is_none() {
        let modes = SessionModeStateInfo {
            current_mode_id: String::new(),
            available_modes: Vec::new(),
        };
        emit_with_state(state, emitter, AcpEvent::SessionModes { modes }).await;
    }
    if let Some(mirror) = mirror {
        mirror.process_ready();
    }
    let mode = state.read().await.modes.as_ref().map(|modes| modes.current_mode_id.clone());
    let wanted = shell.wanted_options();
    let offered = shell
        .read_transcript(|transcript| transcript.session().options.clone())
        .unwrap_or_default();
    let mut late = Vec::new();
    let mut results = Vec::new();
    for InitialOption { id, value } in wanted {
        let kind = offered.iter().find(|option| option.id == id).map(|option| &option.kind);
        let (runs_with, offers_it) = match (kind, &value) {
            (
                Some(OptionKind::Select {
                    value: current,
                    choices,
                }),
                OptionValue::String(value),
            ) => (
                current.as_ref() == Some(value),
                choices.iter().any(|choice| choice.value == *value),
            ),
            (Some(OptionKind::Boolean { value: current }), value) => {
                (text_of(value) == current.to_string(), true)
            }
            (None, value) if id == MODE_OPTION_ID && mode.is_some() => {
                (mode == Some(text_of(value)), true)
            }
            _ => (false, false),
        };
        if !runs_with && !offers_it {
            late.push((id.clone(), text_of(&value)));
        }
        let outcome = if runs_with {
            InitialOptionOutcome::Confirmed
        } else {
            InitialOptionOutcome::NotExecuted
        };
        results.push(InitialOptionResult { id, outcome });
    }
    // In another's place it is known whose they are once the connection runs on
    // the new launch (`SessionHost::open_under`).
    if let Some(host) = session_host::of(shell.connection_id()).filter(|_| !shell.opens_swap()) {
        remember_models(&host);
    }
    shell.opened(session.session_id().0.as_ref(), results);
    // A turn that ended meanwhile is over for everybody before the next
    // command is taken.
    shell.all_told().await;
    LateOptions(late)
}

fn text_of(value: &OptionValue) -> String {
    match value {
        OptionValue::Bool(on) => on.to_string(),
        OptionValue::String(value) => value.clone(),
    }
}

/// What a session was to open with and didn't offer yet (an agent that lists
/// its models only once it has loaded them): set as soon as it does, once.
pub(super) struct LateOptions(Vec<(String, String)>);

impl LateOptions {
    /// The ones the agent offers by now, and doesn't run with.
    pub(super) async fn offered(
        &mut self,
        state: &Arc<RwLock<SessionState>>,
    ) -> Vec<(String, String)> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let state = state.read().await;
        let options = state.config_options.as_deref().unwrap_or_default();
        let current = current_config_option_values(options);
        let (offered, late) = std::mem::take(&mut self.0)
            .into_iter()
            .partition::<Vec<_>, _>(|(id, value)| {
                options.iter().any(|option| option.id == *id && offers(option, value))
            });
        self.0 = late;
        offered
            .into_iter()
            .filter(|(id, value)| current.get(id) != Some(value))
            .collect()
    }

    /// The user picked another value for `id`.
    pub(super) fn forget(&mut self, id: &str) {
        self.0.retain(|(late, _)| late != id);
    }
}

fn offers(option: &SessionConfigOptionInfo, value: &str) -> bool {
    match &option.kind {
        SessionConfigKindInfo::Select(select) => {
            select.options.iter().any(|choice| choice.value == value)
                || select
                    .groups
                    .iter()
                    .any(|group| group.options.iter().any(|choice| choice.value == value))
        }
        SessionConfigKindInfo::Boolean(_) => true,
    }
}
