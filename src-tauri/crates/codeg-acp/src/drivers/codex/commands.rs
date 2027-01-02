//! codex driver: `commands` (task G1).
//!
//! The app-server has no slash commands: a `/name` in a `turn/start` is text
//! for the model. The ones codex-acp offered run here, on the app-server's own
//! methods. A prompt is one when its first block starts with a known name
//! ([`parse`]); any other slash word, `/init` included, goes to the model.
//!
//! - **Answered here** (`/status`, `/mcp`, `/skills`, `/rename`, `/logout`,
//!   `/plan`, `/goal pause|clear`, one typed wrong): the reply is an assistant
//!   message of the turn, and the dispatch is `Handled`.
//! - **A turn of Codex's** (`/compact`, `/review…`, `/goal <objective>`,
//!   `/goal resume`): sent with the session's settings, and the native turn it
//!   starts is the dispatch's. One that starts none ([`turn_wait`]) is
//!   `Handled`.
//!
//! [`Inner::watch_commands`] tells the session what there is to type: these
//! and the folder's skills (`$name`), again whenever Codex says the skills
//! changed. It reads the process's own notifications, so it shows its
//! configuration warnings too.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    DispatchOutcome, Failure, FailureClass, NoticeSeverity, SessionPatch, SlashCommand,
};
use serde_json::Value;
use tokio::time::Instant;

use super::options::{Mode, ProfileReport};
use super::transport::{EventKind, RequestError, TransportEvent};
use super::turn::Dispatching;
use super::types::{
    Account, AccountLogout, AccountRateLimitsRead, AccountRead, AskForApproval, Empty,
    GetAccountParams, GetAccountRateLimitsResponse, GetAccountResponse, McpServerOauthLogin,
    McpServerOauthLoginParams, McpServerReload, McpServerStatus, McpServerStatusList,
    McpServerStatusListParams, ModeKind, RateLimitSnapshot, ReviewStart, ReviewStartParams,
    ReviewTarget, SandboxPolicy, ServerNotification, SkillMetadata, SkillsList, SkillsListParams,
    ThreadCompactStart, ThreadGoalGet, ThreadGoalSet, ThreadGoalSetParams, ThreadGoalStatus,
    ThreadIdParams, ThreadSettingsUpdate, ThreadSettingsUpdateParams, ThreadTokenUsage,
};
use super::{compact_settings, Inner, State, ThreadInfo, MODEL_PAGES, QUERY_WAIT};
use crate::driver::{Dispatch, DriverError};

/// How long a `/compact` or a review may take to start its turn.
const TURN_WAIT: Duration = Duration::from_secs(10);
/// The same for a goal, which needn't start one.
const GOAL_WAIT: Duration = Duration::from_secs(1);
/// Codex's limit for a goal.
const MAX_GOAL_CHARS: usize = 4_000;
/// How long `/mcp reconnect` waits for the servers it restarted.
const MCP_STARTUP_WAIT: Duration = Duration::from_secs(30);
const MCP_POLL: Duration = Duration::from_secs(1);
/// The longest server error `/mcp` shows.
const MAX_ERROR_CHARS: usize = 160;
/// The skills are listed again once they stopped changing for this long.
const SKILLS_SETTLE: Duration = Duration::from_millis(300);
/// The files behind the skills changed (no params).
const SKILLS_CHANGED: &str = "skills/changed";
/// Codex's own reviewer decided about an action.
pub const REVIEW_COMPLETED: &str = "item/autoApprovalReview/completed";
const NOT_AVAILABLE: &str = "data not available yet";

/// A prompt that is a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Mcp { reconnect: bool },
    Skills,
    Status,
    Rename(String),
    Logout,
    /// Turn plan mode on or off.
    Plan,
    PauseGoal,
    ClearGoal,
    Turn(TurnCommand),
    /// Typed wrong: what to answer.
    Usage(String),
}

/// A command Codex answers with a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnCommand {
    Compact,
    /// Pursue this objective; `None` resumes the paused one.
    Goal(Option<String>),
    Review(ReviewTarget),
}

/// The command `input` is, if it is one.
pub fn parse(input: &[PromptInputBlock]) -> Option<Command> {
    let Some(PromptInputBlock::Text { text }) = input.first() else {
        return None;
    };
    let line = text.trim().strip_prefix('/')?.trim();
    let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let (name, rest) = (name.to_lowercase(), rest.trim());
    let requires =
        |what: &str| Command::Usage(format!("Command \"/{name}\" requires {what}."));
    Some(match name.as_str() {
        "mcp" => match rest.to_lowercase().as_str() {
            "" => Command::Mcp { reconnect: false },
            "reconnect" => Command::Mcp { reconnect: true },
            _ => Command::Usage(
                "Command \"/mcp\" accepts no arguments, or `reconnect`.".to_owned(),
            ),
        },
        "skills" => Command::Skills,
        "status" => Command::Status,
        "logout" => Command::Logout,
        "plan" if rest.is_empty() => Command::Plan,
        "plan" => requires("no arguments"),
        "rename" if rest.is_empty() => requires("new name"),
        "rename" => Command::Rename(rest.to_owned()),
        "compact" => Command::Turn(TurnCommand::Compact),
        "review" => Command::Turn(TurnCommand::Review(match rest {
            "" => ReviewTarget::UncommittedChanges,
            instructions => ReviewTarget::Custom {
                instructions: instructions.to_owned(),
            },
        })),
        "review-branch" if rest.is_empty() => requires("branch name"),
        "review-branch" => Command::Turn(TurnCommand::Review(ReviewTarget::BaseBranch {
            branch: rest.to_owned(),
        })),
        "review-commit" if rest.is_empty() => requires("commit sha"),
        "review-commit" => Command::Turn(TurnCommand::Review(ReviewTarget::Commit {
            sha: rest.to_owned(),
            title: None,
        })),
        "goal" => match rest.to_lowercase().as_str() {
            "" => requires("[<objective>|clear|pause|resume]"),
            "pause" => Command::PauseGoal,
            "clear" => Command::ClearGoal,
            "resume" => Command::Turn(TurnCommand::Goal(None)),
            _ if rest.chars().count() > MAX_GOAL_CHARS => {
                requires(&format!("goal text of at most {MAX_GOAL_CHARS} characters"))
            }
            _ => Command::Turn(TurnCommand::Goal(Some(rest.to_owned()))),
        },
        _ => return None,
    })
}

