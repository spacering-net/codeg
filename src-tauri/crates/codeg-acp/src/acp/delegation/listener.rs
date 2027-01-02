//! Main-process side of the `codeg-mcp` round-trip: accept UDS / named-pipe
//! connections from companion processes, validate the per-launch token,
//! resolve the caller's current conversation, and hand off to whoever serves the
//! tool: `acp::collab` for the ones agents have for one another. The listener
//! is the boundary between the wire and them, plus the place where the
//! per-launch token policy is enforced.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::RwLock;

use crate::acp::collab::tools::{Caller, LIST, TELL};
use crate::acp::collab::Collab;
use crate::acp::browser_tools::{
    BrowserActOutcome, BrowserCaptureOutcome, BrowserConsoleOutcome, BrowserEvalOutcome,
    BrowserSnapshotOutcome, BrowserTabOutcome, BrowserTabsOutcome, BrowserToolAccess,
    ERROR_NO_SUCH_TAB,
};
use crate::acp::computer_tools::{
    ComputerActOutcome, ComputerAppsOutcome, ComputerCaptureOutcome, ComputerSnapshotOutcome,
    ComputerToolAccess, ComputerVerifyOutcome, ComputerWindowsOutcome, ERROR_NO_SUCH_TARGET,
};
use crate::acp::delegation::transport::{
    read_frame, write_frame, AgentToolAnswer, AskAnswer, BrokerAgentToolRequest,
    BrokerAskPassedOnRequest, BrokerAskRequest, BrokerBrowserActRequest,
    BrokerBrowserCaptureRequest, BrokerBrowserConsoleRequest, BrokerBrowserEvalRequest,
    BrokerBrowserSnapshotRequest, BrokerBrowserTabOpRequest, BrokerBrowserTabsRequest,
    BrokerComputerActRequest,
    BrokerComputerAppsRequest, BrokerComputerCaptureRequest, BrokerComputerLaunchRequest,
    BrokerComputerSnapshotRequest,
    BrokerComputerVerifyRequest, BrokerComputerWindowsRequest, BrokerCommitFeedbackRequest,
    BrokerFeedbackRequest, BrokerListAssistantsRequest, BrokerMessage,
    BrokerCreateAutomationRequest, BrokerCreateWorkTaskRequest, BrokerResponse,
    BrokerResultSchemaRequest, BrokerSessionRequest, BrokerSubmitResultRequest,
    BrokerTaskCompleteRequest, BrokerTaskProgressRequest,
};
use crate::acp::delegation::assistants::{AssistantLookup, AssistantRosterEntry};
use crate::acp::feedback::{PendingFeedback, SessionFeedbackAccess};
use crate::acp::question::SessionQuestionAccess;
#[cfg(unix)]
use crate::acp::scratch_dir::{is_inside_sweep_scope, SUN_PATH_CAP};
use crate::acp::chat_authoring::{AuthoringContext, AuthoringOutcome, ChatAuthoringAccess};
use crate::acp::result_tool::ResultToolAccess;
use crate::acp::session_info::{SessionInfo, SessionInfoAccess};
use crate::acp::work_task_tools::{TaskReportAck, WorkTaskToolAccess};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::limits::{within_wait, ComputerTurns};

/// The bound-but-not-yet-served socket handed from [`DelegationListener::bind`]
/// to [`DelegationListener::accept_loop`]. A UDS listener on unix; on Windows,
/// the first named-pipe server instance (the loop creates each subsequent one
/// itself).
#[cfg(unix)]
pub type BoundSocket = tokio::net::UnixListener;
#[cfg(windows)]
pub type BoundSocket = tokio::net::windows::named_pipe::NamedPipeServer;

/// Pluggable "what conversation is this parent currently in?" lookup. The
/// production impl wraps `ConnectionManager.get_state`; tests use an
/// in-memory map.
///
/// Kept as a trait so the listener can be unit-tested without spinning up a
/// real `ConnectionManager` or RwLock<SessionState>.
#[async_trait]
pub trait ParentSessionLookup: Send + Sync {
    async fn current_conversation_id(&self, parent_connection_id: &str) -> Option<i32>;
}

/// The tools a launch was given that not every launch of its agent is, decided as
/// it began. Its companion lists no others; one that is called all the same is
/// refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GivenTools {
    /// `tell_agent` and `list_agents`.
    pub agents: bool,
    /// `start_agent` and `stop_agent`.
    pub delegation: bool,
    pub ask: bool,
}

/// Per-launch token entry. Bound at MCP injection time and revoked on parent
/// connection teardown.
#[derive(Debug, Clone)]
pub struct TokenEntry {
    pub parent_connection_id: String,
    pub working_dir: PathBuf,
    /// The caller runs with `CODEG_ACP_HOST_TOOLS=agent`: its own sandbox, not
    /// codeg, governs what it may read (see
    /// [`crate::acp::host_tools_policy::HostToolsPolicy::Agent`]). Anything that
    /// would have codeg touch a file on this caller's behalf must not.
    pub agent_hosts_tools: bool,
    pub given: GivenTools,
    /// How long a call may take before the agent gives it up, a few seconds
    /// less; `None`: as long as it takes. What may wait answers by then.
    pub max_wait: Option<Duration>,
}

#[derive(Default)]
pub struct TokenRegistry {
    inner: RwLock<HashMap<String, TokenEntry>>,
}

impl TokenRegistry {
    pub async fn register(&self, token: String, entry: TokenEntry) {
        self.inner.write().await.insert(token, entry);
    }

    pub async fn revoke(&self, token: &str) {
        self.inner.write().await.remove(token);
    }

    pub async fn lookup(&self, token: &str) -> Option<TokenEntry> {
        self.inner.read().await.get(token).cloned()
    }

    /// Drop every token whose `parent_connection_id` matches. Used on parent
    /// connection teardown so a leaked token can't be reused.
    pub async fn revoke_by_parent(&self, parent_connection_id: &str) {
        let mut map = self.inner.write().await;
        map.retain(|_, entry| entry.parent_connection_id != parent_connection_id);
    }

    /// How many companions are currently reachable, and across how many
    /// distinct parent ACP connections. One token is minted per companion
    /// launch, so `companions` counts injected `codeg-mcp` processes; the two
    /// numbers differ when a connection was re-injected without its old token
    /// having been revoked yet. Read-only — used by the service-status
    /// indicator, never by the wire path.
    pub async fn stats(&self) -> TokenStats {
        let map = self.inner.read().await;
        let parents: std::collections::HashSet<&str> = map
            .values()
            .map(|entry| entry.parent_connection_id.as_str())
            .collect();
        TokenStats {
            companions: map.len(),
            parent_connections: parents.len(),
        }
    }
}

/// Snapshot of [`TokenRegistry`] occupancy. See [`TokenRegistry::stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenStats {
    pub companions: usize,
    pub parent_connections: usize,
}

pub struct DelegationListener {
    /// The agents that agents start.
    pub collab: Collab,
    /// Who may be started as an assistant, for the companion's schema.
    pub assistants: Arc<dyn AssistantLookup>,
    pub tokens: Arc<TokenRegistry>,
    pub parent_lookup: Arc<dyn ParentSessionLookup>,
    /// Pulls pending live-feedback notes for the `check_user_feedback` tool.
    /// Shares the same `tokens` registry and parent-connection scoping as the
    /// agents' tools — one companion, one socket.
    pub feedback: Arc<dyn SessionFeedbackAccess>,
    /// Registers / cancels the blocking `ask_user_question` tool's pending
    /// questions. Same `tokens` registry and parent-connection scoping.
    pub questions: Arc<dyn SessionQuestionAccess>,
    /// Resolves a referenced session for the `get_session_info` tool. Unlike the
    /// other arms this is NOT parent-scoped — it looks any non-deleted session up
    /// by its codeg conversation id (still token-gated against an invalid caller).
    pub session_info: Arc<dyn SessionInfoAccess>,
    /// Records work-task reports (`task_progress` / `task_complete`) against the
    /// task the parent connection is executing. Same token → parent-connection
    /// scoping as the agents' tools.
    pub tasks: Arc<dyn WorkTaskToolAccess>,
    /// Creates automations / board tasks on behalf of the chat that asked
    /// (`create_automation` / `create_work_task`). The impl re-checks the
    /// feature flags at call time, so flipping the setting off stops writes
    /// from sessions that were launched while it was on.
    pub authoring: Arc<dyn ChatAuthoringAccess>,
    /// Lists the built-in browser's tabs, reads a shared page and acts on one
    /// (`browser_list_tabs` / `browser_snapshot` / the action tools). Like the
    /// authoring impl it
    /// re-checks its feature flag at call time; unlike every other arm here it
    /// exists only in the desktop build, because a browser tab is a native
    /// webview — server mode gets `NoBrowserTabs`.
    pub browser: Arc<dyn BrowserToolAccess>,
    /// Lists the desktop's applications and windows and reads a shared window
    /// (`computer_*`). Desktop-only like the browser — server mode gets
    /// `NoComputerDesktop` — and like it, re-checks its switch at call time.
    pub computer: Arc<dyn ComputerToolAccess>,
    /// Whose turn it is there, and how long each may wait for it.
    computer_turns: ComputerTurns,
    /// The schema `submit_result` takes, and the results handed in with it,
    /// on the root connection of a `codeg-cli` run given `--output-schema`.
    /// Same token → parent-connection scoping as the agents' tools.
    pub results: Arc<dyn ResultToolAccess>,
}