/// What the menu lists before the skills. Not `/plan`: the collaboration mode
/// option is there for it.
fn built_ins() -> Vec<SlashCommand> {
    [
        (
            "mcp",
            "Show the status of the MCP servers, or reconnect them.",
            Some("[reconnect]"),
        ),
        ("skills", "List available skills.", None),
        (
            "status",
            "Display session configuration and token usage.",
            None,
        ),
        (
            "review",
            "Review uncommitted changes, or review with custom instructions.",
            Some("optional review instructions"),
        ),
        (
            "review-branch",
            "Review changes relative to a base branch.",
            Some("branch name"),
        ),
        ("review-commit", "Review a specific commit.", Some("commit sha")),
        (
            "compact",
            "Summarize conversation to avoid hitting the context limit.",
            None,
        ),
        (
            "goal",
            "Set a goal to keep pursuing.",
            Some("[<objective>|clear|pause|resume]"),
        ),
        ("rename", "Rename the current session.", Some("new name")),
        ("logout", "Sign out of Codex.", None),
    ]
    .into_iter()
    .map(|(name, description, hint)| SlashCommand {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        input_hint: hint.map(str::to_owned),
    })
    .collect()
}

/// What a skill says about itself, in one line.
fn skill_description(skill: &SkillMetadata) -> String {
    let short = skill
        .interface
        .as_ref()
        .and_then(|interface| interface.short_description.as_ref())
        .or(skill.short_description.as_ref());
    short.unwrap_or(&skill.description).clone()
}

fn skill_commands(skills: &[SkillMetadata]) -> impl Iterator<Item = SlashCommand> + '_ {
    skills.iter().map(|skill| SlashCommand {
        name: format!("${}", skill.name),
        description: Some(skill_description(skill))
            .filter(|text| !text.is_empty())
            .or_else(|| Some(skill.name.clone())),
        input_hint: None,
    })
}

impl State {
    /// Whether the next turn plans.
    pub(super) fn plans(&self) -> bool {
        let reported = self
            .sources
            .effective
            .as_ref()
            .and_then(|effective| effective.collaboration_mode.as_ref());
        let mode = self.overrides.collaboration_mode.as_ref().or(reported);
        mode == Some(&ModeKind::Plan)
    }

    /// Plan from the next turn on, or stop planning.
    pub(super) fn set_plan(&mut self, plan: bool) {
        let mode = if plan { ModeKind::Plan } else { ModeKind::Default };
        self.overrides.collaboration_mode = Some(mode);
        let options = self.options();
        self.patch(SessionPatch {
            options: Some(options),
            ..SessionPatch::default()
        });
    }
}

impl Inner {
    /// Run the command `dispatch` is, instead of sending it to the model.
    pub(super) async fn run_command(
        self: &Arc<Self>,
        dispatch: &Dispatch,
        thread: &ThreadInfo,
        command: Command,
    ) -> DispatchOutcome {
        let answered = match command {
            Command::Turn(command) => return self.run_turn(dispatch, &thread.id, command).await,
            Command::Usage(text) => Ok(Some(text)),
            Command::Mcp { reconnect: false } => self
                .mcp_servers(&thread.id)
                .await
                .map(|servers| Some(mcp_text(&servers))),
            Command::Mcp { reconnect: true } => self.reconnect_mcp(&thread.id).await.map(Some),
            Command::Skills => self
                .skills(&thread.cwd)
                .await
                .map(|skills| Some(skills_text(&skills))),
            Command::Status => Ok(Some(self.status_text(thread).await)),
            Command::Rename(name) => self.set_name(&thread.id, &name).await.map(|()| None),
            Command::Logout => self
                .call_ok(self.transport.call::<AccountLogout>(&()))
                .await
                .map(|_| Some("Logged out from Codex account.".to_owned())),
            Command::Plan => {
                let mut state = self.state();
                let plan = !state.plans();
                state.set_plan(plan);
                Ok(None)
            }
            Command::PauseGoal => self.pause_goal(&thread.id).await.map(|()| None),
            Command::ClearGoal => self.clear_goal(&thread.id).await.map(|()| None),
        };
        match answered {
            Ok(text) => {
                if let Some(text) = text {
                    let mut state = self.state();
                    let turn_id = dispatch.turn.turn_id.clone();
                    let reply = state.items.reply(&thread.id, turn_id, text);
                    state.emit(reply);
                }
                self.flush();
                DispatchOutcome::Handled
            }
            Err(error) => refused(error),
        }
    }

    /// A command that starts a turn of Codex's: that turn is the dispatch's.
    async fn run_turn(
        self: &Arc<Self>,
        dispatch: &Dispatch,
        thread: &str,
        command: TurnCommand,
    ) -> DispatchOutcome {
        let update = {
            let mut state = self.state();
            let settings = state.settings();
            state.turns.dispatching.push(Dispatching {
                op_id: dispatch.op_id.clone(),
                turn: dispatch.turn.clone(),
                settings,
                review: matches!(command, TurnCommand::Review(_)),
                native: None,
                cancel: false,
            });
            compact_settings(&state.overrides, &state.sources, thread)
        };
        let wait = turn_wait(&command);
        let sent = self
            .start_turn(&dispatch.op_id, thread, &update, command)
            .await;
        let named = sent.is_ok() && self.turn_named(&dispatch.op_id, wait).await;
        let outcome = match sent {
            Err(error) => refused(error),
            Ok(()) if named => DispatchOutcome::Accepted,
            Ok(()) if self.shutdown.is_cancelled() => DispatchOutcome::Unknown,
            Ok(()) => DispatchOutcome::Handled,
        };
        self.end_dispatch(&dispatch.op_id);
        self.flush();
        outcome
    }

    /// Go on with the paused goal. The turn that starts for it is Codex's own.
    /// Codex would set any goal the thread has to work again, so it is asked
    /// first how that one stands.
    pub(super) async fn resume_goal(self: &Arc<Self>, thread: &str) -> Result<(), DriverError> {
        let params = ThreadIdParams::new(thread);
        let read = self
            .call_ok(self.transport.call::<ThreadGoalGet>(&params))
            .await?;
        if read.goal.is_none_or(|goal| goal.status != ThreadGoalStatus::Paused) {
            let why = "There is no paused goal to go on with";
            return Err(DriverError::failed(Failure::new(FailureClass::Request, why)));
        }
        let update = {
            let state = self.state();
            compact_settings(&state.overrides, &state.sources, thread)
        };
        self.start_turn("", thread, &update, TurnCommand::Goal(None))
            .await
    }

    /// Send `command`, after the settings its turn runs with.
    async fn start_turn(
        self: &Arc<Self>,
        op_id: &str,
        thread: &str,
        update: &ThreadSettingsUpdateParams,
        command: TurnCommand,
    ) -> Result<(), DriverError> {
        if let Some(failure) = self.signed_out().await {
            return Err(DriverError::failed(failure));
        }
        self.call_ok(self.transport.call::<ThreadSettingsUpdate>(update))
            .await?;
        self.state().overrides.settings_sent();
        match command {
            TurnCommand::Compact => {
                let params = ThreadIdParams::new(thread);
                self.call_ok(self.transport.call::<ThreadCompactStart>(&params))
                    .await?;
            }
            TurnCommand::Goal(objective) => {
                let params = ThreadGoalSetParams {
                    thread_id: thread.to_owned(),
                    objective,
                    status: Some(ThreadGoalStatus::Active),
                    ..ThreadGoalSetParams::default()
                };
                self.call_ok(self.transport.call::<ThreadGoalSet>(&params))
                    .await?;
            }
            TurnCommand::Review(target) => {
                let params = ReviewStartParams {
                    thread_id: thread.to_owned(),
                    target,
                };
                let started = self
                    .call_ok(self.transport.call::<ReviewStart>(&params))
                    .await?;
                self.bind_turn(op_id, thread, &started.turn.id);
            }
        }
        Ok(())
    }