impl DelegationListener {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        collab: Collab,
        assistants: Arc<dyn AssistantLookup>,
        tokens: Arc<TokenRegistry>,
        parent_lookup: Arc<dyn ParentSessionLookup>,
        feedback: Arc<dyn SessionFeedbackAccess>,
        questions: Arc<dyn SessionQuestionAccess>,
        session_info: Arc<dyn SessionInfoAccess>,
        tasks: Arc<dyn WorkTaskToolAccess>,
        authoring: Arc<dyn ChatAuthoringAccess>,
        browser: Arc<dyn BrowserToolAccess>,
        computer: Arc<dyn ComputerToolAccess>,
        results: Arc<dyn ResultToolAccess>,
    ) -> Arc<Self> {
        Arc::new(Self {
            collab,
            assistants,
            tokens,
            parent_lookup,
            feedback,
            questions,
            session_info,
            tasks,
            authoring,
            browser,
            computer,
            computer_turns: ComputerTurns::default(),
            results,
        })
    }

    /// Bind the socket, then serve it forever. Kept as the one-call entry
    /// point for callers that don't need to observe the bind separately;
    /// [`DelegationService`](super::service::DelegationService) uses the two
    /// halves so it can report a bind failure to the caller instead of losing
    /// it inside a detached task.
    pub async fn run(self: Arc<Self>, socket_path: PathBuf) -> std::io::Result<()> {
        let bound = Self::bind(&socket_path).await?;
        self.accept_loop(bound, socket_path).await
    }

    /// Take ownership of the socket. Split out from [`Self::accept_loop`] so
    /// the failure every caller actually cares about — the address is taken,
    /// the directory is gone, permissions are wrong — surfaces synchronously.
    ///
    /// Binds a short-lived sibling and `rename`s it onto `socket_path` rather
    /// than unlinking that path and binding it directly. `rename(2)` replaces
    /// the destination atomically, so the path never stops naming a bound
    /// socket, and **a bind that fails leaves whatever was already serving
    /// there reachable and untouched**.
    ///
    /// That invariant is the point. This function is on the recovery path — a
    /// user pressing "start service" on an indicator that may simply have
    /// mis-probed — and unlink-then-bind cannot promise it: with the unlink
    /// done and the bind then failing (fd exhaustion, ENOSPC), a perfectly
    /// healthy socket would have been destroyed to no purpose, by the very
    /// action meant to repair it.
    ///
    /// No fallback to unlink-then-bind on failure, deliberately: BOTH paths are
    /// checked against [`SUN_PATH_CAP`] below (so a length limit cannot reject
    /// one and admit the other) and every remaining failure reason — EMFILE,
    /// ENOSPC, a read-only directory — applies to both, so a fallback would
    /// only reintroduce the destructive window in exactly the conditions that
    /// triggered it.
    ///
    /// # Why the lengths are checked here, before anything else
    ///
    /// `bind(2)` enforces [`SUN_PATH_CAP`] but `rename(2)` does not — it is a
    /// plain directory operation with only `PATH_MAX` to answer to. So an
    /// over-long `socket_path` used to sail through this function: the staged
    /// name bound fine, the rename published it at a path no `connect(2)` on
    /// the system could ever name, and this returned `Ok`. The caller then
    /// reported a healthy service — `task_alive`, no `last_error`, a status
    /// indicator lit green — while every companion process was unable to reach
    /// it. A silent total failure, produced by the safety mechanism.
    ///
    /// Refusing up front converts that into a loud error, and doing it BEFORE
    /// the first filesystem call is what keeps the paragraph above true: there
    /// is no staged entry, no `create_dir_all`, and above all no chance of
    /// disturbing an incumbent socket that is still serving this path.
    ///
    /// The staged path is measured too rather than assumed shorter. It usually
    /// is — `.stg-<pid>-<8 hex>` is 8 bytes under `codeg-delegation-<pid>.sock`
    /// — but that holds only for names at least as long as the staged one, and
    /// a caller passing a SHORT name in a deep directory would otherwise clear
    /// this check and then fail the real `bind` on the staged path instead.
    #[cfg(unix)]
    pub async fn bind(socket_path: &Path) -> std::io::Result<BoundSocket> {
        let staging = Self::staging_socket_path(socket_path);
        // Pure: `staging_socket_path` only reshapes the name, so both operands
        // exist before this function has touched the filesystem at all.
        for path in [socket_path, staging.as_path()] {
            if !fits_sun_path(path) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "socket path is {} bytes; AF_UNIX addresses cap at {} here. \
                         A `rename` onto this path would succeed and publish a socket \
                         nothing could connect to, so it is refused instead. Point \
                         TMPDIR at a shorter directory: {}",
                        path.as_os_str().len(),
                        SUN_PATH_CAP - 1,
                        path.display(),
                    ),
                ));
            }
        }
        if let Some(parent) = socket_path.parent() {
            // Compared as WRITTEN, not resolved: `default_socket_path` builds
            // the fallback by joining onto `short_socket_dir()`, so the two
            // spellings are byte-identical. Anything that canonicalized the
            // path upstream would take the other branch — on macOS `/tmp` is a
            // symlink to `/private/tmp` — and silently lose the guard below, so
            // keep this function's input un-normalized.
            if parent == short_socket_dir() {
                // Our own fallback directory, and it lives in a `1777` /tmp: it
                // can be waiting for us as another account's directory or as a
                // symlink aimed elsewhere. `create_root` creates it `0700` and
                // refuses both, and unlike the branch below its error is
                // PROPAGATED — a squatted directory must fail the bind, not
                // quietly host our socket.
                //
                // Re-worded on the way out: `create_root` says "scratch root",
                // which is the wrong noun for a broker socket and would send
                // whoever reads it off the status indicator into the wrong
                // subsystem.
                crate::acp::scratch_dir::create_root(parent).map_err(|e| {
                    std::io::Error::new(
                        e.kind(),
                        format!(
                            "cannot use {} for the delegation socket: {e}",
                            parent.display()
                        ),
                    )
                })?;
            } else {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
        }
        // Clear a leftover from a bind that died between these two steps.
        let _ = tokio::fs::remove_file(&staging).await;
        let listener = tokio::net::UnixListener::bind(&staging)?;
        if let Err(e) = tokio::fs::rename(&staging, socket_path).await {
            // Don't leave the staged entry for the next bind to trip over.
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(e);
        }
        tracing::info!(target: "codeg_lib::acp::delegation::listener", "[delegation] listening on UDS {}", socket_path.display());
        Ok(listener)
    }

    /// Sibling path for [`Self::bind`]'s staged socket.
    ///
    /// PID-scoped like the socket itself, then salted. The PID is what makes it
    /// safe: the staging directory is `$TMPDIR`, shared with every other codeg
    /// process, and two binds that picked the same staged name could interleave
    /// into real corruption — one process's `remove_file` clearing the other's
    /// staged entry, then its own bind recreating it under that name, so the
    /// first process's `rename` publishes the *second* process's socket at its
    /// path. No two live processes share a PID, so that can't happen across
    /// processes; the salt covers the only within-process caller that isn't
    /// already serialized by `DelegationService`'s state lock.
    ///
    /// The whole name is deliberately SHORTER than a real socket name
    /// (`codeg-delegation-<pid>.sock`): `sun_path` caps a unix socket address
    /// at 104 bytes on macOS, and a staged path longer than the real one could
    /// fail to bind where the real path would have succeeded — turning a safety
    /// measure into a startup failure. Replacing the file name rather than
    /// appending to it keeps the staged path the cheaper of the two.
    #[cfg(unix)]
    fn staging_socket_path(socket_path: &Path) -> PathBuf {
        let salt = uuid::Uuid::new_v4().simple().to_string();
        socket_path.with_file_name(format!(
            ".stg-{}-{}",
            std::process::id(),
            &salt[..8]
        ))
    }

    #[cfg(windows)]
    pub async fn bind(socket_path: &Path) -> std::io::Result<BoundSocket> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let path_str = socket_path.to_string_lossy().to_string();
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&path_str)?;
        tracing::info!(target: "codeg_lib::acp::delegation::listener", "[delegation] listening on named pipe {path_str}");
        Ok(server)
    }

    /// Run the accept loop until the socket is unbound. Errors on accept are
    /// logged and the loop continues — a single bad connection can't bring
    /// down the listener.
    #[cfg(unix)]
    pub async fn accept_loop(
        self: Arc<Self>,
        listener: BoundSocket,
        _socket_path: PathBuf,
    ) -> std::io::Result<()> {
        loop {
            match listener.accept().await {
                Ok((mut conn, _)) => {
                    let me = Arc::clone(&self);
                    tokio::spawn(async move {
                        if let Err(e) = me.serve_one(&mut conn).await {
                            tracing::error!(target: "codeg_lib::acp::delegation::listener", "[delegation] connection failed: {e}");
                        }
                    });
                }
                Err(e) => {
                    tracing::error!(target: "codeg_lib::acp::delegation::listener", "[delegation] accept failed: {e}");
                    // Brief backoff so a persistent accept error doesn't pin a core.
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }

    /// Windows variant: follow Tokio's recommended accept pattern — wait for a
    /// connect, immediately create the *next* server instance, then hand the
    /// connected instance off to a worker. This keeps a pipe instance
    /// available at all times, so clients calling `ClientOptions::open()`
    /// between connections don't see `NotFound`.
    #[cfg(windows)]
    pub async fn accept_loop(
        self: Arc<Self>,
        bound: BoundSocket,
        socket_path: PathBuf,
    ) -> std::io::Result<()> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let path_str = socket_path.to_string_lossy().to_string();
        let mut server = bound;
        loop {
            if let Err(e) = server.connect().await {
                tracing::error!(target: "codeg_lib::acp::delegation::listener", "[delegation] connect failed: {e}");
                // Re-create the instance so the next iteration has a fresh
                // listener; a failed connect leaves the current one unusable.
                server = ServerOptions::new().create(&path_str)?;
                continue;
            }
            let connected = server;
            // Re-bind BEFORE serving the current client, so a client that
            // opens during this turn finds a server instance to connect to.
            server = ServerOptions::new().create(&path_str)?;
            let me = Arc::clone(&self);
            tokio::spawn(async move {
                let mut conn = connected;
                if let Err(e) = me.serve_one(&mut conn).await {
                    tracing::error!(target: "codeg_lib::acp::delegation::listener", "[delegation] connection failed: {e}");
                }
            });
        }
    }

    /// Stream-generic per-connection handler. Exposed so unit tests can drive
    /// it over `tokio::io::duplex` instead of a real socket.
    pub async fn serve_one<C>(&self, conn: &mut C) -> std::io::Result<()>
    where
        C: AsyncReadExt + AsyncWriteExt + Unpin,
    {
        let msg: BrokerMessage = read_frame(conn).await?;
        let resp = match msg {
            // Untokened on purpose — see `BrokerMessage::Ping`. Answered before
            // anything else is touched so the probe measures the serve path and
            // nothing more.
            BrokerMessage::Ping => BrokerResponse {
                outcome: serde_json::json!({ "ok": true }),
            },
            BrokerMessage::ListAssistants(req) => BrokerResponse {
                outcome: self.process_list_assistants(req).await,
            },
            // At once, or within the few seconds `tell_agent` gives a message
            // to arrive.
            BrokerMessage::AgentTool(req) => outcome_response(&self.process_agent_tool(req).await)?,
            BrokerMessage::Feedback(req) => {
                // at-least-once delivery: READ pending notes (no mutation),
                // WRITE the response, and COMMIT them delivered ONLY on a
                // successful write. A dropped/failed write skips the commit, so
                // the notes stay pending for the agent's next check.
                match self.feedback_target(&req).await {
                    None => {
                        // Invalid token: return an empty envelope (no leak of
                        // whether any feedback exists), nothing to commit.
                        write_frame(conn, &feedback_response(&[], None)?).await?;
                    }
                    Some(parent_conn_id) => {
                        let pending = self
                            .feedback
                            .read_pending_feedback(&parent_conn_id)
                            .await;
                        // Extensions (plan §7.3): each note goes as its admitted
                        // wire text, its activations checked once more first;
                        // the guard holds the hand-over in flight until the
                        // response is written. Switched off since a note was
                        // admitted: it goes as the person wrote it.
                        let (pending, _handover) =
                            if crate::acp::prompt_admission::enabled() {
                                crate::acp::prompt_admission::recheck_pending_feedback_held(
                                    &parent_conn_id,
                                    pending,
                                )
                                .await
                            } else {
                                (
                                    crate::acp::prompt_admission::pending_feedback_originals(
                                        &parent_conn_id,
                                        pending,
                                    ),
                                    None,
                                )
                            };
                        // The wire payloads can be longer than the notes the
                        // batch was bounded on (extension frames, a fresh
                        // re-admission): bounded again, so the response stays
                        // within what the companion reads, and the notes left
                        // out stay pending for the next check.
                        let pending = crate::acp::feedback::bounded_feedback_batch(
                            pending,
                            crate::acp::feedback::MAX_FEEDBACK_RESPONSE_BYTES,
                        );
                        // Read-only: the response carries the note ids
                        // (`_commit_ids`); delivery is committed LATER, by the
                        // companion's `CommitFeedback` once it actually returns
                        // the result to the agent. So a cancel that suppresses
                        // the agent-facing response leaves the notes pending.
                        // What other agents wrote, a part of its own. Handed
                        // out once; its commit says that it was passed on.
                        let from_agents = self.collab.laid_out(&parent_conn_id).await;
                        write_frame(conn, &feedback_response(&pending, from_agents)?).await?;
                    }
                }
                return Ok(());
            }
            BrokerMessage::CommitFeedback(req) => {
                self.process_commit_feedback(req).await;
                // Empty ack so the companion can confirm the listener saw it.
                BrokerResponse {
                    outcome: Value::Null,
                }
            }
            BrokerMessage::Ask(req) => {
                // The question outlives this call: the call waits until the
                // user answers, for as long as the agent lets it, or until the
                // companion drops the connection (it never writes a second
                // frame on it, so the read ends with that alone).
                let gone = CancellationToken::new();
                let asked = self.process_ask(req, gone.clone());
                tokio::pin!(asked);
                let mut probe = [0u8; 1];
                let answer = tokio::select! {
                    biased;
                    answer = &mut asked => Some(answer),
                    _ = conn.read(&mut probe) => None,
                };
                let Some(answer) = answer else {
                    gone.cancel();
                    asked.await;
                    return Ok(());
                };
                let lost = match &answer {
                    AskAnswer::Answered { delivery_id, .. } => delivery_id.clone(),
                    AskAnswer::Waiting => None,
                };
                let written = write_frame(conn, &outcome_response(&answer)?).await;
                if let (Err(_), Some(delivery_id)) = (&written, lost) {
                    self.collab.answer_lost(&delivery_id).await;
                }
                return written;
            }
            BrokerMessage::AskPassedOn(req) => {
                self.process_ask_passed_on(req).await;
                BrokerResponse {
                    outcome: Value::Null,
                }
            }
            BrokerMessage::SessionInfo(req) => {
                // Read-only resolution (DB + a bounded transcript parse). No
                // peer-close race needed: unlike Ask this never blocks on
                // a long-poll or a human — the bounded parse always completes —
                // and there is nothing to tear down on cancel.
                session_response(self.process_session_info(req).await)?
            }
            BrokerMessage::TaskProgress(req) => {
                task_ack_response(self.process_task_progress(req).await)?
            }
            BrokerMessage::TaskComplete(req) => {
                task_ack_response(self.process_task_complete(req).await)?
            }
            // Both bounded and quick — a lookup, and a check against a
            // compiled schema — so no peer-close race either.
            BrokerMessage::ResultSchema(req) => BrokerResponse {
                outcome: serde_json::json!({ "schema": self.process_result_schema(req).await }),
            },
            BrokerMessage::SubmitResult(req) => {
                let outcome = self.process_submit_result(req).await;
                BrokerResponse {
                    outcome: serde_json::to_value(&outcome).map_err(|e| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
                    })?,
                }
            }
            BrokerMessage::CreateAutomation(req) => {
                // A bounded DB write. Like SessionInfo it never long-polls, so
                // there is no peer-close race to run — and unlike Ask there is
                // nothing to tear down if the caller cancels: either the row
                // landed or it didn't, and the response is simply dropped.
                authoring_response(self.process_create_automation(req).await)?
            }
            BrokerMessage::CreateWorkTask(req) => {
                authoring_response(self.process_create_work_task(req).await)?
            }
            BrokerMessage::PersonalAgent(req) if req.tool == "dispatch_wait" => {
                // The one personal-agent tool that waits (for news of the
                // assistant's work, a bounded while). It changes nothing —
                // what it hands the turn is noted, never settled, until the
                // turn's reply says it reported it — so a companion that
                // cancels and drops the socket just ends the wait, raced
                // against peer-close as `Ask` is.
                let wait_fut = self.process_personal_agent(req);
                tokio::pin!(wait_fut);
                let mut probe = [0u8; 1];
                let outcome = tokio::select! {
                    biased;
                    outcome = &mut wait_fut => outcome,
                    _ = conn.read(&mut probe) => return Ok(()),
                };
                BrokerResponse {
                    outcome: serde_json::to_value(&outcome).map_err(|e| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
                    })?,
                }
            }
            BrokerMessage::PersonalAgent(req) => {
                // Bounded DB work that never waits on a turn or a person —
                // every other personal-agent tool returns at once — so, like
                // CreateWorkTask, no peer-close race.
                let outcome = self.process_personal_agent(req).await;
                BrokerResponse {
                    outcome: serde_json::to_value(&outcome).map_err(|e| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
                    })?,
                }
            }
            BrokerMessage::BrowserTabs(req) => {
                // A registry read. No peer-close race for the same reason as
                // SessionInfo: it cannot block on anything.
                browser_tabs_response(self.process_browser_tabs(req).await)?
            }
            BrokerMessage::BrowserSnapshot(req) => {
                // This one CAN take a moment — it evaluates in the page's
                // isolated world and waits for the answer — but it is bounded
                // by the read's own 15 s engine timeout rather than by a human
                // or a long-poll, and abandoning it early would leave the
                // activity line unwritten while the page had already been
                // read. So no peer-close race here either: the read runs to its
                // own end, and a caller that walked away simply gets no answer.
                browser_snapshot_response(self.process_browser_snapshot(req).await)?
            }
            BrokerMessage::BrowserAct(req) => {
                // Same shape as the read: bounded by the engine's own
                // timeouts, and an action that has happened has to leave its
                // line on the strip whether or not the caller is still there.
                browser_act_response(self.process_browser_act(req).await)?
            }
            BrokerMessage::BrowserConsole(req) => {
                // A registry read, like the listing; nothing to block on.
                browser_console_response(self.process_browser_console(req).await)?
            }
            BrokerMessage::BrowserCapture(req) => {
                // Bounded by the capture's own engine timeout, as the read
                // is; the line it leaves on the strip is written on the
                // codeg side whether or not the caller waits.
                browser_capture_response(self.process_browser_capture(req).await)?
            }
            BrokerMessage::BrowserEval(req) => {
                // The one browser message that waits on a human, so it can sit
                // here for a couple of minutes, or as long as the agent gives a
                // call. Still no peer-close race: the question is in front of a
                // person, and whipping it away because the agent's socket went
                // quiet would train them to dismiss dialogs that vanish.
                browser_eval_response(self.process_browser_eval(req).await)?
            }
            BrokerMessage::BrowserTabOp(req) => {
                // Bounded by the settle timeout on the codeg side. No
                // peer-close race for the same reason the snapshot arm has
                // none: dropping the future mid-flight would leave a tab open
                // (or a page navigated) with nothing on the strip to say so.
                browser_tab_op_response(self.process_browser_tab_op(req).await)?
            }
            BrokerMessage::ComputerApps(req) => {
                // One driver listing behind the helper, bounded by the
                // helper's own timeout. No peer-close race, as for the
                // browser listing: nothing here waits on a person.
                computer_response(&self.process_computer_apps(req).await)?
            }
            BrokerMessage::ComputerWindows(req) => {
                computer_response(&self.process_computer_windows(req).await)?
            }
            BrokerMessage::ComputerCapture(req) => {
                // Like the browser capture: the read runs to its own end, so
                // the activity line it writes on the codeg side is never
                // skipped because the caller walked away.
                computer_capture_response(self.process_computer_capture(req).await)?
            }
            BrokerMessage::ComputerSnapshot(req) => {
                computer_response(&self.process_computer_snapshot(req).await)?
            }
            BrokerMessage::ComputerVerify(req) => {
                computer_response(&self.process_computer_verify(req).await)?
            }
            BrokerMessage::ComputerAct(req) => {
                // Once begun it runs to its end, whoever still waits: an action
                // cannot be recalled halfway, and the line it leaves on the
                // panel's activity list must not depend on the caller.
                computer_response(&self.process_computer_act(req).await)?
            }
            BrokerMessage::ComputerLaunch(req) => {
                // To its end, as an action: a started application cannot be
                // recalled either.
                computer_response(&self.process_computer_launch(req).await)?
            }
            BrokerMessage::ComputerClipboard(req) => {
                // To its end: a write cannot be recalled.
                computer_response(&self.process_computer_clipboard(req).await)?
            }
            // Extension seam (§7.7): the launch's extension tools, as bound to
            // its token at injection. Always answered; empty for an unknown
            // token or a caller whose agent hosts its own tools.
            BrokerMessage::ListExtensionTools(req) => {
                let list = crate::acp::ext_tools::list_launch_tools(&self.tokens, req).await;
                BrokerResponse {
                    outcome: serde_json::to_value(&list).map_err(|e| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
                    })?,
                }
            }
            // Extension seam (§7.7): one extension tool call (up to 30 s),
            // raced against peer-close as `Ask` is: a companion that
            // cancels and drops the socket cancels the call.
            BrokerMessage::CallExtensionTool(req) => {
                let call_fut = crate::acp::ext_tools::call_launch_tool(
                    &self.tokens,
                    self.parent_lookup.as_ref(),
                    req,
                );
                tokio::pin!(call_fut);
                let mut probe = [0u8; 1];
                let outcome = tokio::select! {
                    biased;
                    outcome = &mut call_fut => outcome,
                    _ = conn.read(&mut probe) => return Ok(()),
                };
                BrokerResponse {
                    outcome: serde_json::to_value(&outcome).map_err(|e| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
                    })?,
                }
            }
            // Extension seam (§7.7): cancel a call by its handle; a null ack.
            BrokerMessage::CancelExtensionTool(req) => {
                crate::acp::ext_tools::cancel_launch_tool(&self.tokens, req).await;
                BrokerResponse {
                    outcome: Value::Null,
                }
            }
        };
        write_frame(conn, &resp).await?;
        Ok(())
    }

    /// Validate the token and hand a call of a tool agents have for one another
    /// to who runs them.
    async fn process_agent_tool(&self, req: BrokerAgentToolRequest) -> AgentToolAnswer {
        let refused = |why: &str| AgentToolAnswer {
            text: why.to_owned(),
            is_error: true,
        };
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return refused("This session has ended.");
        };
        let given = match req.tool.as_str() {
            TELL | LIST => entry.given.agents,
            _ => entry.given.delegation,
        };
        if !given {
            return refused("This agent has no such tool.");
        }
        let conversation_id = self
            .parent_lookup
            .current_conversation_id(&entry.parent_connection_id)
            .await;
        let Some(conversation_id) = conversation_id else {
            return refused("This session has no conversation yet.");
        };
        let caller = Caller {
            connection_id: entry.parent_connection_id,
            conversation_id,
            working_dir: entry.working_dir,
        };
        let answer = self.collab.call(&caller, &req.tool, &req.arguments).await;
        AgentToolAnswer {
            text: answer.text,
            is_error: answer.is_error,
        }
    }

    /// Ask the user, and wait for them as long as the call may. A bad token, or
    /// that of a launch without the tool, counts as declined: the agent goes on
    /// by its own judgment, and isn't told which it was. `gone`: nobody waits for the answer any more.
    async fn process_ask(&self, req: BrokerAskRequest, gone: CancellationToken) -> AskAnswer {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return declined();
        };
        if !entry.given.ask {
            return declined();
        }
        self.questions
            .ask(
                &entry.parent_connection_id,
                req.questions,
                req.for_input,
                entry.max_wait,
                gone,
            )
            .await
    }

    async fn process_ask_passed_on(&self, req: BrokerAskPassedOnRequest) {
        if self.tokens.lookup(&req.token).await.is_none() {
            return;
        }
        if req.passed_on {
            self.collab.answer_passed_on(&req.delivery_id).await;
        } else {
            self.collab.answer_lost(&req.delivery_id).await;
        }
    }

    /// Validate the token and resolve the `check_user_feedback` target: the
    /// caller's parent connection id. `None` on an invalid token — the LLM can't
    /// usefully distinguish "no notes" from "bad token", and we don't leak which.
    async fn feedback_target(&self, req: &BrokerFeedbackRequest) -> Option<String> {
        let entry = self.tokens.lookup(&req.token).await?;
        Some(entry.parent_connection_id)
    }

    /// Mark the named feedback notes delivered, after the companion confirms it
    /// returned them to the agent. Token-scoped to the parent connection. Unknown
    /// tokens are dropped (no LLM on the receiving end to react).
    async fn process_commit_feedback(&self, req: BrokerCommitFeedbackRequest) {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return;
        };
        self.feedback
            .commit_feedback_delivered(&entry.parent_connection_id, req.ids)
            .await;
        if let Some(delivery_id) = &req.delivery_id {
            self.collab.picked_up(delivery_id).await;
        }
    }

    /// Validate the token and resolve the `get_session_info` target. An invalid
    /// token yields a `found:false` outcome (the LLM can't usefully distinguish it
    /// from a deleted session, and we don't leak which).
    ///
    /// SCOPE (deliberate, user-confirmed): the lookup is by codeg conversation id
    /// and is intentionally NOT scoped to the caller's parent connection or to the
    /// session ids actually referenced in the prompt — any non-deleted session
    /// resolves. This is sound in codeg's single-tenant trust model: there is no
    /// per-user isolation anywhere (desktop is one local user; server mode shares
    /// one `CODEG_TOKEN` + one data dir across an operator's devices), the user can
    /// already open every session in the UI, and the agent already has full
    /// filesystem access to every agent's raw session files via its own tools — so
    /// reading session metadata by id is strictly less capability than the agent
    /// already holds, not an escalation. The token gate above still prevents an
    /// unrelated process from reaching the broker at all.
    async fn process_session_info(&self, req: BrokerSessionRequest) -> SessionInfo {
        if self.tokens.lookup(&req.token).await.is_none() {
            return SessionInfo::not_found(req.session_id);
        }
        self.session_info
            .resolve(req.session_id, req.max_messages.unwrap_or(0), req.before)
            .await
    }

    /// Validate the token and list the browser tabs an agent may know about.
    ///
    /// An invalid token gets the same answer a runtime with no browser gets:
    /// an empty list. Consistent with every other arm here — a caller that
    /// cannot prove it is a companion learns nothing, not even whether the
    /// user has any tabs open.
    ///
    /// Not scoped to the caller's parent connection, for the reason spelled
    /// out on [`BrokerBrowserTabsRequest`]: tabs belong to the user, and what
    /// an agent may read of one is the per-tab grant.
    async fn process_browser_tabs(&self, req: BrokerBrowserTabsRequest) -> BrowserTabsOutcome {
        if self.tokens.lookup(&req.token).await.is_none() {
            return BrowserTabsOutcome::default();
        }
        self.browser.list_tabs().await
    }

    /// Validate the token and read one shared page.
    ///
    /// An invalid token is told the tab does not exist — the same answer a
    /// wrong id gets, so a caller off the street cannot use the refusal codes
    /// to probe which tabs are open or which of them are shared.
    async fn process_browser_snapshot(
        &self,
        req: BrokerBrowserSnapshotRequest,
    ) -> BrowserSnapshotOutcome {
        if self.tokens.lookup(&req.token).await.is_none() {
            return BrowserSnapshotOutcome::refused(
                &req.tab_id,
                ERROR_NO_SUCH_TAB,
                format!("No browser tab {} is open.", req.tab_id),
            );
        }
        self.browser.snapshot(&req.tab_id, req.max_chars).await
    }

    /// Validate the token and act on one shared page. An invalid token gets
    /// the same "no such tab" a wrong id gets, for the reason given on
    /// [`Self::process_browser_snapshot`].
    async fn process_browser_act(&self, req: BrokerBrowserActRequest) -> BrowserActOutcome {
        if self.tokens.lookup(&req.token).await.is_none() {
            return BrowserActOutcome::refused(
                &req.tab_id,
                ERROR_NO_SUCH_TAB,
                format!("No browser tab {} is open.", req.tab_id),
            );
        }
        self.browser.act(&req.tab_id, req.request).await
    }

    /// Validate the token and read one shared page's console; an invalid
    /// token gets "no such tab", as everywhere here.
    async fn process_browser_console(
        &self,
        req: BrokerBrowserConsoleRequest,
    ) -> BrowserConsoleOutcome {
        if self.tokens.lookup(&req.token).await.is_none() {
            return BrowserConsoleOutcome::refused(
                &req.tab_id,
                ERROR_NO_SUCH_TAB,
                format!("No browser tab {} is open.", req.tab_id),
            );
        }
        self.browser.console(&req.tab_id, req.query).await
    }

    /// Validate the token and capture one shared page; an invalid token gets
    /// "no such tab", as everywhere here.
    async fn process_browser_capture(
        &self,
        req: BrokerBrowserCaptureRequest,
    ) -> BrowserCaptureOutcome {
        if self.tokens.lookup(&req.token).await.is_none() {
            return BrowserCaptureOutcome::refused(
                &req.tab_id,
                ERROR_NO_SUCH_TAB,
                format!("No browser tab {} is open.", req.tab_id),
            );
        }
        self.browser.capture(&req.tab_id, req.request).await
    }

    /// Validate the token and run one snippet on one shared page; an invalid
    /// token gets "no such tab", as everywhere here.
    ///
    /// Checking the token BEFORE the access impl matters more here than
    /// anywhere else on this surface: the impl is what raises the dialog, and
    /// a caller with no standing must not be able to put a question in front
    /// of the user at all.
    async fn process_browser_eval(&self, req: BrokerBrowserEvalRequest) -> BrowserEvalOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return BrowserEvalOutcome::refused(
                &req.tab_id,
                ERROR_NO_SUCH_TAB,
                format!("No browser tab {} is open.", req.tab_id),
            );
        };
        self.browser
            .eval(&req.tab_id, req.request, entry.max_wait)
            .await
    }

    /// Validate the token and open / navigate / close one tab.
    ///
    /// The token is checked before the access impl, as everywhere here: an
    /// invalid one must not be able to open a tab on the user's screen, and
    /// hears the same "no such tab" every other unauthenticated round trip
    /// gets. An `Open` has no tab to name, so it hears the note instead —
    /// which reveals nothing either, being what a session with the browser
    /// switched off also hears.
    async fn process_browser_tab_op(&self, req: BrokerBrowserTabOpRequest) -> BrowserTabOutcome {
        if self.tokens.lookup(&req.token).await.is_none() {
            let tab_id = req.op.tab_id();
            return BrowserTabOutcome::refused(
                tab_id,
                ERROR_NO_SUCH_TAB,
                match tab_id {
                    Some(tab_id) => format!("No browser tab {tab_id} is open."),
                    None => crate::acp::browser_tools::NO_BROWSER_NOTE.to_string(),
                },
            );
        }
        self.browser.tab_op(req.op).await
    }

    /// Validate the token and list the running applications. An invalid token
    /// hears what a runtime with no desktop hears: nothing is listed, so a
    /// caller that cannot prove it is a companion learns nothing about what
    /// is running.
    async fn process_computer_apps(&self, req: BrokerComputerAppsRequest) -> ComputerAppsOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return ComputerAppsOutcome::default();
        };
        let computer = Arc::clone(&self.computer);
        self.computer_turns
            .read(entry.max_wait, async move { computer.list_apps().await })
            .await
            .unwrap_or_else(|late| ComputerAppsOutcome::refused(late.slug(), late.note()))
    }

    /// Validate the token and list the windows. Same unauthenticated answer as
    /// the application listing.
    async fn process_computer_windows(
        &self,
        req: BrokerComputerWindowsRequest,
    ) -> ComputerWindowsOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return ComputerWindowsOutcome::default();
        };
        let computer = Arc::clone(&self.computer);
        self.computer_turns
            .read(entry.max_wait, async move { computer.list_windows(req.pid).await })
            .await
            .unwrap_or_else(|late| ComputerWindowsOutcome::refused(late.slug(), late.note()))
    }

    /// An invalid token is told the window does not exist — the answer a
    /// wrong id gets — so the refusal codes cannot be used from outside to
    /// probe which windows exist or which are shared.
    async fn process_computer_capture(
        &self,
        req: BrokerComputerCaptureRequest,
    ) -> ComputerCaptureOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return ComputerCaptureOutcome::refused(
                &req.target_id,
                ERROR_NO_SUCH_TARGET,
                crate::acp::computer_tools::no_such_target_note(&req.target_id),
            );
        };
        let (computer, target_id) = (Arc::clone(&self.computer), req.target_id.clone());
        let work = async move {
            computer.capture(&req.target_id, req.max_dimension).await
        };
        self.computer_turns
            .read(entry.max_wait, work)
            .await
            .unwrap_or_else(|late| {
                ComputerCaptureOutcome::refused(&target_id, late.slug(), late.note())
            })
    }

    async fn process_computer_snapshot(
        &self,
        req: BrokerComputerSnapshotRequest,
    ) -> ComputerSnapshotOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return ComputerSnapshotOutcome::refused(
                &req.target_id,
                ERROR_NO_SUCH_TARGET,
                crate::acp::computer_tools::no_such_target_note(&req.target_id),
            );
        };
        let (computer, target_id) = (Arc::clone(&self.computer), req.target_id.clone());
        let work = async move {
            computer.snapshot(&req.target_id, req.request).await
        };
        self.computer_turns
            .read(entry.max_wait, work)
            .await
            .unwrap_or_else(|late| {
                ComputerSnapshotOutcome::refused(&target_id, late.slug(), late.note())
            })
    }

    async fn process_computer_verify(
        &self,
        req: BrokerComputerVerifyRequest,
    ) -> ComputerVerifyOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return ComputerVerifyOutcome::refused(
                &req.target_id,
                ERROR_NO_SUCH_TARGET,
                crate::acp::computer_tools::no_such_target_note(&req.target_id),
            );
        };
        let (computer, target_id) = (Arc::clone(&self.computer), req.target_id.clone());
        let work = async move {
            computer.verify(&req.target_id, req.request).await
        };
        self.computer_turns
            .read(entry.max_wait, work)
            .await
            .unwrap_or_else(|late| {
                ComputerVerifyOutcome::refused(&target_id, late.slug(), late.note())
            })
    }

    /// Same unauthenticated answer as a read: an invalid token is told the
    /// window does not exist, and nothing is done.
    async fn process_computer_act(&self, req: BrokerComputerActRequest) -> ComputerActOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return ComputerActOutcome::refused(
                &req.target_id,
                ERROR_NO_SUCH_TARGET,
                crate::acp::computer_tools::no_such_target_note(&req.target_id),
            );
        };
        let (computer, target_id) = (Arc::clone(&self.computer), req.target_id.clone());
        let work = async move {
            computer
                .act(&req.target_id, req.request, req.delivery)
                .await
        };
        self.computer_turns
            .act(entry.max_wait, work)
            .await
            .unwrap_or_else(|late| {
                ComputerActOutcome::refused(&target_id, late.slug(), late.note())
            })
    }

    /// Validate the token and start the application. An invalid token hears
    /// what a runtime with no desktop hears, and nothing is started.
    async fn process_computer_launch(
        &self,
        req: BrokerComputerLaunchRequest,
    ) -> crate::acp::computer_tools::ComputerLaunchOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return crate::acp::computer_tools::ComputerLaunchOutcome::refused(
                crate::acp::computer_tools::ERROR_UNAVAILABLE,
                crate::acp::computer_tools::NO_DESKTOP_NOTE,
            );
        };
        let computer = Arc::clone(&self.computer);
        self.computer_turns
            .act(entry.max_wait, async move {
                computer.launch_app(req.name, req.key).await
            })
            .await
            .unwrap_or_else(|late| {
                crate::acp::computer_tools::ComputerLaunchOutcome::refused(
                    late.slug(),
                    late.note(),
                )
            })
    }

    /// Validate the token and read or write the clipboard. An invalid token
    /// hears what a runtime with no desktop hears, and nothing is done.
    async fn process_computer_clipboard(
        &self,
        req: crate::acp::delegation::transport::BrokerComputerClipboardRequest,
    ) -> crate::acp::computer_tools::ComputerClipboardOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return crate::acp::computer_tools::ComputerClipboardOutcome::refused(
                crate::acp::computer_tools::ERROR_UNAVAILABLE,
                crate::acp::computer_tools::NO_DESKTOP_NOTE,
            );
        };
        let computer = Arc::clone(&self.computer);
        self.computer_turns
            .act(entry.max_wait, async move {
                computer.clipboard(req.op).await
            })
            .await
            .unwrap_or_else(|late| {
                crate::acp::computer_tools::ComputerClipboardOutcome::refused(
                    late.slug(),
                    late.note(),
                )
            })
    }

    /// Validate the token and hand the progress report to the task engine,
    /// which resolves the parent connection to its owning task + generation.
    async fn process_task_progress(&self, req: BrokerTaskProgressRequest) -> TaskReportAck {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return TaskReportAck::rejected("invalid token");
        };
        self.tasks
            .report_progress(&entry.parent_connection_id, &req.message)
            .await
    }

    /// Validate the token and hand the final verdict to the task engine.
    async fn process_task_complete(&self, req: BrokerTaskCompleteRequest) -> TaskReportAck {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return TaskReportAck::rejected("invalid token");
        };
        self.tasks
            .complete(
                &entry.parent_connection_id,
                &req.verdict,
                req.summary.as_deref(),
                &req.thread_replies,
            )
            .await
    }

    /// Validate the token and look up the schema `submit_result` takes on the
    /// caller's connection. An invalid token hears what a connection asked
    /// for no result hears.
    async fn process_result_schema(&self, req: BrokerResultSchemaRequest) -> Option<Value> {
        let entry = self.tokens.lookup(&req.token).await?;
        self.results.schema(&entry.parent_connection_id).await
    }

    /// Validate the token and check the result against the caller's schema.
    async fn process_submit_result(
        &self,
        req: BrokerSubmitResultRequest,
    ) -> crate::cli_run::output_schema::SubmitOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return crate::cli_run::output_schema::SubmitOutcome::not_asked();
        };
        self.results
            .submit(&entry.parent_connection_id, req.result)
            .await
    }

    /// Resolve the caller's [`AuthoringContext`] from its per-launch token: the
    /// conversation it is currently in (for defaulting the target project) plus
    /// the working directory recorded at injection. `None` when the token is
    /// invalid — the caller gets a soft refusal, not a leak of whether the token
    /// merely expired.
    async fn authoring_context(&self, token: &str) -> Option<AuthoringContext> {
        let entry = self.tokens.lookup(token).await?;
        let conversation_id = self
            .parent_lookup
            .current_conversation_id(&entry.parent_connection_id)
            .await;
        Some(AuthoringContext {
            conversation_id,
            working_dir: entry.working_dir,
            host_reads_files: !entry.agent_hosts_tools,
        })
    }

    /// Validate the token and hand the automation spec to the authoring impl,
    /// which re-checks the feature flag before writing.
    async fn process_create_automation(
        &self,
        req: BrokerCreateAutomationRequest,
    ) -> AuthoringOutcome {
        let Some(ctx) = self.authoring_context(&req.token).await else {
            return AuthoringOutcome::rejected("automation", "invalid token");
        };
        self.authoring.create_automation(ctx, req.spec).await
    }

    /// Validate the token and hand the task spec to the authoring impl.
    async fn process_create_work_task(&self, req: BrokerCreateWorkTaskRequest) -> AuthoringOutcome {
        let Some(ctx) = self.authoring_context(&req.token).await else {
            return AuthoringOutcome::rejected("work_task", "invalid token");
        };
        self.authoring.create_work_task(ctx, req.spec).await
    }

    /// Validate the token and hand the call to the personal agent's engine,
    /// which answers only its own current connection. The socket is gated by
    /// the token alone and `--features` is a string in the agent's MCP config,
    /// so hiding the tools from every other companion is not enough: the
    /// engine re-checks that the caller is the personal agent.
    async fn process_personal_agent(
        &self,
        req: crate::acp::delegation::transport::BrokerPersonalAgentRequest,
    ) -> crate::acp::pa_bridge::ToolOutcome {
        let Some(entry) = self.tokens.lookup(&req.token).await else {
            return crate::acp::pa_bridge::ToolOutcome::refused("invalid token");
        };
        let arguments = if req.tool == "dispatch_wait" {
            within_wait(req.arguments, entry.max_wait)
        } else {
            req.arguments
        };
        crate::acp::pa_bridge::call_tool(&entry.parent_connection_id, &req.tool, arguments).await
    }

    /// The roster for the companion's schema. A bad token gets an error
    /// payload rather than a dropped connection: the companion must always get
    /// an answer from a listener that understands the message.
    async fn process_list_assistants(&self, req: BrokerListAssistantsRequest) -> serde_json::Value {
        if self.tokens.lookup(&req.token).await.is_none() {
            return serde_json::json!({ "assistants": [], "error": "invalid token" });
        }
        let roster = crate::acp::delegation::assistants::roster_for_companion(
            self.roster().await,
            req.bots,
        );
        serde_json::json!({ "assistants": roster })
    }

    async fn roster(&self) -> Vec<AssistantRosterEntry> {
        self.assistants
            .roster()
            .await
            .iter()
            .map(AssistantRosterEntry::from)
            .collect()
    }
}