    /// Whether the dispatch `op_id` gets its native turn within `wait`.
    async fn turn_named(&self, op_id: &str, wait: Duration) -> bool {
        let mut echoes = self.echoes.subscribe();
        let named = || {
            let state = self.state();
            let mut dispatching = state.turns.dispatching.iter();
            dispatching.any(|dispatch| dispatch.op_id == op_id && dispatch.native.is_some())
        };
        let bound = async {
            while !named() {
                if echoes.changed().await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(wait, self.guarded(bound)).await;
        named()
    }

    // -- MCP servers ------------------------------------------------------

    async fn mcp_servers(&self, thread: &str) -> Result<Vec<McpServerStatus>, DriverError> {
        let mut servers = Vec::new();
        let mut params = McpServerStatusListParams {
            cursor: None,
            detail: Some("toolsAndAuthOnly".to_owned()),
            thread_id: Some(thread.to_owned()),
        };
        for _ in 0..MODEL_PAGES {
            let page = self
                .call_ok(self.transport.call::<McpServerStatusList>(&params))
                .await?;
            servers.extend(page.data);
            match page.next_cursor {
                Some(next) if !next.is_empty() => params.cursor = Some(next),
                _ => break,
            }
        }
        Ok(servers)
    }

    /// `/mcp reconnect`: Codex reads its configuration again and restarts the
    /// servers that aren't connected.
    async fn reconnect_mcp(&self, thread: &str) -> Result<String, DriverError> {
        let mut servers = self.mcp_servers(thread).await?;
        if servers.is_empty() {
            return Ok(mcp_text(&servers));
        }
        let mut notes = Vec::new();
        match self
            .call_ok(self.transport.call::<McpServerReload>(&Empty))
            .await
        {
            Ok(_) => {
                notes.push(
                    "Reloaded the MCP configuration of all open sessions. Codex restarted the \
                     servers that failed, stopped, or changed. A connected server with unchanged \
                     settings keeps its connection."
                        .to_owned(),
                );
                let deadline = Instant::now() + MCP_STARTUP_WAIT;
                loop {
                    servers = self.mcp_servers(thread).await?;
                    let starting = |server: &McpServerStatus| status_of(server) == "starting";
                    if !servers.iter().any(starting) {
                        break;
                    }
                    if Instant::now() >= deadline {
                        notes.push(
                            "Some MCP servers are still starting. Run `/mcp` again later to see \
                             their status."
                                .to_owned(),
                        );
                        break;
                    }
                    if self.guarded(tokio::time::sleep(MCP_POLL)).await.is_none() {
                        return Err(DriverError::Closed);
                    }
                }
                for server in &servers {
                    if status_of(server) == "authenticationRequired" {
                        notes.push(self.sign_in_note(thread, &server.name).await);
                    }
                }
            }
            Err(DriverError::Failed(failure)) => notes.push(format!(
                "Could not reload the MCP configuration: {}",
                one_line(&failure.message)
            )),
            Err(error) => return Err(error),
        }
        Ok(format!(
            "**Reconnect:**\n- {}\n\n{}",
            notes.join("\n- "),
            mcp_text(&servers)
        ))
    }

    /// Where the user signs in to the MCP server `name`: Codex waits for it.
    async fn sign_in_note(&self, thread: &str, name: &str) -> String {
        let params = McpServerOauthLoginParams {
            name: name.to_owned(),
            thread_id: thread.to_owned(),
        };
        let login = self
            .call_ok(self.transport.call::<McpServerOauthLogin>(&params))
            .await;
        match login {
            Ok(login) => format!(
                "[Sign in to MCP server `{name}`](<{}>), then run `/mcp reconnect` again.",
                login.authorization_url
            ),
            Err(error) => format!(
                "The sign-in to MCP server `{name}` failed: {}",
                one_line(&error.to_string())
            ),
        }
    }

    // -- status -----------------------------------------------------------

    async fn status_text(&self, thread: &ThreadInfo) -> String {
        let account_params = GetAccountParams::default();
        let account = self.transport.call::<AccountRead>(&account_params);
        let limits = self.transport.call::<AccountRateLimitsRead>(&());
        let (account, limits) = tokio::join!(
            tokio::time::timeout(QUERY_WAIT, account),
            tokio::time::timeout(QUERY_WAIT, limits),
        );
        let state = self.state();
        let mut lines = settings_lines(&state, thread);
        lines.push(format!("**Account:** {}", account_text(answer(account))));
        lines.push(format!("**Session:** `{}`", thread.id));
        lines.push(String::new());
        lines.extend(usage_lines(state.usage.as_ref()));
        lines.extend(limit_lines(answer(limits), Local::now()));
        // Hard line breaks: one line each.
        lines.join("  \n")
    }

    // -- the menu ---------------------------------------------------------

    /// The skills of `cwd`, each name once.
    async fn skills(&self, cwd: &str) -> Result<Vec<SkillMetadata>, DriverError> {
        let params = SkillsListParams {
            cwds: vec![cwd.to_owned()],
        };
        let listed = self
            .call_ok(self.transport.call::<SkillsList>(&params))
            .await?;
        let mut skills: Vec<SkillMetadata> = Vec::new();
        for skill in listed.data.into_iter().flat_map(|entry| entry.skills) {
            let known = skills.iter().any(|known| known.name == skill.name);
            if skill.enabled != Some(false) && !known {
                skills.push(skill);
            }
        }
        Ok(skills)
    }

    /// Tell the session its commands and keep them current, and show the
    /// process's configuration warnings, until the session ends.
    pub(super) fn watch_commands(self: &Arc<Self>, cwd: String) {
        let weak = Arc::downgrade(self);
        let shutdown = self.shutdown.clone();
        let mut events = self.transport.subscribe_process();
        tokio::spawn(async move {
            let mut told = Vec::new();
            loop {
                {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    if told.is_empty() {
                        // The skills may take a moment.
                        inner.tell_commands(&mut told, built_ins());
                    }
                    if let Ok(skills) = inner.skills(&cwd).await {
                        let mut commands = built_ins();
                        commands.extend(skill_commands(&skills));
                        inner.tell_commands(&mut told, commands);
                    }
                }
                let mut changed = false;
                loop {
                    let event = tokio::select! {
                        () = shutdown.cancelled() => return,
                        event = events.recv() => event,
                        () = tokio::time::sleep(SKILLS_SETTLE), if changed => break,
                    };
                    let Some(TransportEvent { kind, .. }) = event else {
                        return;
                    };
                    let notification = match kind {
                        EventKind::Notification(notification) => notification,
                        EventKind::Closed(_) => return,
                        _ => continue,
                    };
                    if notification.method() == SKILLS_CHANGED {
                        changed = true;
                    } else if let Some((text, detail)) = process_warning(notification) {
                        let Some(inner) = weak.upgrade() else {
                            return;
                        };
                        let Ok(thread) = inner.root_thread() else {
                            continue;
                        };
                        inner.notice(&thread.id, NoticeSeverity::Warning, text, detail);
                        inner.flush();
                    }
                }
            }
        });
    }

    fn tell_commands(&self, told: &mut Vec<SlashCommand>, commands: Vec<SlashCommand>) {
        if *told == commands {
            return;
        }
        told.clone_from(&commands);
        self.state().patch(SessionPatch {
            commands: Some(commands),
            ..SessionPatch::default()
        });
        self.flush();
    }
}

/// How long `command` may take to start its turn. One that starts none is
/// done: there was nothing to do.
fn turn_wait(command: &TurnCommand) -> Duration {
    match command {
        TurnCommand::Goal(_) => GOAL_WAIT,
        TurnCommand::Compact | TurnCommand::Review(_) => TURN_WAIT,
    }
}

pub(super) fn refused(error: DriverError) -> DispatchOutcome {
    match error {
        DriverError::Failed(failure) => DispatchOutcome::Rejected { failure: *failure },
        _ => DispatchOutcome::Unknown,
    }
}

/// A query's answer, when one came.
fn answer<T>(result: Result<Result<T, RequestError>, tokio::time::error::Elapsed>) -> Option<T> {
    result.ok()?.ok()
}

// ---------------------------------------------------------------------------
// Notices.
// ---------------------------------------------------------------------------

/// What the process says about its configuration: a text and its detail.
fn process_warning(notification: ServerNotification) -> Option<(String, Option<String>)> {
    let (summary, otherwise, details) = match notification {
        ServerNotification::ConfigWarning(warning) => {
            (warning.summary, "Configuration warning", warning.details)
        }
        ServerNotification::DeprecationNotice(notice) => {
            (notice.summary, "Deprecated configuration", notice.details)
        }
        _ => return None,
    };
    let text = if summary.trim().is_empty() {
        otherwise.to_owned()
    } else {
        summary
    };
    Some((text, details.filter(|details| !details.trim().is_empty())))
}

/// What Codex's own reviewer decided about an action (the auto-review mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// The turn and the native id of the call it is about, when it is about
    /// one that shows.
    pub call: Option<(String, String)>,
    pub approved: bool,
    /// The action in a few words.
    pub action: Option<String>,
    /// Why, a line each.
    pub why: Option<String>,
}

/// The decision an [`REVIEW_COMPLETED`] tells. `None` for a frame without
/// one: a review that ended with its turn decided nothing.
pub fn review(params: &Value) -> Option<Review> {
    let review = params.get("review")?;
    let of = |of: &Value, key: &str| {
        let text = of.get(key).and_then(Value::as_str).map(str::trim);
        text.filter(|text| !text.is_empty()).map(str::to_owned)
    };
    let (approved, outcome) = match of(review, "status")?.as_str() {
        "approved" => (true, None),
        "denied" => (false, None),
        "timedOut" => (false, Some("Timed out".to_owned())),
        _ => return None,
    };
    let why: Vec<String> = outcome
        .into_iter()
        .chain(
            [
                ("riskLevel", "Risk"),
                ("userAuthorization", "Authorization"),
                ("rationale", "Rationale"),
            ]
            .into_iter()
            .filter_map(|(key, label)| Some(format!("{label}: {}", of(review, key)?))),
        )
        .collect();
    let action = params.get("action");
    // The tool that asks for permissions has no item. Nor has what is written
    // to a running command: it names that command, maybe of an earlier turn,
    // which was not what was decided about.
    let kind = action.and_then(|action| action.get("type")).and_then(Value::as_str);
    let shows = !matches!(kind, Some("requestPermissions" | "writeStdin"));
    Some(Review {
        call: of(params, "turnId")
            .zip(of(params, "targetItemId"))
            .filter(|_| shows),
        approved,
        action: action.and_then(reviewed_action),
        why: (!why.is_empty()).then(|| why.join("\n")),
    })
}

/// A reviewed action (`GuardianApprovalReviewAction`) in a few words.
fn reviewed_action(action: &Value) -> Option<String> {
    let text = |key: &str| action.get(key).and_then(Value::as_str);
    let list = |key: &str| -> Vec<&str> {
        let values = action.get(key).and_then(Value::as_array);
        values.into_iter().flatten().filter_map(Value::as_str).collect()
    };
    Some(match text("type")? {
        "command" => text("command")?.to_owned(),
        "execve" => match list("argv") {
            argv if argv.is_empty() => text("program")?.to_owned(),
            argv => argv.join(" "),
        },
        "writeStdin" => "write to a running process".to_owned(),
        "applyPatch" => match list("files").as_slice() {
            [file] => format!("edit {file}"),
            files => format!("edit {} files", files.len()),
        },
        "networkAccess" => {
            let target = text("target").filter(|target| !target.is_empty());
            format!("network access to {}", target.or_else(|| text("host"))?)
        }
        "mcpToolCall" => {
            let server = text("connectorName").or_else(|| text("server"))?;
            format!("MCP {} on {server}", text("toolName")?)
        }
        "requestPermissions" => text("reason")
            .unwrap_or("request additional permissions")
            .to_owned(),
        _ => return None,
    })
}

/// A hook's run (`HookRunSummary`) that stopped something: what, and the
/// reason the hook gave. `None` for any other run.
pub fn hook_notice(run: &Value) -> Option<(String, Option<String>)> {
    let event = run.get("eventName").and_then(Value::as_str).unwrap_or("");
    let mut name = event.chars();
    let name = match name.next() {
        Some(first) => first.to_uppercase().chain(name).collect(),
        None => "A".to_owned(),
    };
    let text = match run.get("status").and_then(Value::as_str)? {
        "blocked" => {
            let target = match event {
                "userPromptSubmit" => "the prompt",
                "preToolUse" | "permissionRequest" => "the tool call",
                "postToolUse" => "the tool result",
                "preModelRequest" => "the model request",
                "preCompact" => "the compaction",
                "subagentStart" => "the subagent",
                _ => "the request",
            };
            format!("{name} hook blocked {target}")
        }
        "stopped" => format!("{name} hook stopped the turn"),
        _ => return None,
    };
    let reasons: Vec<&str> = run
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        // What the hook gives the model, not the user.
        .filter(|entry| entry.get("kind").and_then(Value::as_str) != Some("context"))
        .filter_map(|entry| entry.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .collect();
    let detail = (!reasons.is_empty()).then(|| reasons.join("\n"));
    Some((text, detail))
}

// ---------------------------------------------------------------------------
// Replies.
// ---------------------------------------------------------------------------

fn skills_text(skills: &[SkillMetadata]) -> String {
    if skills.is_empty() {
        return "No skills configured.".to_owned();
    }
    let mut text = "Available skills:".to_owned();
    for skill in skills {
        text.push_str(&format!("\n- {}: {}", skill.name, skill_description(skill)));
    }
    text
}

/// The connection states in the order `/mcp` lists them, and their names.
const MCP_STATES: [(&str, &str); 8] = [
    ("failed", "Failed"),
    ("cancelled", "Cancelled"),
    ("authenticationRequired", "Needs authentication"),
    ("notStarted", "Not started"),
    ("starting", "Connecting"),
    ("connected", "Connected"),
    ("", "Unknown"),
    ("disabled", "Disabled"),
];
/// Those `/mcp reconnect` helps.
const MCP_DOWN: [&str; 4] = ["failed", "cancelled", "authenticationRequired", "notStarted"];

/// The server's state among [`MCP_STATES`]; `""` when it isn't known.
fn status_of(server: &McpServerStatus) -> &'static str {
    let status = server.runtime_status.as_deref().unwrap_or("");
    MCP_STATES
        .iter()
        .find(|(state, _)| *state == status)
        .map_or("", |(state, _)| *state)
}

fn mcp_text(servers: &[McpServerStatus]) -> String {
    if servers.is_empty() {
        return "No MCP servers are configured.".to_owned();
    }
    let mut counts = Vec::new();
    let mut groups = String::new();
    for (state, label) in MCP_STATES {
        let group: Vec<&McpServerStatus> = servers
            .iter()
            .filter(|server| status_of(server) == state)
            .collect();
        if group.is_empty() {
            continue;
        }
        counts.push(format!("{} {}", group.len(), label.to_lowercase()));
        groups.push_str(&format!("\n\n**{label}**"));
        for server in group {
            groups.push_str(&format!("\n- `{}`", server.name));
            let detail = server_detail(server);
            if !detail.is_empty() {
                groups.push_str(&format!(": {detail}"));
            }
        }
    }
    let mut text = format!("**MCP servers:** {} ({}){groups}", servers.len(), counts.join(", "));
    if servers.iter().any(|server| MCP_DOWN.contains(&status_of(server))) {
        text.push_str(
            "\n\nRun `/mcp reconnect` to restart the servers that are not connected.",
        );
    }
    text
}

fn server_detail(server: &McpServerStatus) -> String {
    let status = status_of(server);
    let mut parts = Vec::new();
    match server.tools.len() {
        0 if status != "connected" => {}
        1 => parts.push("1 tool".to_owned()),
        tools => parts.push(format!("{tools} tools")),
    }
    let signed_out = server.auth_status.as_deref() == Some("notLoggedIn") && status != "disabled";
    if signed_out || status == "authenticationRequired" {
        parts.push("not signed in".to_owned());
    }
    if let Some(error) = server.tools_error.as_deref().map(one_line) {
        if !error.is_empty() {
            parts.push(error);
        }
    }
    parts.join("; ")
}

/// An error on one line, cut short.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_ERROR_CHARS {
        return line;
    }
    let cut: String = line.chars().take(MAX_ERROR_CHARS).collect();
    format!("{}…", cut.trim_end())
}

/// What the thread runs with.
fn settings_lines(state: &State, thread: &ThreadInfo) -> Vec<String> {
    let model = state.current_model();
    let approval = match state.overrides.approval_policy(&state.sources) {
        AskForApproval::Untrusted => "untrusted".to_owned(),
        AskForApproval::OnRequest => "on-request".to_owned(),
        AskForApproval::Never => "never".to_owned(),
        AskForApproval::Granular(_) => "granular".to_owned(),
        AskForApproval::Unknown(policy) => policy.to_string(),
    };
    let effective = state.sources.effective.as_ref();
    let profile = match (&state.overrides.mode, effective.map(|now| &now.profile)) {
        (Some(Mode::Profile(name)), _) => Some(name),
        (None, Some(ProfileReport::Reported(Some(name)))) if !name.starts_with(':') => Some(name),
        _ => None,
    };
    let permissions = match (profile, effective.and_then(|now| now.sandbox.as_ref())) {
        (Some(name), _) => format!("**Permission profile:** {name}"),
        (None, Some(SandboxPolicy::ReadOnly(_))) => "**Sandbox:** read-only".to_owned(),
        (None, Some(SandboxPolicy::WorkspaceWrite(_))) => {
            "**Sandbox:** workspace-write".to_owned()
        }
        (None, Some(SandboxPolicy::DangerFullAccess(_))) => {
            "**Sandbox:** danger-full-access".to_owned()
        }
        (None, _) => "**Sandbox:** unknown".to_owned(),
    };
    vec![
        format!("**Model:** {}", model.as_deref().unwrap_or("unknown")),
        format!("**Directory:** {}", thread.cwd),
        format!("**Approval:** {approval}"),
        permissions,
    ]
}