/// Serialize an answer into a [`BrokerResponse`] as it is.
fn outcome_response(outcome: &impl serde::Serialize) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// The answer for a call that can't ask: go on by your own judgment.
fn declined() -> AskAnswer {
    AskAnswer::Answered {
        outcome: serde_json::json!({ "answers": [], "declined": true }),
        delivery_id: None,
    }
}

/// The response of `check_user_feedback`: the user's notes, and what other
/// agents wrote (`(delivery, text)`), told apart.
fn feedback_response(
    items: &[PendingFeedback],
    from_agents: Option<(String, String)>,
) -> std::io::Result<BrokerResponse> {
    let notes: Vec<Value> = items
        .iter()
        .map(|p| serde_json::json!({ "text": p.text, "created_at": p.created_at }))
        .collect();
    let ids: Vec<&str> = items.iter().map(|p| p.id.as_str()).collect();
    let mut outcome = serde_json::json!({
        "count": notes.len(),
        "feedback": notes,
        "_commit_ids": ids,
    });
    if let Some((delivery_id, text)) = from_agents {
        outcome["agent_messages"] =
            serde_json::json!({ "delivery_id": delivery_id, "text": text });
    }
    Ok(BrokerResponse { outcome })
}

/// Serialize a resolved [`SessionInfo`] into a [`BrokerResponse`] for the
/// `SessionInfo` arm — the companion renders it into the `get_session_info`
/// tool result.
fn session_response(info: SessionInfo) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&info).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserTabsOutcome`] into a [`BrokerResponse`] for the
/// `BrowserTabs` arm — the companion renders it into the `browser_list_tabs`
/// tool result.
fn browser_tabs_response(outcome: BrowserTabsOutcome) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserSnapshotOutcome`] into a [`BrokerResponse`] for the
/// `BrowserSnapshot` arm — the companion renders it into the `browser_snapshot`
/// tool result.
fn browser_snapshot_response(
    outcome: BrowserSnapshotOutcome,
) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserActOutcome`] into a [`BrokerResponse`] for the
/// `BrowserAct` arm — the companion renders it into the action tool's result.
fn browser_act_response(outcome: BrowserActOutcome) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserConsoleOutcome`] for the `BrowserConsole` arm.
fn browser_console_response(outcome: BrowserConsoleOutcome) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserEvalOutcome`] for the `BrowserEval` arm. No size guard
/// like the capture's: what a snippet can send back is already bounded twice,
/// in the page's renderer and again in `EvalOutcome::from_answer`.
fn browser_eval_response(outcome: BrowserEvalOutcome) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserTabOutcome`] for the `BrowserTabOp` arm. Nothing to
/// guard for size: the answer is a tab summary at most.
fn browser_tab_op_response(outcome: BrowserTabOutcome) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`BrowserCaptureOutcome`] for the `BrowserCapture` arm. The
/// image rides inside as base64. The capture pipeline keeps it far under the
/// frame cap, but this is the last place before the frame is written, so it
/// is measured here too: a capture the companion would refuse to read is
/// answered with a refusal it can, rather than with a broken round trip.
fn browser_capture_response(outcome: BrowserCaptureOutcome) -> std::io::Result<BrokerResponse> {
    let encode = |outcome: &BrowserCaptureOutcome| {
        serde_json::to_vec(outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })
    };
    let mut bytes = encode(&outcome)?;
    if bytes.len() > CAPTURE_RESPONSE_MAX_BYTES {
        let refused = BrowserCaptureOutcome::refused(
            &outcome.tab_id,
            crate::acp::browser_tools::ERROR_READ_FAILED,
            format!(
                "The screenshot came out too large to deliver ({} bytes). Ask for a smaller \
                 `maxWidth`, or `format: \"jpeg\"`.",
                bytes.len()
            ),
        );
        bytes = encode(&refused)?;
    }
    Ok(BrokerResponse {
        outcome: serde_json::from_slice(&bytes).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// What a serialized capture outcome may weigh: the frame cap less room for
/// the envelope around it.
const CAPTURE_RESPONSE_MAX_BYTES: usize = super::transport::MAX_FRAME_BYTES - 64 * 1024;

/// Serialize any computer-use outcome for its arm. Nothing but the capture
/// can come near the frame cap: a snapshot's tree is cut to `maxChars` on the
/// codeg side, and the listings and verdicts are small.
fn computer_response(outcome: &impl serde::Serialize) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`ComputerCaptureOutcome`], measured against the frame cap for
/// the same reason as the browser's: a capture the companion could not read
/// is answered with a refusal it can.
fn computer_capture_response(outcome: ComputerCaptureOutcome) -> std::io::Result<BrokerResponse> {
    let encode = |outcome: &ComputerCaptureOutcome| {
        serde_json::to_vec(outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })
    };
    let mut bytes = encode(&outcome)?;
    if bytes.len() > CAPTURE_RESPONSE_MAX_BYTES {
        let refused = ComputerCaptureOutcome::refused(
            &outcome.target_id,
            crate::acp::computer_tools::ERROR_READ_FAILED,
            format!(
                "The screenshot came out too large to deliver ({} bytes). Ask for a smaller \
                 `maxDimension`.",
                bytes.len()
            ),
        );
        bytes = encode(&refused)?;
    }
    Ok(BrokerResponse {
        outcome: serde_json::from_slice(&bytes).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize a [`TaskReportAck`] into a [`BrokerResponse`] for the
/// `TaskProgress` / `TaskComplete` arms — the companion renders it into the
/// tool result.
fn task_ack_response(ack: TaskReportAck) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&ack).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Serialize an [`AuthoringOutcome`] into a [`BrokerResponse`] for the
/// `CreateAutomation` / `CreateWorkTask` arms — the companion renders it into
/// the tool result.
fn authoring_response(outcome: AuthoringOutcome) -> std::io::Result<BrokerResponse> {
    Ok(BrokerResponse {
        outcome: serde_json::to_value(&outcome).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("encode: {e}"))
        })?,
    })
}