fn account_text(read: Option<GetAccountResponse>) -> String {
    let Some(read) = read else {
        return "unknown".to_owned();
    };
    match read.account {
        None => "not logged in".to_owned(),
        Some(Account::ApiKey(_)) => "API key configured".to_owned(),
        Some(Account::Chatgpt(account)) => {
            let plan = account.plan_type.as_ref().and_then(Value::as_str);
            let mut text = "ChatGPT".to_owned();
            if let Some(plan) = plan {
                text.push_str(&format!(" {plan}"));
            }
            if let Some(email) = &account.email {
                text.push_str(&format!(" ({email})"));
            }
            text
        }
        Some(Account::AmazonBedrock(_)) => "Amazon Bedrock".to_owned(),
        Some(_) => "unknown".to_owned(),
    }
}

fn usage_lines(usage: Option<&ThreadTokenUsage>) -> [String; 2] {
    let Some(usage) = usage else {
        return [
            format!("**Token usage:** {NOT_AVAILABLE}"),
            format!("**Context window:** {NOT_AVAILABLE}"),
        ];
    };
    let total = &usage.total;
    let spent = format!(
        "**Token usage:** {} total  ({} input + {} cached input, {} output)",
        tokens(total.total_tokens),
        tokens(total.input_tokens),
        tokens(total.cached_input_tokens),
        tokens(total.output_tokens),
    );
    let context = match usage.model_context_window.filter(|window| *window > 0) {
        Some(window) => {
            let used = usage.last.total_tokens;
            let percent = (used as f64 / window as f64 * 100.0).round();
            format!("{percent}% used ({} used / {})", tokens(used), tokens(window))
        }
        None => NOT_AVAILABLE.to_owned(),
    };
    [spent, format!("**Context window:** {context}")]
}

/// `950`, `1.2K`, `3.4M`.
fn tokens(count: i64) -> String {
    match count {
        1_000_000.. => format!("{:.1}M", count as f64 / 1e6),
        1_000.. => format!("{:.1}K", count as f64 / 1e3),
        _ => count.to_string(),
    }
}

fn limit_lines(read: Option<GetAccountRateLimitsResponse>, now: DateTime<Local>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(read) = read {
        let by_id = read.rate_limits_by_limit_id.unwrap_or_default();
        let limits: Vec<RateLimitSnapshot> = if by_id.is_empty() {
            vec![read.rate_limits]
        } else {
            by_id.into_values().collect()
        };
        for limit in &limits {
            lines.extend(one_limit(limit, now));
        }
    }
    if lines.is_empty() {
        lines.push(format!("**Limits:** {NOT_AVAILABLE}"));
    }
    lines
}

fn one_limit(limit: &RateLimitSnapshot, now: DateTime<Local>) -> Vec<String> {
    let prefix = limit
        .limit_name
        .as_ref()
        .map(|name| format!("{name} "))
        .unwrap_or_default();
    let mut lines = Vec::new();
    for window in [&limit.primary, &limit.secondary].into_iter().flatten() {
        let label = match window.window_duration_mins {
            Some(minutes) if minutes <= 0 => "Limit".to_owned(),
            Some(10_080) => "Weekly limit".to_owned(),
            Some(minutes) if minutes % 1_440 == 0 => format!("{}d limit", minutes / 1_440),
            Some(minutes) if minutes % 60 == 0 => format!("{}h limit", minutes / 60),
            Some(minutes) => format!("{minutes}m limit"),
            None => "Limit".to_owned(),
        };
        let resets = window
            .resets_at
            .and_then(|at| Local.timestamp_opt(at, 0).single())
            .map(|at| {
                // The reader may be in another time zone than the server.
                let format = if at.date_naive() == now.date_naive() {
                    " (resets %H:%M UTC%:z)"
                } else {
                    " (resets %H:%M UTC%:z on %-d %b)"
                };
                at.format(format).to_string()
            })
            .unwrap_or_default();
        let left = (100.0 - window.used_percent).round();
        lines.push(format!("**{prefix}{label}:** {left}% left{resets}"));
    }
    if let Some(credits) = &limit.credits {
        if credits.unlimited {
            lines.push(format!("**{prefix}Credits:** unlimited"));
        } else if let Some(balance) = credits.balance.as_ref().filter(|b| !b.is_empty()) {
            lines.push(format!("**{prefix}Credits:** {balance}"));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(text: &str) -> Vec<PromptInputBlock> {
        vec![PromptInputBlock::Text {
            text: text.to_owned(),
        }]
    }

    fn usage(prompt: &str) -> String {
        match parse(&text(prompt)) {
            Some(Command::Usage(reply)) => reply,
            other => panic!("{prompt}: {other:?}"),
        }
    }

    #[test]
    fn a_prompt_is_a_command_by_its_first_word() {
        for (prompt, command) in [
            ("/mcp", Command::Mcp { reconnect: false }),
            (" /MCP  Reconnect ", Command::Mcp { reconnect: true }),
            ("/status now", Command::Status),
            ("/rename  New name ", Command::Rename("New name".to_owned())),
            ("/plan", Command::Plan),
            ("/compact", Command::Turn(TurnCommand::Compact)),
            ("/goal Pause", Command::PauseGoal),
            ("/goal resume", Command::Turn(TurnCommand::Goal(None))),
            (
                "/goal\nShip it",
                Command::Turn(TurnCommand::Goal(Some("Ship it".to_owned()))),
            ),
            (
                "/review",
                Command::Turn(TurnCommand::Review(ReviewTarget::UncommittedChanges)),
            ),
            (
                "/review-commit abc123",
                Command::Turn(TurnCommand::Review(ReviewTarget::Commit {
                    sha: "abc123".to_owned(),
                    title: None,
                })),
            ),
        ] {
            assert_eq!(parse(&text(prompt)), Some(command), "{prompt}");
        }
        // Codex's own prompts, skills, paths and plain words are the model's.
        for prompt in ["/init", "$review", "/usr/bin/env", "status", "/", ""] {
            assert_eq!(parse(&text(prompt)), None, "{prompt}");
        }
        // Only the first block counts: Codeg may add its own after it.
        let mut blocks = text("hello");
        blocks.extend(text("/status"));
        assert_eq!(parse(&blocks), None);

        assert_eq!(usage("/rename"), "Command \"/rename\" requires new name.");
        assert_eq!(usage("/plan it"), "Command \"/plan\" requires no arguments.");
        assert!(usage("/mcp list").contains("accepts no arguments"));
        assert!(usage(&format!("/goal {}", "x".repeat(4_001))).contains("at most 4000"));
        // Everything in the menu is a command.
        for command in built_ins() {
            assert!(parse(&text(&format!("/{}", command.name))).is_some());
        }
    }

    #[test]
    fn a_review_says_what_was_decided_of_which_call_and_why() {
        let reviewed = |status: &str, target: Value| {
            review(&json!({
                "threadId": "th", "turnId": "u1", "targetItemId": target,
                "action": {"type": "command", "source": "shell", "command": "rm -rf /"},
                "review": {"status": status, "riskLevel": "high", "rationale": "Destructive."},
            }))
        };
        let denied = Review {
            call: Some(("u1".to_owned(), "call-1".to_owned())),
            approved: false,
            action: Some("rm -rf /".to_owned()),
            why: Some("Risk: high\nRationale: Destructive.".to_owned()),
        };
        assert_eq!(reviewed("denied", json!("call-1")), Some(denied.clone()));
        assert_eq!(
            reviewed("approved", json!("call-1")),
            Some(Review {
                approved: true,
                ..denied.clone()
            })
        );
        assert_eq!(
            reviewed("timedOut", Value::Null),
            Some(Review {
                call: None,
                why: Some("Timed out\nRisk: high\nRationale: Destructive.".to_owned()),
                ..denied
            })
        );
        assert_eq!(reviewed("inProgress", json!("call-1")), None);
        assert_eq!(reviewed("aborted", json!("call-1")), None);
        // Asked through a tool that has no item to mark.
        let asked = json!({
            "turnId": "u1", "targetItemId": "call-2", "review": {"status": "denied"},
            "action": {"type": "requestPermissions", "reason": "Reach the network"},
        });
        let asked = review(&asked).unwrap();
        assert_eq!(asked.call, None);
        assert_eq!(asked.action.as_deref(), Some("Reach the network"));
        // It names the command that runs, which was approved before.
        let typed = json!({
            "turnId": "u2", "targetItemId": "call-1", "review": {"status": "denied"},
            "action": {"type": "writeStdin", "processId": "12"},
        });
        let typed = review(&typed).unwrap();
        assert_eq!(typed.call, None);
        assert_eq!(typed.action.as_deref(), Some("write to a running process"));
        let patch = json!({"type": "applyPatch", "files": ["a.rs", "b.rs"]});
        assert_eq!(reviewed_action(&patch).as_deref(), Some("edit 2 files"));
    }

    #[test]
    fn review_targets_are_written_as_codex_reads_them() {
        let written = |target: ReviewTarget| serde_json::to_value(target).unwrap();
        assert_eq!(
            written(ReviewTarget::UncommittedChanges),
            json!({ "type": "uncommittedChanges" })
        );
        assert_eq!(
            written(ReviewTarget::BaseBranch {
                branch: "main".to_owned()
            }),
            json!({ "type": "baseBranch", "branch": "main" })
        );
        assert_eq!(
            written(ReviewTarget::Commit {
                sha: "abc".to_owned(),
                title: None
            }),
            json!({ "type": "commit", "sha": "abc", "title": null })
        );
    }

    #[test]
    fn only_a_hook_that_stopped_something_is_told() {
        let run = |event: &str, status: &str| {
            json!({
                "eventName": event, "status": status,
                "entries": [
                    { "kind": "context", "text": "for the model" },
                    { "kind": "feedback", "text": " No secrets, please. " },
                ],
            })
        };
        assert_eq!(hook_notice(&run("userPromptSubmit", "completed")), None);
        assert_eq!(
            hook_notice(&run("userPromptSubmit", "blocked")),
            Some((
                "UserPromptSubmit hook blocked the prompt".to_owned(),
                Some("No secrets, please.".to_owned())
            ))
        );
        assert_eq!(
            hook_notice(&json!({ "eventName": "stop", "status": "stopped", "entries": [] })),
            Some(("Stop hook stopped the turn".to_owned(), None))
        );
    }

    #[test]
    fn mcp_servers_are_listed_by_state() {
        let servers: Vec<McpServerStatus> = serde_json::from_value(json!([
            { "name": "docs", "runtimeStatus": "connected", "tools": { "search": {} },
              "toolsError": null, "authStatus": "unsupported" },
            { "name": "mail", "runtimeStatus": "authenticationRequired", "tools": {},
              "toolsError": null, "authStatus": "notLoggedIn" },
            { "name": "db", "runtimeStatus": "failed", "tools": {},
              "toolsError": "could not\n start", "authStatus": "unsupported" },
            { "name": "odd", "runtimeStatus": "sleeping", "tools": {},
              "toolsError": null, "authStatus": null },
        ]))
        .unwrap();
        assert_eq!(
            mcp_text(&servers),
            "**MCP servers:** 4 (1 failed, 1 needs authentication, 1 connected, 1 unknown)\n\n\
             **Failed**\n- `db`: could not start\n\n\
             **Needs authentication**\n- `mail`: not signed in\n\n\
             **Connected**\n- `docs`: 1 tool\n\n\
             **Unknown**\n- `odd`\n\n\
             Run `/mcp reconnect` to restart the servers that are not connected."
        );
        assert_eq!(mcp_text(&[]), "No MCP servers are configured.");
    }

    #[test]
    fn status_shows_usage_and_limits() {
        let usage: ThreadTokenUsage = serde_json::from_value(json!({
            "total": { "totalTokens": 1_234_567, "inputTokens": 1_200, "cachedInputTokens": 950,
                       "outputTokens": 34 },
            "last": { "totalTokens": 50_000 },
            "modelContextWindow": 200_000,
        }))
        .unwrap();
        assert_eq!(
            usage_lines(Some(&usage)),
            [
                "**Token usage:** 1.2M total  (1.2K input + 950 cached input, 34 output)",
                "**Context window:** 25% used (50.0K used / 200.0K)",
            ]
        );
        assert!(usage_lines(None)[0].contains(NOT_AVAILABLE));

        let limits: GetAccountRateLimitsResponse = serde_json::from_value(json!({
            "rateLimits": {
                "primary": { "usedPercent": 40.4, "windowDurationMins": 300, "resetsAt": null },
                "secondary": { "usedPercent": 10, "windowDurationMins": 10_080, "resetsAt": null },
                "credits": { "hasCredits": true, "unlimited": false, "balance": "12" },
            },
            "rateLimitsByLimitId": null,
        }))
        .unwrap();
        assert_eq!(
            limit_lines(Some(limits), Local::now()),
            [
                "**5h limit:** 60% left",
                "**Weekly limit:** 90% left",
                "**Credits:** 12",
            ]
        );
        assert_eq!(
            limit_lines(None, Local::now()),
            [format!("**Limits:** {NOT_AVAILABLE}")]
        );

        let now = Local.with_ymd_and_hms(2026, 3, 2, 9, 0, 0).unwrap();
        let later = now + chrono::Duration::hours(3);
        let limits: GetAccountRateLimitsResponse = serde_json::from_value(json!({
            "rateLimits": {
                "primary": {
                    "usedPercent": 40,
                    "windowDurationMins": 300,
                    "resetsAt": later.timestamp(),
                },
            },
        }))
        .unwrap();
        assert_eq!(
            limit_lines(Some(limits), now),
            [format!(
                "**5h limit:** 60% left (resets 12:00 UTC{})",
                later.format("%:z")
            )]
        );
    }
}