/// Whether `path` fits in `sockaddr_un::sun_path`.
///
/// STRICTLY less than the cap: the array has to hold the terminating NUL too,
/// so its last byte is never available to the path. Same rule, and the same
/// constant, as [`crate::acp::scratch_dir`] applies to the temp directory it
/// hands a child — this is codeg's own end of the identical budget.
#[cfg(unix)]
fn fits_sun_path(path: &Path) -> bool {
    path.as_os_str().len() < SUN_PATH_CAP
}

/// Short fallback directory for the broker socket, used when the ambient temp
/// directory is too long to hold one.
///
/// `/tmp` because it is the shortest directory POSIX guarantees exists, and
/// euid-scoped for the reason [`crate::acp::scratch_dir`] gives for its own
/// twin: `/tmp` is shared with every other account on the machine, so an
/// unscoped name would be owned by whichever user ran codeg first and
/// uncreatable by all the rest. [`DelegationListener::bind`] creates it `0700`,
/// keeping the socket as private as it was in the per-user `$TMPDIR` this
/// stands in for.
///
/// Deliberately NOT the scratch root. That directory is swept — entries are
/// enumerated and deleted by pid — and a long-lived socket has no business
/// sharing a namespace whose invariant is "everything here is disposable".
///
/// The cost of staying out of it: nothing reclaims this directory either, so a
/// process that dies without unlinking leaves one dead `.sock` inode behind
/// until the OS temp reaper gets to it. That is not a regression — the primary
/// `$TMPDIR/codeg-delegation-<pid>.sock` has always had exactly the same
/// property, and a stale entry is inert (pid-scoped, never consulted, replaced
/// by `rename` if the pid is ever recycled). Worth knowing before anyone adds a
/// sweep: it would need to cover BOTH locations or it would just move the leak.
#[cfg(unix)]
fn short_socket_dir() -> PathBuf {
    PathBuf::from(format!(
        "/tmp/codeg-{}",
        // Always succeeds; `geteuid` has no failure mode.
        unsafe { libc::geteuid() }
    ))
}

/// Default socket path for the running process, scoped to PID so multiple
/// codeg instances on the same machine don't collide.
///
/// Unix: a `.sock` file inside `temp_dir`, or — when that would not fit in
/// `sun_path`, or would put the socket inside a scratch root a startup sweep
/// deletes wholesale ([`is_inside_sweep_scope`]) — inside [`short_socket_dir`].
/// Neither fallback is hypothetical housekeeping:
///
/// * The length budget: a container's or a hand-set `TMPDIR` can clear the
///   `sun_path` cap outright, and a codeg session's own `TMPDIR` used to come
///   close — ~72 bytes under `/var/folders/…/T/` until #754 moved it to the
///   short scratch root, so a codeg started inside one sat a few bytes under
///   the macOS cap. Without the fallback that produced a socket nobody could
///   dial and no error anywhere — see [`DelegationListener::bind`].
/// * The sweep scope: an app launched from inside a codeg-managed session
///   inherits that session's scratch `TMPDIR`, whose directory is named like a
///   `<pid>-<8 hex>` launch dir and is deleted wholesale — by the codeg that
///   owns it when that launch ends, or by any codeg's startup sweep once the
///   pid in the name is dead. The socket FILE never matches that pattern —
///   the danger is its PARENT being deleted with it, after which the listener
///   keeps serving an unlinked vnode and every tool call fails
///   `ENOENT` (2026-10-15, twice in a row on this machine).
///
/// Windows: a named pipe address `\\.\pipe\codeg-delegation-<pid>`. Windows
/// named pipes live in their own kernel namespace and ignore `temp_dir`; the
/// argument is kept for signature parity across platforms.
#[cfg(unix)]
pub fn default_socket_path(temp_dir: &Path) -> PathBuf {
    let name = format!("codeg-delegation-{}.sock", std::process::id());
    let preferred = temp_dir.join(&name);
    // The guard gets the full `preferred` path rather than `temp_dir`: that is
    // strictly stronger — it also refuses the corner where `temp_dir` IS a
    // sweep root, whose socket inside would be just as deletable.
    let in_sweep_scope = is_inside_sweep_scope(&preferred);
    if fits_sun_path(&preferred) && !in_sweep_scope {
        return preferred;
    }
    // No third candidate, because there is no third case to handle: this is
    // `/tmp/codeg-` + at most 10 digits of euid + `/codeg-delegation-` + at
    // most 10 digits of pid + `.sock` — 54 bytes at its absolute widest, or
    // half the smallest `sun_path` any of these platforms has. It is also
    // outside every sweep root by construction, which is the other half of
    // what the guard above has to be able to promise about its result.
    let short = short_socket_dir().join(&name);
    if !fits_sun_path(&preferred) {
        tracing::info!(target: "codeg_lib::acp::delegation::listener", 
            "[delegation] {} is {} bytes, past the {}-byte AF_UNIX limit; \
             binding {} instead",
            preferred.display(),
            preferred.as_os_str().len(),
            SUN_PATH_CAP - 1,
            short.display(),
        );
    }
    if in_sweep_scope {
        tracing::warn!(target: "codeg_lib::acp::delegation::listener", 
            "[delegation] TMPDIR {} sits inside codeg's per-launch scratch \
             namespace (`<pid>-<8 hex>` directories codeg deletes wholesale when \
             their launch ends or their owner dies), so the broker socket is bound \
             at {} instead — bound there it would silently disappear with that \
             directory. This usually happens when the app is launched from inside \
             a codeg-managed session environment and inherits its scratch TMPDIR; \
             if that was not intentional, restart it from a clean environment.",
            temp_dir.display(),
            short.display(),
        );
    }
    short
}

#[cfg(windows)]
pub fn default_socket_path(_temp_dir: &Path) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\codeg-delegation-{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::acp::scratch_dir::short_root;
    use crate::acp::collab::testing;
    use crate::acp::browser_tools::{NoBrowserTabs, ERROR_GRANT_REQUIRED};
    use crate::acp::computer_tools::NoComputerDesktop;
    use crate::acp::question::{QuestionOption, QuestionSpec, RegisteredQuestion};
    use crate::db::entities::collab_message::MessageState;
    use crate::db::service::{collab_service, pending_question_service};
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::db::AppDatabase;
    use crate::models::AgentType;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::duplex;

    struct StaticParentLookup(Option<i32>);
    #[async_trait]
    impl ParentSessionLookup for StaticParentLookup {
        async fn current_conversation_id(&self, _parent_connection_id: &str) -> Option<i32> {
            self.0
        }
    }

    /// Which conversation each connection is in.
    struct Conversations(Vec<(&'static str, i32)>);
    #[async_trait]
    impl ParentSessionLookup for Conversations {
        async fn current_conversation_id(&self, connection_id: &str) -> Option<i32> {
            let found = self.0.iter().find(|(id, _)| *id == connection_id);
            found.map(|(_, conversation_id)| *conversation_id)
        }
    }

    /// In-memory feedback stub. `read_pending_feedback` returns the seeded notes
    /// WITHOUT draining (read-only, matching production), recording the conn id;
    /// `commit_feedback_delivered` records the (conn_id, ids) it was committed
    /// with so tests can assert delivery happens only after a successful write.
    /// Default is empty.
    #[derive(Default)]
    struct StubFeedback {
        items: tokio::sync::Mutex<Vec<PendingFeedback>>,
        read_conn: tokio::sync::Mutex<Option<String>>,
        committed: tokio::sync::Mutex<Vec<(String, Vec<String>)>>,
    }
    #[async_trait]
    impl SessionFeedbackAccess for StubFeedback {
        async fn read_pending_feedback(
            &self,
            parent_connection_id: &str,
        ) -> Vec<PendingFeedback> {
            *self.read_conn.lock().await = Some(parent_connection_id.to_string());
            self.items.lock().await.clone()
        }
        async fn commit_feedback_delivered(&self, parent_connection_id: &str, ids: Vec<String>) {
            self.committed
                .lock()
                .await
                .push((parent_connection_id.to_string(), ids));
        }
    }

    /// A user who answers every question at once with `answer`, or never.
    #[derive(Default)]
    struct StubQuestion {
        answer: Option<AskAnswer>,
        /// Every (connection, questions, input, limit) it was asked with.
        #[allow(clippy::type_complexity)]
        asked: tokio::sync::Mutex<
            Vec<(String, Vec<QuestionSpec>, Option<String>, Option<Duration>)>,
        >,
        /// How often the caller went before there was an answer.
        given_up: std::sync::atomic::AtomicUsize,
    }
    #[async_trait]
    impl SessionQuestionAccess for StubQuestion {
        async fn register_question(
            &self,
            _: &str,
            _: Vec<QuestionSpec>,
        ) -> Option<RegisteredQuestion> {
            None
        }
        async fn ask(
            &self,
            parent_connection_id: &str,
            questions: Vec<QuestionSpec>,
            for_input: Option<String>,
            within: Option<Duration>,
            gone: CancellationToken,
        ) -> AskAnswer {
            let asked = (parent_connection_id.to_owned(), questions, for_input, within);
            self.asked.lock().await.push(asked);
            if let Some(answer) = &self.answer {
                return answer.clone();
            }
            gone.cancelled().await;
            self.given_up
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            AskAnswer::Waiting
        }
        async fn cancel_question(&self, _: &str, _: &str) {}
        async fn cancel_questions_by_parent(&self, _: &str) {}
    }

    /// In-memory session-info stub. Records every `(session_id, max_messages,
    /// before)` it was asked to resolve and returns a seeded outcome — `found`
    /// sessions echo their id, unknown ids return `not_found`. Default knows
    /// about no sessions.
    #[derive(Default)]
    struct StubSessionInfo {
        known: std::collections::HashSet<i32>,
        calls: tokio::sync::Mutex<Vec<(i32, u32, Option<u32>)>>,
    }
    #[async_trait]
    impl SessionInfoAccess for StubSessionInfo {
        async fn resolve(
            &self,
            session_id: i32,
            max_messages: u32,
            before: Option<u32>,
        ) -> SessionInfo {
            self.calls
                .lock()
                .await
                .push((session_id, max_messages, before));
            if self.known.contains(&session_id) {
                SessionInfo {
                    found: true,
                    session_id,
                    title: Some(format!("session {session_id}")),
                    ..Default::default()
                }
            } else {
                SessionInfo::not_found(session_id)
            }
        }
    }

    /// A browser with one shared tab and one that nobody shared, recording
    /// every call so a test can prove the token gate never reached it.
    #[derive(Default)]
    struct StubBrowser {
        calls: tokio::sync::Mutex<Vec<String>>,
    }
    #[async_trait]
    impl BrowserToolAccess for StubBrowser {
        async fn list_tabs(&self) -> BrowserTabsOutcome {
            self.calls.lock().await.push("list".into());
            BrowserTabsOutcome {
                tabs: vec![codeg_protocol::browser::agent::AgentTabSummary {
                    tab_id: "t1".into(),
                    origin: Some("https://example.com".into()),
                    level: codeg_protocol::browser::agent::GrantLevel::Read,
                    title: Some("Example".into()),
                }],
                note: None,
            }
        }
        async fn snapshot(
            &self,
            tab_id: &str,
            max_chars: Option<usize>,
        ) -> BrowserSnapshotOutcome {
            self.calls
                .lock()
                .await
                .push(format!("snapshot {tab_id} {max_chars:?}"));
            BrowserSnapshotOutcome::grant_required(tab_id)
        }
        async fn eval(
            &self,
            tab_id: &str,
            request: codeg_protocol::browser::eval::EvalRequest,
            max_wait: Option<Duration>,
        ) -> BrowserEvalOutcome {
            self.calls
                .lock()
                .await
                .push(format!("eval {tab_id} {} {max_wait:?}", request.code));
            BrowserEvalOutcome::grant_required(tab_id)
        }
        async fn console(
            &self,
            tab_id: &str,
            query: codeg_protocol::browser::console::ConsoleQuery,
        ) -> BrowserConsoleOutcome {
            self.calls.lock().await.push(format!(
                "console {tab_id} since={} min={:?} limit={:?}",
                query.since, query.min_level, query.limit
            ));
            BrowserConsoleOutcome::grant_required(tab_id)
        }
        async fn capture(
            &self,
            tab_id: &str,
            request: codeg_protocol::browser::capture::CaptureRequest,
        ) -> BrowserCaptureOutcome {
            self.calls.lock().await.push(format!(
                "capture {tab_id} {:?} {:?} {:?}",
                request.clip_target(),
                request.max_width,
                request.format
            ));
            BrowserCaptureOutcome::grant_required(tab_id)
        }
        async fn act(
            &self,
            tab_id: &str,
            request: codeg_protocol::browser::agent::ActionRequest,
        ) -> BrowserActOutcome {
            self.calls.lock().await.push(format!(
                "act {tab_id} {} {:?}",
                request.generation,
                serde_json::to_value(&request.action).unwrap()
            ));
            BrowserActOutcome::control_required(tab_id)
        }
        async fn tab_op(
            &self,
            op: crate::acp::browser_tools::BrowserTabOp,
        ) -> BrowserTabOutcome {
            self.calls
                .lock()
                .await
                .push(format!("tab_op {}", serde_json::to_value(&op).unwrap()));
            match op.tab_id() {
                Some(tab_id) => BrowserTabOutcome::control_required(tab_id),
                None => BrowserTabOutcome::tab(
                    codeg_protocol::browser::agent::AgentTabSummary {
                        tab_id: "t9".into(),
                        origin: Some("http://localhost:3000".into()),
                        level: codeg_protocol::browser::agent::GrantLevel::Control,
                        title: Some("dev".into()),
                    },
                    None,
                ),
            }
        }
    }

    /// No-engine stub: every report is rejected, mirroring a process without a
    /// running task engine.
    struct StubTaskTools;
    #[async_trait]
    impl WorkTaskToolAccess for StubTaskTools {
        async fn report_progress(&self, _parent: &str, _message: &str) -> TaskReportAck {
            TaskReportAck::rejected("no task engine in this process")
        }
        async fn complete(
            &self,
            _parent: &str,
            _verdict: &str,
            _summary: Option<&str>,
            _thread_replies: &[crate::acp::delegation::transport::ThreadReply],
        ) -> TaskReportAck {
            TaskReportAck::rejected("no task engine in this process")
        }
    }

    use crate::acp::chat_authoring::{NewAutomationSpec, NewWorkTaskSpec};

    /// Records what the listener handed down and returns a canned outcome, so
    /// authoring tests can assert the token → context resolution without a DB.
    #[derive(Default)]
    struct StubAuthoring {
        automations: tokio::sync::Mutex<Vec<(AuthoringContext, NewAutomationSpec)>>,
        work_tasks: tokio::sync::Mutex<Vec<(AuthoringContext, NewWorkTaskSpec)>>,
    }
    #[async_trait]
    impl ChatAuthoringAccess for StubAuthoring {
        async fn create_automation(
            &self,
            ctx: AuthoringContext,
            spec: NewAutomationSpec,
        ) -> AuthoringOutcome {
            self.automations.lock().await.push((ctx, spec));
            AuthoringOutcome {
                created: true,
                kind: "automation".into(),
                id: Some(7),
                ..Default::default()
            }
        }
        async fn create_work_task(
            &self,
            ctx: AuthoringContext,
            spec: NewWorkTaskSpec,
        ) -> AuthoringOutcome {
            self.work_tasks.lock().await.push((ctx, spec));
            AuthoringOutcome {
                created: true,
                kind: "work_task".into(),
                id: Some(9),
                ..Default::default()
            }
        }
    }

    /// What a listener is made of: an engine that starts and reaches nobody,
    /// and stand-ins for the rest. A test puts in what it is about.
    struct Parts {
        collab: Collab,
        assistants: Arc<dyn AssistantLookup>,
        tokens: Arc<TokenRegistry>,
        parent_lookup: Arc<dyn ParentSessionLookup>,
        feedback: Arc<dyn SessionFeedbackAccess>,
        questions: Arc<dyn SessionQuestionAccess>,
        session_info: Arc<dyn SessionInfoAccess>,
        authoring: Arc<dyn ChatAuthoringAccess>,
        browser: Arc<dyn BrowserToolAccess>,
        computer: Arc<dyn ComputerToolAccess>,
        results: Arc<dyn ResultToolAccess>,
    }

    impl Parts {
        async fn new(tokens: Arc<TokenRegistry>) -> Self {
            Self::over(&fresh_in_memory_db().await, tokens)
        }

        fn over(db: &AppDatabase, tokens: Arc<TokenRegistry>) -> Self {
            Self {
                collab: testing::idle(&db.conn),
                assistants: Arc::new(StubAssistants(Vec::new())),
                tokens,
                parent_lookup: Arc::new(StaticParentLookup(Some(1))),
                feedback: Arc::new(StubFeedback::default()),
                questions: Arc::new(StubQuestion::default()),
                session_info: Arc::new(StubSessionInfo::default()),
                authoring: Arc::new(StubAuthoring::default()),
                browser: Arc::new(NoBrowserTabs),
                computer: Arc::new(NoComputerDesktop),
                results: Arc::new(crate::acp::result_tool::NoResultTool),
            }
        }

        fn listener(self) -> Arc<DelegationListener> {
            DelegationListener::new(
                self.collab,
                self.assistants,
                self.tokens,
                self.parent_lookup,
                self.feedback,
                self.questions,
                self.session_info,
                Arc::new(StubTaskTools),
                self.authoring,
                self.browser,
                self.computer,
                self.results,
            )
        }
    }

    async fn make_feedback_listener(
        tokens: Arc<TokenRegistry>,
        feedback: Arc<StubFeedback>,
    ) -> Arc<DelegationListener> {
        let mut parts = Parts::new(tokens).await;
        parts.feedback = feedback;
        parts.listener()
    }

    async fn make_question_listener(
        tokens: Arc<TokenRegistry>,
        questions: Arc<StubQuestion>,
    ) -> Arc<DelegationListener> {
        let mut parts = Parts::new(tokens).await;
        parts.questions = questions;
        parts.listener()
    }

    async fn make_session_listener(
        tokens: Arc<TokenRegistry>,
        session_info: Arc<StubSessionInfo>,
    ) -> Arc<DelegationListener> {
        let mut parts = Parts::new(tokens).await;
        parts.session_info = session_info;
        parts.listener()
    }

    async fn make_authoring_listener(
        tokens: Arc<TokenRegistry>,
        authoring: Arc<StubAuthoring>,
        parent_conversation: Option<i32>,
    ) -> Arc<DelegationListener> {
        let mut parts = Parts::new(tokens).await;
        parts.authoring = authoring;
        parts.parent_lookup = Arc::new(StaticParentLookup(parent_conversation));
        parts.listener()
    }

    async fn make_browser_listener(
        tokens: Arc<TokenRegistry>,
        browser: Arc<dyn BrowserToolAccess>,
    ) -> Arc<DelegationListener> {
        let mut parts = Parts::new(tokens).await;
        parts.browser = browser;
        parts.listener()
    }

    /// `token` as a companion of the connection `connection_id` holds it.
    async fn give(
        tokens: &TokenRegistry,
        token: &str,
        connection_id: &str,
        max_wait: Option<Duration>,
    ) {
        let entry = TokenEntry {
            parent_connection_id: connection_id.into(),
            working_dir: PathBuf::from("/tmp"),
            agent_hosts_tools: false,
            given: GivenTools {
                agents: true,
                delegation: true,
                ask: true,
            },
            max_wait,
        };
        tokens.register(token.into(), entry).await;
    }

    async fn serve(listener: Arc<DelegationListener>, msg: BrokerMessage) -> Value {
        let (mut client, mut server) = duplex(16 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();
        resp.outcome
    }

    // --- the tools agents have for one another -----------------------------

    fn agent_tool(token: &str, tool: &str, arguments: Value) -> BrokerMessage {
        BrokerMessage::AgentTool(BrokerAgentToolRequest {
            token: token.into(),
            tool: tool.into(),
            arguments,
        })
    }

    /// The words of an answer that is no error.
    fn said(answer: Value) -> String {
        assert_eq!(answer["is_error"], false, "{answer}");
        answer["text"].as_str().unwrap().to_owned()
    }

    /// A conversation on `parent-conn`, token `tok`, and an agent `ui` it
    /// started on `ui-conn`, token `ui`.
    async fn a_parent_and_its_agent(db: &AppDatabase) -> (Parts, i32, i32) {
        let folder = seed_folder(db, "/work/listener").await;
        let parent = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let ui = testing::start_under(&db.conn, parent, "ui").await;
        let tokens = Arc::new(TokenRegistry::default());
        give(&tokens, "tok", "parent-conn", None).await;
        give(&tokens, "ui", "ui-conn", None).await;
        let mut parts = Parts::over(db, tokens);
        let at = vec![("parent-conn", parent), ("ui-conn", ui)];
        parts.parent_lookup = Arc::new(Conversations(at));
        (parts, parent, ui)
    }

    fn turned_on(collab: &Collab) {
        let mut config = collab.config();
        config.enabled = true;
        collab.set_config(config);
    }

    /// Each of the four reaches the engine as the conversation of the caller's
    /// token, and what it says, right or wrong, comes back word for word.
    #[tokio::test]
    async fn the_agent_tools_are_called_as_the_conversation_of_the_token() {
        let db = fresh_in_memory_db().await;
        let (parts, parent, ui) = a_parent_and_its_agent(&db).await;
        turned_on(&parts.collab);
        let listener = parts.listener();

        let seen = said(serve(listener.clone(), agent_tool("tok", "list_agents", json!({}))).await);
        assert!(seen.starts_with(&format!("You are session {parent}, in ")), "{seen}");
        assert!(seen.contains(&format!("Agents you started:\n  {ui} · ui · codex · ")), "{seen}");
        let seen = said(serve(listener.clone(), agent_tool("ui", "list_agents", Value::Null)).await);
        assert!(seen.starts_with(&format!("You are session {ui}, in ")), "{seen}");
        assert!(seen.contains(&format!("Started you:\n  {parent} · ")), "{seen}");

        // What is refused is an error, in words.
        let brief = json!({ "title": "docs", "agent_type": "codex", "task": "write" });
        for (tool, arguments, why) in [
            ("start_agent", brief, "Codeg can't start agents here."),
            ("start_agent", json!({ "title": "docs" }), "`task` is missing."),
            (
                "tell_agent",
                json!({ "session_id": 999, "message": "x" }),
                "There is no session 999. list_agents shows the ones you can message.",
            ),
            ("delegate_to_agent", json!({}), "There is no tool `delegate_to_agent`."),
        ] {
            let refused = serve(listener.clone(), agent_tool("tok", tool, arguments)).await;
            assert_eq!(refused, json!({ "text": why, "is_error": true }));
        }

        let stop = agent_tool("tok", "stop_agent", json!({ "session_id": ui }));
        assert!(said(serve(listener, stop).await).contains("It had not begun, and is gone."));
    }

    /// Nobody calls without a token, before the conversation is there, or from
    /// an agent whose own sandbox the tools would lead out of.
    #[tokio::test]
    async fn the_agent_tools_are_refused_to_who_was_not_given_them() {
        let db = fresh_in_memory_db().await;
        let (parts, _, ui) = a_parent_and_its_agent(&db).await;
        turned_on(&parts.collab);
        give(&parts.tokens, "new", "new-conn", None).await;
        let sandboxed = TokenEntry {
            parent_connection_id: "parent-conn".into(),
            working_dir: PathBuf::from("/tmp"),
            agent_hosts_tools: true,
            given: GivenTools::default(),
            max_wait: None,
        };
        parts.tokens.register("sandboxed".into(), sandboxed).await;
        let listener = parts.listener();
        for (token, why) in [
            ("nope", "This session has ended."),
            ("new", "This session has no conversation yet."),
            ("sandboxed", "This agent has no such tool."),
        ] {
            let stop = agent_tool(token, "stop_agent", json!({ "session_id": ui }));
            let refused = serve(listener.clone(), stop).await;
            assert_eq!(refused, json!({ "text": why, "is_error": true }), "{token}");
        }
        assert!(testing::works(&db.conn, ui).await, "nothing was stopped");
    }

    /// A launch has the tools it was given, whatever its companion asks for: one
    /// at the last level of its tree writes to others and lists them, no more.
    #[tokio::test]
    async fn a_launch_is_held_to_the_tools_it_was_given() {
        let db = fresh_in_memory_db().await;
        let (mut parts, _, ui) = a_parent_and_its_agent(&db).await;
        turned_on(&parts.collab);
        let questions = Arc::new(StubQuestion::default());
        parts.questions = questions.clone();
        let last = TokenEntry {
            parent_connection_id: "parent-conn".into(),
            working_dir: PathBuf::from("/tmp"),
            agent_hosts_tools: false,
            given: GivenTools {
                agents: true,
                ..Default::default()
            },
            max_wait: None,
        };
        parts.tokens.register("last".into(), last).await;
        let listener = parts.listener();

        let seen = serve(listener.clone(), agent_tool("last", "list_agents", json!({}))).await;
        assert!(said(seen).contains(&format!("  {ui} · ui · ")));
        let nobody = json!({ "session_id": 999, "message": "x" });
        let told = serve(listener.clone(), agent_tool("last", "tell_agent", nobody)).await;
        assert!(told["text"].as_str().unwrap().contains("no session 999"), "{told}");
        let brief = json!({ "title": "docs", "agent_type": "codex", "task": "write" });
        let stop = json!({ "session_id": ui });
        for (tool, arguments) in [("start_agent", brief), ("stop_agent", stop)] {
            let refused = serve(listener.clone(), agent_tool("last", tool, arguments)).await;
            let why = "This agent has no such tool.";
            assert_eq!(refused, json!({ "text": why, "is_error": true }), "{tool}");
        }
        assert!(testing::works(&db.conn, ui).await, "nothing was stopped");

        let answer = serve(listener, ask_msg("last")).await;
        assert_eq!(serde_json::from_value::<AskAnswer>(answer).unwrap(), declined());
        assert!(questions.asked.lock().await.is_empty(), "the user isn't asked");
    }

    /// A message to an agent that picks its messages up itself is laid out for
    /// it, apart from the user's notes, and counts as received when the
    /// companion says so: until then it is handed out again.
    #[tokio::test]
    async fn a_message_is_picked_up_with_check_user_feedback() {
        let db = fresh_in_memory_db().await;
        let (mut parts, parent, ui) = a_parent_and_its_agent(&db).await;
        parts.collab = testing::picks_up(&db.conn, "parent-conn");
        turned_on(&parts.collab);
        let feedback = Arc::new(StubFeedback::default());
        *feedback.items.lock().await = vec![pending("f1", "use v2")];
        parts.feedback = feedback.clone();
        let listener = parts.listener();

        let tell = json!({ "session_id": parent, "message": "The API is up." });
        let telling = tokio::spawn(serve(listener.clone(), agent_tool("ui", "tell_agent", tell)));
        let check = || {
            BrokerMessage::Feedback(BrokerFeedbackRequest {
                token: "tok".into(),
            })
        };
        let checked = loop {
            let checked = serve(listener.clone(), check()).await;
            if checked.get("agent_messages").is_some() {
                break checked;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(checked["count"], 1, "the user's notes alone are counted");
        assert_eq!(checked["feedback"][0]["text"], "use v2");
        let text = checked["agent_messages"]["text"].as_str().unwrap();
        let from = format!("<codeg-message session_id=\"{ui}\" title=\"ui\">");
        assert!(text.starts_with(&from), "{text}");
        assert!(text.contains("The API is up."), "{text}");
        let again = serve(listener.clone(), check()).await;
        assert!(again.get("agent_messages").is_none(), "one call has it in hand");
        // It is nobody else's.
        let other = BrokerFeedbackRequest { token: "ui".into() };
        let other = serve(listener.clone(), BrokerMessage::Feedback(other)).await;
        assert!(other.get("agent_messages").is_none());

        let delivery_id = checked["agent_messages"]["delivery_id"].as_str().unwrap();
        let commit = |token: &str| {
            BrokerMessage::CommitFeedback(BrokerCommitFeedbackRequest {
                token: token.into(),
                ids: vec!["f1".into()],
                delivery_id: Some(delivery_id.into()),
            })
        };
        assert!(serve(listener.clone(), commit("nope")).await.is_null());
        assert!(feedback.committed.lock().await.is_empty(), "a stranger confirms nothing");
        assert!(!telling.is_finished(), "nor that it arrived");
        assert!(serve(listener.clone(), commit("tok")).await.is_null());
        let told = said(telling.await.unwrap());
        assert!(told.contains("\"message\":\"Delivered. "), "{told}");
        assert_eq!(feedback.committed.lock().await.len(), 1);
        let after = serve(listener, check()).await;
        assert!(after.get("agent_messages").is_none());
    }

    #[tokio::test]
    async fn token_registry_revoke_and_revoke_by_parent() {
        let registry = TokenRegistry::default();
        registry
            .register(
                "t1".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "p1".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        registry
            .register(
                "t2".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "p1".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        registry
            .register(
                "t3".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "p2".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;

        registry.revoke("t1").await;
        assert!(registry.lookup("t1").await.is_none());
        assert!(registry.lookup("t2").await.is_some());

        registry.revoke_by_parent("p1").await;
        assert!(registry.lookup("t2").await.is_none());
        assert!(registry.lookup("t3").await.is_some());
    }

    // --- check_user_feedback over the listener -----------------------------

    use crate::acp::feedback::PendingFeedback;

    fn pending(id: &str, text: &str) -> PendingFeedback {
        PendingFeedback {
            id: id.into(),
            text: text.into(),
            created_at: chrono::Utc::now(),
        }
    }

    /// The manager chunks each response via `bounded_feedback_batch`. The
    /// serialized `feedback_response` of any such chunk must stay under the
    /// transport cap (`MAX_FRAME_BYTES` = 16 MiB) so the companion's `read_frame`
    /// never rejects it after the listener committed delivery — for BOTH
    /// worst-case-escaping notes AND a flood of tiny notes (whose per-note JSON
    /// overhead, not text length, is what a naive text-only bound would miss).
    #[test]
    fn bounded_feedback_response_always_fits_a_transport_frame() {
        use crate::acp::delegation::transport::MAX_FRAME_BYTES;
        use crate::acp::feedback::{bounded_feedback_batch, MAX_FEEDBACK_RESPONSE_BYTES};

        // Worst-case escaping: many MAX_FEEDBACK_CHARS-sized control-char notes.
        let worst = "\u{0001}".repeat(4096);
        let big: Vec<PendingFeedback> = (0..5_000)
            .map(|i| pending(&format!("b{i}"), &worst))
            .collect();
        // A flood of tiny notes: little text, lots of per-note JSON overhead.
        let tiny: Vec<PendingFeedback> = (0..200_000)
            .map(|i| pending(&format!("t{i}"), "x"))
            .collect();

        for (label, set) in [("worst-case", big), ("tiny-flood", tiny)] {
            let total = set.len();
            let batch = bounded_feedback_batch(set, MAX_FEEDBACK_RESPONSE_BYTES);
            assert!(batch.len() < total, "{label}: batch must be chunked");
            let encoded = serde_json::to_vec(&feedback_response(&batch, None).unwrap()).unwrap();
            assert!(
                encoded.len() < MAX_FRAME_BYTES,
                "{label}: bounded response must fit a transport frame: {} >= {}",
                encoded.len(),
                MAX_FRAME_BYTES
            );
        }
    }

    /// A valid `check_user_feedback` returns the parent's notes in a
    /// `{ count, feedback: [..] }` envelope (lean text, no ids) scoped to the
    /// token's parent connection, and — crucially — commits them delivered ONLY
    /// after the response is written, with the exact note ids.
    #[tokio::test]
    async fn feedback_returns_notes_then_commits_after_write() {
        let feedback = Arc::new(StubFeedback::default());
        *feedback.items.lock().await = vec![
            pending("f1", "use the existing UserService"),
            pending("f2", "skip the migration"),
        ];
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        let listener = make_feedback_listener(tokens, feedback.clone()).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::Feedback(BrokerFeedbackRequest {
            token: "tok".into(),
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["count"], 2);
        let notes = resp.outcome["feedback"].as_array().unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0]["text"], "use the existing UserService");
        // The lean note shape carries no internal id...
        assert!(notes[0].get("id").is_none());
        // ...but the envelope carries `_commit_ids` for the companion to echo
        // back in a CommitFeedback after it delivers the result.
        let commit_ids = resp.outcome["_commit_ids"].as_array().unwrap();
        assert_eq!(commit_ids, &vec!["f1", "f2"]);
        // Read was scoped to the token's parent connection id.
        assert_eq!(feedback.read_conn.lock().await.as_deref(), Some("parent-conn"));
        // The Feedback arm is READ-ONLY — it does NOT commit (delivery is
        // committed later, by the companion's CommitFeedback).
        assert!(feedback.committed.lock().await.is_empty());
    }

    /// A valid `get_session_info` resolves the session by id and returns its
    /// metadata; the resolver is called with the requested id and messages.
    #[tokio::test]
    async fn session_info_valid_token_resolves_by_id() {
        let session_info = Arc::new(StubSessionInfo {
            known: std::collections::HashSet::from([42]),
            ..Default::default()
        });
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        let listener = make_session_listener(tokens, session_info.clone()).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::SessionInfo(BrokerSessionRequest {
            token: "tok".into(),
            session_id: 42,
            max_messages: Some(15),
            before: Some(31),
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["found"], true);
        assert_eq!(resp.outcome["session_id"], 42);
        assert_eq!(resp.outcome["title"], "session 42");
        // The resolver saw the id + the requested messages.
        assert_eq!(
            session_info.calls.lock().await.as_slice(),
            &[(42, 15, Some(31))]
        );
    }

    /// Accepted-policy coverage (deliberate single-tenant scope): a single valid
    /// token resolves ANY non-deleted session id — not only ids "referenced" in the
    /// prompt. Three unrelated ids all resolve through one token.
    #[tokio::test]
    async fn session_info_resolves_any_session_id_not_just_referenced() {
        let session_info = Arc::new(StubSessionInfo {
            known: std::collections::HashSet::from([7, 42, 1000]),
            ..Default::default()
        });
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        let listener = make_session_listener(tokens, session_info.clone()).await;

        for id in [7, 42, 1000] {
            let (mut client, mut server) = duplex(8 * 1024);
            let l = listener.clone();
            let server_task = tokio::spawn(async move {
                l.serve_one(&mut server).await.unwrap();
            });
            let msg = BrokerMessage::SessionInfo(BrokerSessionRequest {
                token: "tok".into(),
                session_id: id,
                max_messages: Some(0),
                before: None,
            });
            write_frame(&mut client, &msg).await.unwrap();
            let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
            server_task.await.unwrap();
            assert_eq!(resp.outcome["found"], true, "id {id} should resolve");
            assert_eq!(resp.outcome["session_id"], id);
        }
    }

    /// An invalid token yields a `found:false` outcome WITHOUT touching the
    /// resolver (no leak of whether the session exists).
    #[tokio::test]
    async fn session_info_invalid_token_is_not_found_without_resolving() {
        let session_info = Arc::new(StubSessionInfo {
            known: std::collections::HashSet::from([42]),
            ..Default::default()
        });
        // No token registered.
        let tokens = Arc::new(TokenRegistry::default());
        let listener = make_session_listener(tokens, session_info.clone()).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::SessionInfo(BrokerSessionRequest {
            token: "bogus".into(),
            session_id: 42,
            max_messages: None,
            before: None,
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["found"], false);
        assert_eq!(resp.outcome["session_id"], 42);
        // The resolver was never consulted for an unauthenticated caller.
        assert!(session_info.calls.lock().await.is_empty());
    }

    /// A valid token resolves the caller's conversation + working dir and hands
    /// both down as the [`AuthoringContext`], so the impl can default the target
    /// project to the project this chat is in.
    #[tokio::test]
    async fn create_automation_resolves_caller_context() {
        let authoring = Arc::new(StubAuthoring::default());
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/repo/app"),
                },
            )
            .await;
        let listener = make_authoring_listener(tokens, authoring.clone(), Some(42)).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::CreateAutomation(BrokerCreateAutomationRequest {
            token: "tok".into(),
            spec: NewAutomationSpec {
                name: "Nightly audit".into(),
                prompt: "audit deps".into(),
                cron: Some("0 3 * * *".into()),
                timezone: None,
                action: Default::default(),
                agent_type: None,
                folder_path: None,
                enabled: true,
            },
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["created"], true);
        assert_eq!(resp.outcome["id"], 7);
        let calls = authoring.automations.lock().await;
        let (ctx, spec) = calls.first().expect("impl was called");
        assert_eq!(ctx.conversation_id, Some(42));
        assert_eq!(ctx.working_dir, PathBuf::from("/repo/app"));
        assert_eq!(spec.name, "Nightly audit");
    }

    /// A caller with no conversation yet still reaches the impl — the working
    /// directory alone can resolve a project — so the arm must not gate on it.
    #[tokio::test]
    async fn create_work_task_passes_through_without_a_conversation() {
        let authoring = Arc::new(StubAuthoring::default());
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/repo/app"),
                },
            )
            .await;
        let listener = make_authoring_listener(tokens, authoring.clone(), None).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::CreateWorkTask(BrokerCreateWorkTaskRequest {
            token: "tok".into(),
            spec: NewWorkTaskSpec {
                title: "Fix the flake".into(),
                prompt: "the retry test is flaky".into(),
                agent_type: None,
                folder_path: None,
                attachments: Vec::new(),
            },
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["created"], true);
        assert_eq!(resp.outcome["id"], 9);
        let calls = authoring.work_tasks.lock().await;
        let (ctx, spec) = calls.first().expect("impl was called");
        assert_eq!(ctx.conversation_id, None);
        assert!(
            ctx.host_reads_files,
            "a codeg-hosted caller may attach by value"
        );
        assert_eq!(spec.title, "Fix the flake");
    }

    /// A caller launched with `CODEG_ACP_HOST_TOOLS=agent` reaches the impl
    /// with host reads switched off, so its attachments are never read by
    /// codeg's own (unsandboxed) process.
    #[tokio::test]
    async fn create_work_task_from_a_self_sandboxed_agent_forbids_host_reads() {
        let authoring = Arc::new(StubAuthoring::default());
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/repo/app"),
                    agent_hosts_tools: true,
                    given: GivenTools::default(),
                    max_wait: None,
                },
            )
            .await;
        let listener = make_authoring_listener(tokens, authoring.clone(), None).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::CreateWorkTask(BrokerCreateWorkTaskRequest {
            token: "tok".into(),
            spec: NewWorkTaskSpec {
                title: "t".into(),
                prompt: "p".into(),
                agent_type: None,
                folder_path: None,
                attachments: vec!["/secret.png".into()],
            },
        });
        write_frame(&mut client, &msg).await.unwrap();
        let _: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        let calls = authoring.work_tasks.lock().await;
        let (ctx, _) = calls.first().expect("impl was called");
        assert!(!ctx.host_reads_files);
    }

    /// An invalid token is a soft refusal that NEVER reaches the impl — nothing
    /// gets written on behalf of an unauthenticated caller.
    #[tokio::test]
    async fn create_automation_invalid_token_never_reaches_impl() {
        let authoring = Arc::new(StubAuthoring::default());
        // No token registered.
        let tokens = Arc::new(TokenRegistry::default());
        let listener = make_authoring_listener(tokens, authoring.clone(), Some(1)).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::CreateAutomation(BrokerCreateAutomationRequest {
            token: "bogus".into(),
            spec: NewAutomationSpec {
                name: "n".into(),
                prompt: "p".into(),
                cron: None,
                timezone: None,
                action: Default::default(),
                agent_type: None,
                folder_path: None,
                enabled: true,
            },
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["created"], false);
        assert_eq!(resp.outcome["kind"], "automation");
        assert!(authoring.automations.lock().await.is_empty());
    }

    /// `CommitFeedback` marks the named ids delivered, scoped (via the token) to
    /// the parent connection — the companion sends this only after it delivers.
    #[tokio::test]
    async fn commit_feedback_marks_delivered_scoped_to_parent() {
        let feedback = Arc::new(StubFeedback::default());
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        let listener = make_feedback_listener(tokens, feedback.clone()).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::CommitFeedback(BrokerCommitFeedbackRequest {
            token: "tok".into(),
            ids: vec!["f1".into(), "f2".into()],
            delivery_id: None,
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();
        assert!(resp.outcome.is_null(), "commit ack is empty");

        let committed = feedback.committed.lock().await;
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].0, "parent-conn");
        assert_eq!(committed[0].1, vec!["f1".to_string(), "f2".to_string()]);
    }

    /// An invalid token on `CommitFeedback` is a silent no-op (no commit).
    #[tokio::test]
    async fn commit_feedback_invalid_token_is_noop() {
        let feedback = Arc::new(StubFeedback::default());
        let listener = make_feedback_listener(Arc::default(), feedback.clone()).await;
        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        write_frame(
            &mut client,
            &BrokerMessage::CommitFeedback(BrokerCommitFeedbackRequest {
                token: "bad".into(),
                ids: vec!["f1".into()],
                delivery_id: None,
            }),
        )
        .await
        .unwrap();
        let _: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();
        assert!(feedback.committed.lock().await.is_empty());
    }

    /// An invalid token returns an empty `{ count: 0 }` envelope (no leak of
    /// whether any feedback exists), never reads the store, and commits nothing.
    #[tokio::test]
    async fn feedback_invalid_token_returns_empty() {
        let feedback = Arc::new(StubFeedback::default());
        *feedback.items.lock().await = vec![pending("f1", "should never be returned")];
        let tokens = Arc::new(TokenRegistry::default());
        let listener = make_feedback_listener(tokens, feedback.clone()).await;

        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        let msg = BrokerMessage::Feedback(BrokerFeedbackRequest {
            token: "bad-token".into(),
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();

        assert_eq!(resp.outcome["count"], 0);
        assert!(resp.outcome["feedback"].as_array().unwrap().is_empty());
        // The store was never read or committed for an unknown token.
        assert!(feedback.read_conn.lock().await.is_none());
        assert!(feedback.committed.lock().await.is_empty());
    }

    // --- ask_user_question over the listener -------------------------------

    fn ask_msg(token: &str) -> BrokerMessage {
        let option = |label: &str| QuestionOption {
            label: label.into(),
            description: String::new(),
        };
        BrokerMessage::Ask(BrokerAskRequest {
            token: token.into(),
            questions: vec![QuestionSpec {
                id: "qq-1".into(),
                question: "Which approach?".into(),
                header: "Approach".into(),
                multi_select: false,
                options: vec![option("Incremental"), option("Rewrite")],
                is_secret: false,
                allow_other: true,
            }],
            for_input: Some("m12".into()),
        })
    }

    async fn ask_tokens(max_wait: Option<Duration>) -> Arc<TokenRegistry> {
        let tokens = Arc::new(TokenRegistry::default());
        give(&tokens, "tok", "parent-conn", max_wait).await;
        tokens
    }

    /// A question goes to the caller's connection with all it came with and as
    /// long as the caller may wait, and its answer comes back as it is.
    #[tokio::test]
    async fn ask_waits_as_long_as_the_caller_may_and_passes_the_answer_back() {
        let limit = Some(Duration::from_secs(55));
        for answer in [
            AskAnswer::Answered {
                outcome: json!({ "answers": [{ "selected": ["Rewrite"] }], "declined": false }),
                delivery_id: Some("cd-1".into()),
            },
            AskAnswer::Waiting,
        ] {
            let questions = Arc::new(StubQuestion {
                answer: Some(answer.clone()),
                ..Default::default()
            });
            let listener = make_question_listener(ask_tokens(limit).await, questions.clone()).await;
            let outcome = serve(listener, ask_msg("tok")).await;
            assert_eq!(serde_json::from_value::<AskAnswer>(outcome).unwrap(), answer);
            let asked = questions.asked.lock().await;
            let [(connection, specs, for_input, within)] = asked.as_slice() else {
                panic!("asked once: {asked:?}");
            };
            assert_eq!(connection, "parent-conn");
            assert_eq!(specs[0].question, "Which approach?");
            assert_eq!(for_input.as_deref(), Some("m12"));
            assert_eq!(*within, limit);
        }
    }

    /// A call the agent gave up on drops its connection: whoever asks the user
    /// hears that nobody waits, which keeps the question for later.
    #[tokio::test]
    async fn ask_says_so_when_the_caller_is_gone() {
        let questions = Arc::new(StubQuestion::default());
        let listener = make_question_listener(ask_tokens(None).await, questions.clone()).await;
        let (mut client, mut server) = duplex(8 * 1024);
        let server_task = tokio::spawn(async move { listener.serve_one(&mut server).await });
        write_frame(&mut client, &ask_msg("tok")).await.unwrap();
        while questions.asked.lock().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let given_up = || questions.given_up.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(given_up(), 0, "it waits for the user");
        drop(client);

        let result = tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .expect("serve_one must return after peer close");
        result.unwrap().unwrap();
        assert_eq!(given_up(), 1);
    }

    /// An invalid token never asks the user anything and returns a `declined`
    /// outcome (the LLM proceeds with its own judgment).
    #[tokio::test]
    async fn ask_invalid_token_declined() {
        let questions = Arc::new(StubQuestion::default());
        let listener = make_question_listener(ask_tokens(None).await, questions.clone()).await;
        let outcome = serve(listener, ask_msg("bad-token")).await;
        assert_eq!(serde_json::from_value::<AskAnswer>(outcome).unwrap(), declined());
        assert!(questions.asked.lock().await.is_empty());
    }

    /// A question of the parent's that the user answered while its call waited:
    /// its answer is on its way with the result, as (message, delivery).
    async fn an_answer_on_its_way(db: &AppDatabase, collab: &Collab, parent: i32) -> (i32, String) {
        let id = pending_question_service::new_id();
        pending_question_service::ask(&db.conn, &id, parent, "[]".into(), None)
            .await
            .expect("the question");
        let answer = collab.answered(&id, "{}".into(), "Rewrite".into()).await;
        let message = answer.expect("kept").expect("the first to answer");
        assert_eq!(message.state, MessageState::Sending);
        (message.id, message.delivery_id.expect("a delivery"))
    }

    async fn state_of(db: &AppDatabase, message: i32) -> MessageState {
        let row = collab_service::message(&db.conn, message).await;
        row.expect("read").expect("there").state
    }

    /// The companion's word settles what became of the answer: it arrived, or
    /// it waits to go out as a message.
    #[tokio::test]
    async fn an_answer_arrived_only_when_its_companion_says_so() {
        let db = fresh_in_memory_db().await;
        let (parts, parent, _) = a_parent_and_its_agent(&db).await;
        let collab = parts.collab.clone();
        let listener = parts.listener();
        for (passed_on, becomes) in [
            (true, MessageState::Delivered),
            (false, MessageState::Pending),
        ] {
            let (message, delivery_id) = an_answer_on_its_way(&db, &collab, parent).await;
            let word = |token: &str| {
                BrokerMessage::AskPassedOn(BrokerAskPassedOnRequest {
                    token: token.into(),
                    delivery_id: delivery_id.clone(),
                    passed_on,
                })
            };
            assert!(serve(listener.clone(), word("nope")).await.is_null());
            assert_eq!(state_of(&db, message).await, MessageState::Sending);
            assert!(serve(listener.clone(), word("tok")).await.is_null());
            assert_eq!(state_of(&db, message).await, becomes);
        }
    }

    /// The caller went just as the answer came: it goes out as a message at
    /// once, for no word will come of it.
    #[tokio::test]
    async fn an_answer_nobody_took_waits_to_go_out_as_a_message() {
        let db = fresh_in_memory_db().await;
        let (mut parts, parent, _) = a_parent_and_its_agent(&db).await;
        let (message, delivery_id) = an_answer_on_its_way(&db, &parts.collab, parent).await;
        parts.questions = Arc::new(StubQuestion {
            answer: Some(AskAnswer::Answered {
                outcome: json!({ "answers": [], "declined": false }),
                delivery_id: Some(delivery_id),
            }),
            ..Default::default()
        });
        let listener = parts.listener();
        let (mut client, mut server) = duplex(8 * 1024);
        write_frame(&mut client, &ask_msg("tok")).await.unwrap();
        drop(client);
        listener
            .serve_one(&mut server)
            .await
            .expect_err("the answer can't be written");
        assert_eq!(state_of(&db, message).await, MessageState::Pending);
    }

    // -- browser tools ------------------------------------------------------

    async fn browser_tokens() -> Arc<TokenRegistry> {
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "conn-1".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        tokens
    }

    async fn browser_round_trip(
        listener: Arc<DelegationListener>,
        msg: BrokerMessage,
    ) -> BrokerResponse {
        let (mut client, mut server) = duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            listener.serve_one(&mut server).await.unwrap();
        });
        write_frame(&mut client, &msg).await.unwrap();
        let resp: BrokerResponse = read_frame(&mut client).await.unwrap();
        server_task.await.unwrap();
        resp
    }

    #[tokio::test]
    async fn browser_tabs_and_snapshot_reach_the_browser_with_their_arguments() {
        let browser = Arc::new(StubBrowser::default());
        let listener = make_browser_listener(browser_tokens().await, browser.clone()).await;

        let listed = browser_round_trip(
            listener.clone(),
            BrokerMessage::BrowserTabs(BrokerBrowserTabsRequest { token: "tok".into() }),
        )
        .await;
        assert_eq!(listed.outcome["tabs"][0]["tabId"], "t1");
        assert_eq!(listed.outcome["tabs"][0]["level"], "read");

        let read = browser_round_trip(
            listener,
            BrokerMessage::BrowserSnapshot(BrokerBrowserSnapshotRequest {
                token: "tok".into(),
                tab_id: "t9".into(),
                max_chars: Some(1234),
            }),
        )
        .await;
        // A refusal travels as a value, not as a transport error: the agent
        // has something to do about it.
        assert_eq!(read.outcome["error"], ERROR_GRANT_REQUIRED);
        assert_eq!(read.outcome["tabId"], "t9");
        assert!(read.outcome["note"].as_str().unwrap().contains("t9"));

        assert_eq!(
            browser.calls.lock().await.as_slice(),
            &["list".to_string(), "snapshot t9 Some(1234)".to_string()]
        );
    }

    /// An action reaches the browser with the whole request — token checked,
    /// nothing reinterpreted on the way — and its refusal comes back as a
    /// value the companion can render.
    #[tokio::test]
    async fn an_action_reaches_the_browser_with_its_request() {
        use codeg_protocol::browser::agent::{ActionKind, ActionRequest};
        let browser = Arc::new(StubBrowser::default());
        let listener = make_browser_listener(browser_tokens().await, browser.clone()).await;

        let acted = browser_round_trip(
            listener,
            BrokerMessage::BrowserAct(BrokerBrowserActRequest {
                token: "tok".into(),
                tab_id: "t1".into(),
                request: ActionRequest {
                    generation: "g.4.2".into(),
                    target: Some("e5".into()),
                    action: ActionKind::Type {
                        text: "Ada".into(),
                        submit: true,
                    },
                },
            }),
        )
        .await;
        assert_eq!(
            acted.outcome["error"],
            crate::acp::browser_tools::ERROR_CONTROL_REQUIRED
        );
        assert_eq!(acted.outcome["tabId"], "t1");
        assert_eq!(
            browser.calls.lock().await.as_slice(),
            &[r#"act t1 g.4.2 Object {"kind": String("type"), "text": String("Ada"), "submit": Bool(true)}"#
                .to_string()]
        );
    }

    /// The console and screenshot arms carry their whole request through and
    /// bring a refusal back as a value; an invalid token is turned away before
    /// the browser hears of it, like every other browser arm.
    #[tokio::test]
    async fn console_and_capture_reach_the_browser_and_refuse_a_bad_token() {
        use codeg_protocol::browser::capture::{CaptureFormat, CaptureRequest};
        use codeg_protocol::browser::console::{ConsoleLevel, ConsoleQuery};
        let browser = Arc::new(StubBrowser::default());
        let listener = make_browser_listener(browser_tokens().await, browser.clone()).await;

        let console = browser_round_trip(
            listener.clone(),
            BrokerMessage::BrowserConsole(BrokerBrowserConsoleRequest {
                token: "tok".into(),
                tab_id: "t2".into(),
                query: ConsoleQuery {
                    since: 7,
                    min_level: Some(ConsoleLevel::Warn),
                    limit: Some(20),
                },
            }),
        )
        .await;
        assert_eq!(console.outcome["error"], ERROR_GRANT_REQUIRED);
        assert_eq!(console.outcome["tabId"], "t2");

        let capture = browser_round_trip(
            listener.clone(),
            BrokerMessage::BrowserCapture(BrokerBrowserCaptureRequest {
                token: "tok".into(),
                tab_id: "t2".into(),
                request: CaptureRequest {
                    generation: Some("g.1.1".into()),
                    target: Some("e4".into()),
                    max_width: Some(800),
                    format: CaptureFormat::Jpeg,
                },
            }),
        )
        .await;
        assert_eq!(capture.outcome["error"], ERROR_GRANT_REQUIRED);
        assert_eq!(
            browser.calls.lock().await.as_slice(),
            &[
                "console t2 since=7 min=Some(Warn) limit=Some(20)".to_string(),
                "capture t2 Some((\"g.1.1\", \"e4\")) Some(800) Jpeg".to_string(),
            ]
        );

        browser.calls.lock().await.clear();
        for message in [
            BrokerMessage::BrowserConsole(BrokerBrowserConsoleRequest {
                token: "not-a-token".into(),
                tab_id: "t1".into(),
                query: ConsoleQuery::default(),
            }),
            BrokerMessage::BrowserCapture(BrokerBrowserCaptureRequest {
                token: "not-a-token".into(),
                tab_id: "t1".into(),
                request: CaptureRequest::default(),
            }),
        ] {
            let out = browser_round_trip(listener.clone(), message).await;
            assert_eq!(out.outcome["error"], ERROR_NO_SUCH_TAB);
        }
        assert!(browser.calls.lock().await.is_empty());
    }

    /// A capture the companion could not read back — over the frame cap —
    /// is turned into a refusal it can, at the last step before the frame.
    #[test]
    fn a_capture_over_the_frame_cap_becomes_a_refusal() {
        use codeg_protocol::browser::capture::{CaptureOutcome, CaptureRegion};
        let huge = BrowserCaptureOutcome::image(
            "t1",
            CaptureOutcome {
                mime: "image/png".into(),
                data: "A".repeat(CAPTURE_RESPONSE_MAX_BYTES + 1),
                width: 1,
                height: 1,
                url: "http://x/".into(),
                region: CaptureRegion {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                clipped: false,
            },
        );
        let response = browser_capture_response(huge).unwrap();
        assert_eq!(response.outcome["error"], crate::acp::browser_tools::ERROR_READ_FAILED);
        assert_eq!(response.outcome["tabId"], "t1");
        assert!(response.outcome.get("capture").is_none());
        assert!(serde_json::to_vec(&response.outcome).unwrap().len() < 4096);

        let small = BrowserCaptureOutcome::image(
            "t1",
            CaptureOutcome {
                mime: "image/png".into(),
                data: "AAAA".into(),
                width: 1,
                height: 1,
                url: "http://x/".into(),
                region: CaptureRegion {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                clipped: false,
            },
        );
        assert_eq!(browser_capture_response(small).unwrap().outcome["capture"]["data"], "AAAA");
    }

    /// A caller who cannot prove it is a companion is told the same thing a
    /// user with no tabs open would be told, and the browser is never asked.
    /// Anything else would make the refusal codes a way to enumerate someone's
    /// open pages from outside the process.
    /// Running code waits for someone to allow it, no longer than the caller
    /// waits for the answer.
    #[tokio::test]
    async fn eval_reaches_the_browser_with_how_long_its_caller_waits() {
        let browser = Arc::new(StubBrowser::default());
        for (max_wait, call) in [
            (Some(Duration::from_secs(55)), "eval t1 return 1 Some(55s)"),
            (None, "eval t1 return 1 None"),
        ] {
            let listener = make_browser_listener(ask_tokens(max_wait).await, browser.clone()).await;
            let run = |token: &str| {
                BrokerMessage::BrowserEval(BrokerBrowserEvalRequest {
                    token: token.into(),
                    tab_id: "t1".into(),
                    request: codeg_protocol::browser::eval::EvalRequest {
                        code: "return 1".into(),
                    },
                })
            };
            let ran = serve(listener.clone(), run("tok")).await;
            assert_eq!(ran["error"], ERROR_GRANT_REQUIRED);
            let calls = std::mem::take(&mut *browser.calls.lock().await);
            assert_eq!(calls, [call]);
            let refused = serve(listener, run("nope")).await;
            assert_eq!(refused["error"], ERROR_NO_SUCH_TAB);
            assert!(browser.calls.lock().await.is_empty());
        }
    }

    #[tokio::test]
    async fn an_invalid_token_learns_nothing_about_the_tabs() {
        let browser = Arc::new(StubBrowser::default());
        let listener = make_browser_listener(browser_tokens().await, browser.clone()).await;

        let listed = browser_round_trip(
            listener.clone(),
            BrokerMessage::BrowserTabs(BrokerBrowserTabsRequest {
                token: "not-a-token".into(),
            }),
        )
        .await;
        assert_eq!(listed.outcome["tabs"].as_array().unwrap().len(), 0);
        assert!(listed.outcome.get("note").is_none());

        let read = browser_round_trip(
            listener,
            BrokerMessage::BrowserSnapshot(BrokerBrowserSnapshotRequest {
                token: "not-a-token".into(),
                tab_id: "t1".into(),
                max_chars: None,
            }),
        )
        .await;
        // `t1` really is open and really is shared — and the answer is the one
        // a nonexistent tab gets.
        assert_eq!(read.outcome["error"], ERROR_NO_SUCH_TAB);
        assert!(browser.calls.lock().await.is_empty());

        let acted = browser_round_trip(
            make_browser_listener(browser_tokens().await, browser.clone()).await,
            BrokerMessage::BrowserAct(BrokerBrowserActRequest {
                token: "not-a-token".into(),
                tab_id: "t1".into(),
                request: codeg_protocol::browser::agent::ActionRequest {
                    generation: "g".into(),
                    target: Some("e1".into()),
                    action: codeg_protocol::browser::agent::ActionKind::Hover,
                },
            }),
        )
        .await;
        assert_eq!(acted.outcome["error"], ERROR_NO_SUCH_TAB);
        assert!(browser.calls.lock().await.is_empty());
    }

    // -- socket path --------------------------------------------------------

    /// The fallback fires only when it has to. A temp directory short enough
    /// to hold a socket keeps the socket where the user's `TMPDIR` points,
    /// which is every ordinary desktop launch.
    #[cfg(unix)]
    #[test]
    fn a_short_temp_dir_is_used_directly() {
        let path = default_socket_path(Path::new("/tmp"));
        assert_eq!(path.parent(), Some(Path::new("/tmp")));
    }

    /// ...and an over-long one moves to the short directory rather than
    /// composing a path no `connect(2)` could name.
    #[cfg(unix)]
    #[test]
    fn an_over_long_temp_dir_falls_back_to_the_short_socket_dir() {
        let name = format!("codeg-delegation-{}.sock", std::process::id());
        // A macOS `/var/folders/…/T` with a per-session directory nested under
        // it, padded so the composed path lands exactly ONE byte past what
        // `sun_path` can hold. Sized from the cap rather than hard-coded, so it
        // keeps straddling the boundary if either side of it moves. NOT codeg's
        // own `codeg-acp/<pid>-<hex>` nesting: that is refused for its sweep
        // scope as well, and this has to pin the length budget alone.
        let prefix = "/var/folders/hl/";
        let suffix = "/T/agent-tmp/12345-deadbeef";
        let pad = SUN_PATH_CAP - 1 - name.len() - prefix.len() - suffix.len();
        let ambient = PathBuf::from(format!("{prefix}{}{suffix}", "z".repeat(pad)));
        assert_eq!(ambient.as_os_str().len() + 1 + name.len(), SUN_PATH_CAP);
        assert!(!fits_sun_path(&ambient.join(&name)));
        assert!(
            !is_inside_sweep_scope(&ambient.join(&name)),
            "the sweep guard must NOT be what refuses this"
        );

        let path = default_socket_path(&ambient);
        assert_eq!(path.parent(), Some(short_socket_dir().as_path()));
        assert_eq!(path.file_name(), Some(std::ffi::OsStr::new(&name)));
        assert!(
            fits_sun_path(&path),
            "the fallback must fit: {} is {} bytes",
            path.display(),
            path.as_os_str().len()
        );
    }

    /// The second refusal reason, and the one that actually bit (2026-10-15):
    /// a `temp_dir` inside codeg's own scratch namespace. Such a path is
    /// perfectly bindable on length, so only the sweep guard can be what
    /// refuses it — and it must, because a startup sweep deletes the whole
    /// `<pid>-<8 hex>` directory it sits in once the owner is dead, leaving
    /// the listener serving an unlinked vnode while every dial gets `ENOENT`.
    #[cfg(unix)]
    #[test]
    fn a_temp_dir_inside_the_sweep_scope_falls_back_to_the_short_socket_dir() {
        let ambient = short_root().join(format!("{}-deadbeef", std::process::id()));
        assert!(is_inside_sweep_scope(&ambient));
        let composed = ambient.join(format!("codeg-delegation-{}.sock", std::process::id()));
        assert!(
            fits_sun_path(&composed),
            "the length budget must NOT be what refuses this: {}",
            composed.display()
        );

        let path = default_socket_path(&ambient);
        assert_eq!(path.parent(), Some(short_socket_dir().as_path()));
        assert!(
            !is_inside_sweep_scope(&path),
            "the fallback itself must stay out of scope: {}",
            path.display()
        );
    }

    /// ...and so must a launch dir under a root that is NOT among this
    /// process's own sweep roots. Its owner deletes it when that launch ends,
    /// and any codeg whose root it is sweeps it at startup — neither needs to
    /// be this process. Linux's default `/tmp/codeg-acp` is the common shape:
    /// a `TMPDIR` under it pushes this process to the short root instead.
    #[cfg(unix)]
    #[test]
    fn a_launch_dir_under_another_codegs_root_falls_back_too() {
        let resolved_short_root = Path::new("/private").join(
            short_root()
                .strip_prefix("/")
                .expect("the short root is absolute"),
        );
        for ambient in [
            PathBuf::from("/tmp/codeg-acp/4242-deadbeef"),
            PathBuf::from("/srv/elsewhere/codeg-acp/4242-deadbeef"),
            resolved_short_root.join("4242-deadbeef"),
        ] {
            let path = default_socket_path(&ambient);
            assert_eq!(
                path.parent(),
                Some(short_socket_dir().as_path()),
                "{} must not host the socket",
                ambient.display()
            );
        }
    }

    /// ...and a launch dir reached through an alias that hides every root
    /// component — here a symlink; a relative `TMPDIR=.` taken from inside a
    /// launch dir is the same case. The directory behind it is deleted all the
    /// same.
    #[cfg(unix)]
    #[test]
    fn an_alias_into_a_launch_dir_falls_back_too() {
        let holder = tempfile::tempdir_in("/tmp").expect("tempdir");
        let leaf = holder.path().join("codeg-acp").join("4242-deadbeef");
        std::fs::create_dir_all(&leaf).expect("create leaf");
        let alias = holder.path().join("session-tmp");
        std::os::unix::fs::symlink(&leaf, &alias).expect("symlink");

        let path = default_socket_path(&alias);
        assert_eq!(path.parent(), Some(short_socket_dir().as_path()));
    }

    /// Property rather than example: for ANY temp directory, the socket this
    /// picks must sit outside every sweep root — a parent inside one can be
    /// deleted wholesale by a startup sweep while the listener is live, which
    /// is the failure the guard exists to prevent. Every operand is read
    /// through the same helpers production uses, so it holds whether or not
    /// these tests themselves run inside a codeg-managed session.
    #[cfg(unix)]
    #[test]
    fn no_chosen_socket_path_is_ever_inside_the_sweep_scope() {
        for temp_dir in [
            // The ordinary short case, an over-long macOS one, a scratch
            // directory of our own, the ambient scratch root, one under
            // another codeg's root, and TMPDIR.
            PathBuf::from("/tmp"),
            PathBuf::from(format!("/var/folders/hl/{}/T", "z".repeat(30))),
            short_root().join(format!("{}-deadbeef", std::process::id())),
            std::env::temp_dir().join("codeg-acp").join("4242-deadbeef"),
            PathBuf::from("/tmp/codeg-acp/4242-deadbeef"),
            std::env::temp_dir(),
        ] {
            let path = default_socket_path(&temp_dir);
            let parent = path
                .parent()
                .expect("a socket path always names a directory");
            assert!(
                !is_inside_sweep_scope(parent),
                "{} would put the socket inside a sweep root: {}",
                temp_dir.display(),
                path.display()
            );
        }
    }

    /// The STAGED path is measured too, not assumed shorter than the real one.
    ///
    /// `.stg-<pid>-<8 hex>` is shorter than `codeg-delegation-<pid>.sock`, which
    /// is why production never noticed, but it is longer than a short name — so
    /// a short name in a deep directory fits `sun_path` while the path `bind`
    /// actually hands the kernel does not. Refusing both together is what makes
    /// the docstring's "a length limit cannot reject one and admit the other"
    /// true, and with it the case for having no unlink-then-bind fallback.
    ///
    /// Note what this must NOT lean on: the kernel refuses the over-long staged
    /// path by itself, with the same `InvalidInput` kind. Asserting only that
    /// `bind` errs would pass with the staged check deleted (verified by
    /// mutation). The discriminating observable is that NOTHING is touched —
    /// the un-created parent directory stays un-created.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_staged_path_too_long_for_sun_path_is_refused_too() {
        let holder = tempfile::tempdir_in("/tmp").unwrap();
        // Deep enough that `a.sock` still fits and `.stg-…` cannot. Left
        // UNCREATED on purpose — see above.
        let pad = SUN_PATH_CAP - 8 - holder.path().as_os_str().len() - 1;
        let dir = holder.path().join("x".repeat(pad));
        let socket = dir.join("a.sock");
        assert!(
            fits_sun_path(&socket),
            "the real path must fit, or this tests the wrong check"
        );
        assert!(!fits_sun_path(&DelegationListener::staging_socket_path(&socket)));

        let err = DelegationListener::bind(&socket).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(
            err.to_string().contains("AF_UNIX"),
            "refused by us, not by the kernel after the fact: {err}"
        );
        assert!(
            !dir.exists(),
            "bind touched the filesystem before refusing: {} was created",
            dir.display()
        );
        assert!(!socket.exists());
    }

    /// The end-to-end claim, asserted against the KERNEL rather than against
    /// [`fits_sun_path`]'s own opinion of itself: what broke was a socket that
    /// could not be DIALED, so drive the whole path — choose, bind, connect.
    ///
    /// The ambient directory handed in here does not exist. That is deliberate:
    /// the fallback must not need it to.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_chosen_socket_path_can_actually_be_bound_and_dialed() {
        let ambient = PathBuf::from(format!(
            "/var/folders/hl/{}/T/codeg-acp/12345-deadbeef",
            "z".repeat(60)
        ));
        let path = default_socket_path(&ambient);

        let bound = DelegationListener::bind(&path).await.expect("bind");
        // No `accept` needed: a connect lands in the listener's backlog.
        let dialed = tokio::net::UnixStream::connect(&path).await;
        drop(bound);
        let _ = std::fs::remove_file(&path);

        assert!(
            dialed.is_ok(),
            "nothing could dial {} ({} bytes): {:?}",
            path.display(),
            path.as_os_str().len(),
            dialed.err()
        );
    }

    // ── computer use ───────────────────────────────────────────────────────

    #[derive(Default)]
    struct StubComputer {
        calls: tokio::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ComputerToolAccess for StubComputer {
        async fn list_apps(&self) -> ComputerAppsOutcome {
            self.calls.lock().await.push("apps".into());
            ComputerAppsOutcome::default()
        }
        async fn list_windows(&self, pid: Option<u32>) -> ComputerWindowsOutcome {
            self.calls.lock().await.push(format!("windows {pid:?}"));
            ComputerWindowsOutcome::default()
        }
        async fn capture(&self, target_id: &str, max: Option<u32>) -> ComputerCaptureOutcome {
            self.calls
                .lock()
                .await
                .push(format!("capture {target_id} {max:?}"));
            ComputerCaptureOutcome::refused(
                target_id,
                crate::acp::computer_tools::ERROR_GRANT_REQUIRED,
                crate::acp::computer_tools::grant_required_note(target_id),
            )
        }
        async fn snapshot(
            &self,
            target_id: &str,
            request: crate::acp::computer_tools::SnapshotRequest,
        ) -> ComputerSnapshotOutcome {
            self.calls
                .lock()
                .await
                .push(format!("snapshot {target_id} {:?}", request.max_chars));
            ComputerSnapshotOutcome::refused(
                target_id,
                crate::acp::computer_tools::ERROR_GRANT_REQUIRED,
                "stub",
            )
        }
        async fn verify(
            &self,
            target_id: &str,
            request: crate::computer::types::VerifyRequest,
        ) -> ComputerVerifyOutcome {
            self.calls
                .lock()
                .await
                .push(format!("verify {target_id} {}", request.expect.len()));
            ComputerVerifyOutcome::refused(
                target_id,
                crate::acp::computer_tools::ERROR_GRANT_REQUIRED,
                "stub",
            )
        }
        async fn act(
            &self,
            target_id: &str,
            request: crate::computer::types::ComputerActRequest,
            delivery: Option<crate::computer::types::ActDelivery>,
        ) -> ComputerActOutcome {
            let kind = serde_json::to_value(&request).unwrap()["kind"].clone();
            self.calls.lock().await.push(format!(
                "act {target_id} {} {delivery:?}",
                kind.as_str().unwrap_or("?")
            ));
            ComputerActOutcome::refused(
                target_id,
                crate::acp::computer_tools::ERROR_CONTROL_REQUIRED,
                "stub",
            )
        }

        async fn launch_app(
            &self,
            name: Option<String>,
            key: Option<String>,
        ) -> crate::acp::computer_tools::ComputerLaunchOutcome {
            self.calls
                .lock()
                .await
                .push(format!("launch {name:?} {key:?}"));
            crate::acp::computer_tools::ComputerLaunchOutcome::refused(
                crate::acp::computer_tools::ERROR_UNAVAILABLE,
                "stub",
            )
        }

        async fn clipboard(
            &self,
            op: crate::acp::computer_tools::ClipboardOp,
        ) -> crate::acp::computer_tools::ComputerClipboardOutcome {
            self.calls.lock().await.push(format!("clipboard {op:?}"));
            crate::acp::computer_tools::ComputerClipboardOutcome::refused(
                crate::acp::computer_tools::ERROR_UNAVAILABLE,
                "stub",
            )
        }
    }

    async fn make_computer_listener(
        tokens: Arc<TokenRegistry>,
        computer: Arc<dyn ComputerToolAccess>,
    ) -> Arc<DelegationListener> {
        let mut parts = Parts::new(tokens).await;
        parts.computer = computer;
        parts.listener()
    }

    /// With a valid token every computer message reaches the access impl with
    /// its arguments intact, and a refusal comes back as a value.
    #[tokio::test]
    async fn computer_messages_reach_the_desktop_with_their_arguments() {
        let computer = Arc::new(StubComputer::default());
        let listener = make_computer_listener(browser_tokens().await, computer.clone()).await;
        let token = || "tok".to_string();

        browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerApps(BrokerComputerAppsRequest { token: token() }),
        )
        .await;
        browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerWindows(BrokerComputerWindowsRequest {
                token: token(),
                pid: Some(42),
            }),
        )
        .await;
        let captured = browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerCapture(BrokerComputerCaptureRequest {
                token: token(),
                target_id: "w7".into(),
                max_dimension: Some(800),
            }),
        )
        .await;
        assert_eq!(captured.outcome["error"], "computer_grant_required");
        assert_eq!(captured.outcome["targetId"], "w7");
        browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerSnapshot(BrokerComputerSnapshotRequest {
                token: token(),
                target_id: "w7".into(),
                request: crate::acp::computer_tools::SnapshotRequest {
                    max_chars: Some(0),
                    ..Default::default()
                },
            }),
        )
        .await;
        browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerVerify(BrokerComputerVerifyRequest {
                token: token(),
                target_id: "w7".into(),
                request: crate::computer::types::VerifyRequest {
                    expect: vec![Default::default()],
                    ..Default::default()
                },
            }),
        )
        .await;
        let acted = browser_round_trip(
            listener,
            BrokerMessage::ComputerAct(BrokerComputerActRequest {
                token: token(),
                target_id: "w7".into(),
                request: crate::computer::types::ComputerActRequest::SetValue {
                    target: crate::computer::types::ElementTarget {
                        generation: "1.2".into(),
                        index: 4,
                    },
                    value: "x".into(),
                },
                // Passed on as asked; whether it may be is the service's call.
                delivery: Some(crate::computer::types::ActDelivery::Foreground),
            }),
        )
        .await;
        assert_eq!(acted.outcome["error"], "computer_control_required");
        assert_eq!(
            computer.calls.lock().await.as_slice(),
            &[
                "apps".to_string(),
                "windows Some(42)".to_string(),
                "capture w7 Some(800)".to_string(),
                "snapshot w7 Some(0)".to_string(),
                "verify w7 1".to_string(),
                "act w7 setValue Some(Foreground)".to_string(),
            ]
        );
    }

    /// A caller without a valid token learns nothing: the listings are empty,
    /// every window is "no such window", and the desktop is never asked.
    #[tokio::test]
    async fn an_invalid_token_learns_nothing_about_the_desktop() {
        let computer = Arc::new(StubComputer::default());
        let listener = make_computer_listener(browser_tokens().await, computer.clone()).await;

        let apps = browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerApps(BrokerComputerAppsRequest {
                token: "forged".into(),
            }),
        )
        .await;
        assert_eq!(apps.outcome["apps"], serde_json::json!([]));
        assert!(apps.outcome.get("error").is_none());

        let read = browser_round_trip(
            listener.clone(),
            BrokerMessage::ComputerCapture(BrokerComputerCaptureRequest {
                token: "forged".into(),
                target_id: "w1".into(),
                max_dimension: None,
            }),
        )
        .await;
        assert_eq!(read.outcome["error"], "computer_no_such_target");
        let act = browser_round_trip(
            listener,
            BrokerMessage::ComputerAct(BrokerComputerActRequest {
                token: "forged".into(),
                target_id: "w1".into(),
                request: crate::computer::types::ComputerActRequest::Key {
                    target: None,
                    chord: crate::computer::keys::Chord {
                        key: crate::computer::keys::Key::Return,
                        modifiers: Default::default(),
                    },
                    repeat: 1,
                },
                delivery: None,
            }),
        )
        .await;
        assert_eq!(act.outcome["error"], "computer_no_such_target");
        assert!(computer.calls.lock().await.is_empty());
    }
    // ── Assistants ──────────────────────────────────────────────────────────

    /// In-memory assistants: only those listed are usable, the way the
    /// database lookup leaves deleted / hidden ones out.
    struct StubAssistants(Vec<crate::acp::delegation::assistants::DelegatableAssistant>);

    #[async_trait]
    impl crate::acp::delegation::assistants::AssistantLookup for StubAssistants {
        async fn by_uid(
            &self,
            uid: &str,
        ) -> Option<crate::acp::delegation::assistants::DelegatableAssistant> {
            self.0.iter().find(|a| a.uid == uid).cloned()
        }
        async fn by_legacy_id(
            &self,
            legacy_id: i32,
        ) -> Option<crate::acp::delegation::assistants::DelegatableAssistant> {
            self.0.iter().find(|a| a.legacy_id == Some(legacy_id)).cloned()
        }
        async fn roster(&self) -> Vec<crate::acp::delegation::assistants::DelegatableAssistant> {
            self.0.clone()
        }
    }

    /// Assistant row `id` (uid `u-<id>`), converted from the collaboration
    /// settings' assistant `legacy_id` when given.
    fn assistant_info(
        id: i32,
        name: &str,
        legacy_id: Option<i32>,
    ) -> crate::acp::delegation::assistants::DelegatableAssistant {
        crate::acp::delegation::assistants::DelegatableAssistant {
            id,
            uid: format!("u-{id}"),
            name: name.into(),
            persona: format!("{name} description"),
            agent_type: AgentType::Codex,
            agent_instance: None,
            agent_options: crate::acp::delegation::types::AgentDelegationDefaults {
                mode_id: None,
                config_values: [("model".to_string(), "gpt-5.5".to_string())].into(),
            },
            instructions: "Cite line numbers.".into(),
            avatar: crate::models::personal_agent_bots::BotAvatar::default_for("u"),
            legacy_id,
        }
    }

    #[tokio::test]
    async fn a_ping_is_answered_without_a_token() {
        let listener = Parts::new(Arc::default()).await.listener();
        assert_eq!(serve(listener, BrokerMessage::Ping).await, json!({ "ok": true }));
    }

    #[tokio::test]
    async fn the_roster_is_served_to_a_known_companion_only() {
        let mut parts = Parts::new(ask_tokens(None).await).await;
        parts.assistants = Arc::new(StubAssistants(vec![
            assistant_info(7, "Reviewer", Some(3)),
            assistant_info(8, "Writer", None),
        ]));
        let listener = parts.listener();
        let roster = serve(
            listener.clone(),
            BrokerMessage::ListAssistants(BrokerListAssistantsRequest {
                token: "tok".into(),
                bots: true,
            }),
        )
        .await;
        assert_eq!(
            roster,
            json!({"assistants": [{
                "id": 3,
                "uid": "u-7",
                "name": "Reviewer",
                "description": "Reviewer description",
                "agent_type": "codex"
            }, {
                "id": 0,
                "uid": "u-8",
                "name": "Writer",
                "description": "Writer description",
                "agent_type": "codex"
            }]})
        );
        // A companion from before uids is sent only those it can name, by
        // the id it knows them by.
        let old = serve(
            listener.clone(),
            BrokerMessage::ListAssistants(BrokerListAssistantsRequest {
                token: "tok".into(),
                bots: false,
            }),
        )
        .await;
        assert_eq!(old["assistants"].as_array().unwrap().len(), 1);
        assert_eq!(old["assistants"][0]["id"], 3);
        // A bad token still gets an answer — never a dropped connection, which
        // a companion could mistake for a listener that predates the message.
        let refused = serve(
            listener,
            BrokerMessage::ListAssistants(BrokerListAssistantsRequest {
                token: "nope".into(),
                bots: true,
            }),
        )
        .await;
        assert_eq!(refused["assistants"], json!([]));
        assert_eq!(refused["error"], "invalid token");
    }

    /// Records what reaches the result-tool access, and answers as a run's
    /// schema would.
    struct StubResults {
        schema: Value,
        seen: std::sync::Mutex<Vec<(String, Value)>>,
    }

    #[async_trait]
    impl crate::acp::result_tool::ResultToolAccess for StubResults {
        async fn schema(&self, parent_connection_id: &str) -> Option<Value> {
            (parent_connection_id == "parent-conn").then(|| self.schema.clone())
        }

        async fn submit(
            &self,
            parent_connection_id: &str,
            result: Value,
        ) -> crate::cli_run::output_schema::SubmitOutcome {
            self.seen
                .lock()
                .unwrap()
                .push((parent_connection_id.to_string(), result.clone()));
            crate::cli_run::OutputSchema::compile(self.schema.clone())
                .unwrap()
                .submit(result)
        }
    }

    /// The schema and each result are the caller's own connection's, by its
    /// token; a token that is not one is told nothing and changes nothing.
    #[tokio::test]
    async fn result_messages_reach_the_callers_connection_by_its_token() {
        let schema = serde_json::json!({"type": "object", "required": ["verdict"]});
        let results = Arc::new(StubResults {
            schema: schema.clone(),
            seen: Default::default(),
        });
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                "tok".into(),
                TokenEntry {
                    agent_hosts_tools: false,
                    given: GivenTools::default(),
                    max_wait: None,
                    parent_connection_id: "parent-conn".into(),
                    working_dir: PathBuf::from("/tmp"),
                },
            )
            .await;
        let mut parts = Parts::new(tokens).await;
        parts.results = results.clone();
        let listener = parts.listener();
        let ask = |token: &str| {
            BrokerMessage::ResultSchema(BrokerResultSchemaRequest {
                token: token.into(),
            })
        };
        let hand_in = |token: &str, result: Value| {
            BrokerMessage::SubmitResult(BrokerSubmitResultRequest {
                token: token.into(),
                result,
            })
        };
        assert_eq!(serve(listener.clone(), ask("tok")).await["schema"], schema);
        assert!(serve(listener.clone(), ask("nope")).await["schema"].is_null());

        let refused = serve(listener.clone(), hand_in("tok", serde_json::json!({}))).await;
        assert_eq!(refused["accepted"], false);
        assert!(refused["errors"][0].as_str().unwrap().contains("verdict"));
        let accepted = serve(
            listener.clone(),
            hand_in("tok", serde_json::json!({"verdict": "pass"})),
        )
        .await;
        assert_eq!(accepted["accepted"], true);
        let stranger = serve(
            listener.clone(),
            hand_in("nope", serde_json::json!({"verdict": "pass"})),
        )
        .await;
        assert_eq!(stranger["accepted"], false);
        assert_eq!(
            results.seen.lock().unwrap().len(),
            2,
            "an unknown token reaches nothing"
        );
        assert!(results
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|(conn, _)| conn == "parent-conn"));
    }
}
