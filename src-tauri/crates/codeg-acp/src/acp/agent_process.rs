//! Spawning an external ACP agent as a child process and connecting to it
//! over stdio.
//!
//! codeg's own copy of the `AcpAgent` transport. It started life as the
//! `sacp-tokio` crate (vendored with codeg's patches) and moved in-tree when
//! codeg switched to the official `agent-client-protocol` runtime. That crate
//! ships an `AcpAgent` too — built on `async-process`; on Unix it starts the
//! child in its own process group and kills the group on drop — but it has no
//! room for the rest of what codeg depends on:
//!
//! * the whole process TREE is killed on drop (`crate::process_tree`), on
//!   every platform and including descendants that left the child's process
//!   group, so an `npx`/`node` launcher cannot leave the real agent behind;
//! * [`AcpAgent::with_current_dir`] sets the child's cwd (Hermes derives its
//!   working directory from the process cwd, not from `session/new`);
//! * an EMPTY env value means "remove the inherited variable" rather than "set
//!   it empty" (see `driver::process::LaunchSpec::env`);
//! * [`AcpAgent::on_spawn`] publishes the pid, and [`AcpAgent::on_exit`] fires
//!   only once the child is really reaped, so a host's shutdown backstop never
//!   aims a kill at a recycled pid;
//! * a UNC workspace behind a Windows batch launcher takes a `pushd` detour so
//!   `cmd.exe` does not silently swap the cwd for `C:\Windows`.
//!
//! The process side of that — the launch command, the guard that owns the
//! child and reports its exit, the stderr reader — is `crate::driver::process`,
//! shared with the native drivers, and the stdin writer is
//! `crate::driver::framing`'s. What stays here is ACP's own: the builder, the
//! `ConnectTo` impl, and the fix-up of what the agent says of its failures
//! ([`LaunchKeys`], `omit_null_error_data`).

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::schema::v1::{EnvVariable, McpServer, McpServerStdio};
use agent_client_protocol::{Client, Conductor, ConnectTo, Lines, Role};
use serde_json::Value;
use tokio::process::Child;
use tokio_util::compat::TokioAsyncReadCompatExt;

use crate::driver::framing::JsonlWriter;
use crate::driver::process::{self, ExitCallback, LaunchSpec, LineHook};
use crate::sources::mask::is_secret_var;
use crate::usage_limits::http::{without_secret, MIN_SECRET_LEN};

/// Which of the agent's stdio streams a line crossed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineDirection {
    /// Sent to the agent.
    Stdin,
    /// Received from the agent.
    Stdout,
    /// Written by the agent to stderr.
    Stderr,
}

/// Observer for every line crossing the agent's stdio, and which way it went.
type DebugCallback = Arc<dyn Fn(&str, LineDirection) + Send + Sync + 'static>;

/// An external ACP agent running as a child process, connected over stdio.
///
/// Implements [`ConnectTo`] so it can be handed straight to
/// `Client.builder().connect_with(...)`: the process is spawned when the
/// connection starts, its stdout/stdin become the JSON-RPC line streams, and
/// the connection ends with an error if the process exits early.
pub struct AcpAgent {
    server: McpServer,
    debug_callback: Option<DebugCallback>,
    current_dir: Option<PathBuf>,
    spawn_callback: Option<Arc<dyn Fn(u32) + Send + Sync + 'static>>,
    exit_callback: Option<ExitCallback>,
    /// Set for an agent an extension contributes: its spawn goes through the
    /// revocation gate (`ext_agent::spawn_agent_child`). `None` for every
    /// other agent, which spawns exactly as before.
    extension_spawn: Option<crate::acp::ext_agent::ExtensionAgentSpawn>,
}

impl std::fmt::Debug for AcpAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpAgent")
            .field("server", &self.server)
            .field(
                "debug_callback",
                &self.debug_callback.as_ref().map(|_| "..."),
            )
            .field("current_dir", &self.current_dir)
            .field(
                "spawn_callback",
                &self.spawn_callback.as_ref().map(|_| "..."),
            )
            .field("exit_callback", &self.exit_callback.as_ref().map(|_| "..."))
            .field("extension_spawn", &self.extension_spawn.is_some())
            .finish()
    }
}

impl AcpAgent {
    /// Create a new `AcpAgent` from an [`McpServer`] launch configuration.
    pub fn new(server: McpServer) -> Self {
        Self {
            server,
            debug_callback: None,
            current_dir: None,
            spawn_callback: None,
            exit_callback: None,
            extension_spawn: None,
        }
    }

    /// Mark this agent as one an extension contributes: the process is
    /// spawned inside the revocation gate, checked against and registered
    /// under the contributing activation (extensions plan §3.3).
    pub fn with_extension_spawn(
        mut self,
        spawn: crate::acp::ext_agent::ExtensionAgentSpawn,
    ) -> Self {
        self.extension_spawn = Some(spawn);
        self
    }

    /// Add a debug callback that will be invoked for each line sent/received.
    ///
    /// The callback receives the line content and the direction (stdin/stdout/stderr).
    /// This is useful for logging, debugging, or monitoring agent communication.
    ///
    pub fn with_debug<F>(mut self, callback: F) -> Self
    where
        F: Fn(&str, LineDirection) + Send + Sync + 'static,
    {
        self.debug_callback = Some(Arc::new(callback));
        self
    }

    /// Set the working directory for the spawned agent process.
    ///
    /// Without this the child inherits the parent process's cwd. Agents that
    /// derive their effective working directory from the process cwd (e.g.
    /// Hermes' local backend force-exports `TERMINAL_CWD = os.getcwd()`)
    /// rather than from the ACP `session/new` `cwd` need this to run in the
    /// right place.
    pub fn with_current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Register a callback invoked once with the OS process id (pid) of the
    /// spawned agent process, right after it launches.
    ///
    /// The child is otherwise owned entirely by
    /// [`ConnectTo::connect_to`]'s `ChildGuard` (`driver::process`), which kills the
    /// whole process tree on drop. But that drop
    /// only runs when the driving future completes — during a host-process
    /// shutdown the driver may be torn down before it can, leaking the agent
    /// (and its own child processes) as orphans. Exposing the pid lets the host
    /// record it and force a synchronous `kill_tree` on exit as a backstop.
    ///
    pub fn on_spawn<F>(mut self, callback: F) -> Self
    where
        F: Fn(u32) + Send + Sync + 'static,
    {
        self.spawn_callback = Some(Arc::new(callback));
        self
    }

    /// Register a callback invoked once when the agent process has been
    /// *reaped* — the counterpart to [`on_spawn`](Self::on_spawn), telling a
    /// host that the pid it recorded no longer names this process.
    ///
    /// It deliberately does NOT fire merely because the connection ended. When
    /// the protocol future finishes first, the `ChildGuard` kills the
    /// tree on drop, but `kill_tree` only signals (SIGTERM on Unix) and does
    /// not wait — the process can still be alive, so a host that cleared its
    /// pid record there would disarm its own shutdown backstop.
    ///
    /// The callback fires only where the pid genuinely stops being ours: after
    /// a successful `wait`, on drop of an already-reaped child, or from the
    /// detached reaper that `drop` hands a still-running child to. That last
    /// one is why the guard keeps owning the child instead of letting it fall
    /// into Tokio's orphan queue — a pid reaped out of sight would go stale
    /// while the host still believed it named this agent.
    ///
    pub fn on_exit<F>(mut self, callback: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.exit_callback = Some(Arc::new(callback));
        self
    }

    /// Spawn the process and get stdio streams.
    ///
    /// For an extension's agent the revocation gate's registration is kept
    /// until the activation is revoked (the caller reaps the `Child` out of
    /// sight); [`ConnectTo::connect_to`] uses the variant that releases it
    /// when the child is reaped instead.
    pub fn spawn_process(
        &self,
    ) -> Result<
        (
            tokio::process::ChildStdin,
            tokio::process::ChildStdout,
            tokio::process::ChildStderr,
            Child,
        ),
        agent_client_protocol::Error,
    > {
        let (child_stdin, child_stdout, child_stderr, child, extension_hold) =
            self.spawn_process_held()?;
        if let Some(hold) = extension_hold {
            hold.keep_until_revoked();
        }
        Ok((child_stdin, child_stdout, child_stderr, child))
    }

    /// [`Self::spawn_process`], plus an extension agent's registration with
    /// the revocation gate (`None` for every other agent), which whoever
    /// reaps the `Child` must hold until then.
    pub(crate) fn spawn_process_held(
        &self,
    ) -> Result<
        (
            tokio::process::ChildStdin,
            tokio::process::ChildStdout,
            tokio::process::ChildStderr,
            Child,
            Option<crate::acp::ext_agent::ExtensionProcessHold>,
        ),
        agent_client_protocol::Error,
    > {
        match &self.server {
            McpServer::Stdio(stdio) => {
                // The launch command — env convention, AppImage restore, cwd,
                // the Windows `pushd` detour — is the one the native drivers
                // use too (`driver::process::build_command`).
                let spec = LaunchSpec {
                    program: stdio.command.clone(),
                    args: stdio.args.clone(),
                    env: stdio
                        .env
                        .iter()
                        .map(|var| (var.name.clone(), var.value.clone()))
                        .collect(),
                    current_dir: self.current_dir.clone(),
                };
                let cmd = process::build_command(&spec)
                    .map_err(agent_client_protocol::Error::into_internal_error)?;

                // Extension seam (§3.3): an extension's agent is spawned inside
                // the revocation gate; any other agent, as it always was.
                let (mut child, extension_hold) =
                    crate::acp::ext_agent::spawn_agent_child(self.extension_spawn.as_ref(), cmd)
                        .map_err(agent_client_protocol::Error::into_internal_error)?;

                let child_stdin = child
                    .stdin
                    .take()
                    .ok_or_else(|| agent_client_protocol::util::internal_error("Failed to open stdin"))?;
                let child_stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| agent_client_protocol::util::internal_error("Failed to open stdout"))?;
                let child_stderr = child
                    .stderr
                    .take()
                    .ok_or_else(|| agent_client_protocol::util::internal_error("Failed to open stderr"))?;

                Ok((child_stdin, child_stdout, child_stderr, child, extension_hold))
            }
            McpServer::Http(_) => Err(agent_client_protocol::util::internal_error(
                "HTTP transport not yet supported by AcpAgent",
            )),
            McpServer::Sse(_) => Err(agent_client_protocol::util::internal_error(
                "SSE transport not yet supported by AcpAgent",
            )),
            _ => Err(agent_client_protocol::util::internal_error(
                "Unknown MCP server transport type",
            )),
        }
    }
}

/// Where a message from an agent tells people of a failure: in an error
/// response, and in what an adapter puts in the `_meta` of a response or of a
/// session update about a failure or a retry.
const FAILURE_TEXTS: [&str; 9] = [
    "/error/message",
    "/error/data",
    "/result/_meta/jetbrains/air/sessionFailure/title",
    "/result/_meta/jetbrains/air/sessionFailure/details",
    "/params/update/_meta/jetbrains/air/sessionFailure/title",
    "/params/update/_meta/jetbrains/air/sessionFailure/details",
    "/params/update/_meta/codex/error/message",
    "/params/update/_meta/codex/error/additionalDetails",
    "/params/update/_meta/opencode~1retry/error/message",
];

/// The texts of a `notice` update.
const NOTICE_TEXTS: [&str; 2] = ["/params/update/title", "/params/update/description"];

/// Whether `text`, in `field` of an error's `data`, is for programs: an id, a
/// path, or a word such as `session.stale`, by which codeg tells one failure
/// from another. Where some agents put a word, others put a sentence.
fn is_for_programs(field: &str, text: &str) -> bool {
    const WORDS: [&str; 9] = [
        "code", "reason", "kind", "type", "name", "status", "category", "severity", "actions",
    ];
    if field == "id" || ["Id", "_id", "Path"].iter().any(|end| field.ends_with(end)) {
        return true;
    }
    let field = field.to_ascii_lowercase();
    WORDS.iter().any(|word| field.ends_with(word))
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The keys a launch gives its agent in the environment, each also as JSON
/// spells it. A service that refuses one may quote it, and what an agent says
/// of a failure is logged, shown and stored, so they are taken out of that
/// where it comes in.
#[derive(Clone)]
struct LaunchKeys(Arc<[String]>);

impl LaunchKeys {
    fn of(server: &McpServer) -> Self {
        let env = match server {
            McpServer::Stdio(stdio) => stdio.env.as_slice(),
            _ => &[],
        };
        let mut keys: Vec<String> = env
            .iter()
            .filter(|var| is_secret_var(&var.name))
            .map(|var| var.value.trim())
            .filter(|key| key.len() >= MIN_SECRET_LEN)
            .flat_map(|key| {
                let quoted = Value::from(key).to_string();
                [key.to_owned(), quoted[1..quoted.len() - 1].to_owned()]
            })
            .collect();
        // One may be the start of another.
        keys.sort_by_key(|key| std::cmp::Reverse(key.len()));
        keys.dedup();
        Self(keys.into())
    }

    fn are_in(&self, text: &str) -> bool {
        self.0.iter().any(|key| text.contains(key.as_str()))
    }

    /// `text` without them.
    fn out_of<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if !self.are_in(text) {
            return Cow::Borrowed(text);
        }
        let mut without = text.to_owned();
        for key in self.0.iter() {
            without = without_secret(&without, key);
        }
        Cow::Owned(without)
    }

    /// Take them out of every text for people in `value`, which is in `field`.
    /// Whether there was one.
    fn clear(&self, field: &str, value: &mut Value) -> bool {
        match value {
            Value::String(text) => {
                if !self.are_in(text) || is_for_programs(field, text) {
                    return false;
                }
                *text = self.out_of(text).into_owned();
                true
            }
            Value::Array(items) => items
                .iter_mut()
                .fold(false, |any, item| self.clear(field, item) | any),
            Value::Object(fields) => fields
                .iter_mut()
                .fold(false, |any, (field, value)| self.clear(field, value) | any),
            _ => false,
        }
    }

    /// `line` from the agent without them where it tells people of a failure
    /// ([`FAILURE_TEXTS`], [`NOTICE_TEXTS`]). The rest is the protocol's own
    /// words, which a local gateway's key may be one of, and what the agent
    /// read, wrote and answered, files codeg writes for it among it: it stays
    /// as it is. A line with nothing to take out is passed on as it came,
    /// unread when no key is in it.
    fn out_of_failure(&self, line: String) -> String {
        if !self.are_in(&line) {
            return line;
        }
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            return line;
        };
        let messages = match &mut message {
            Value::Array(batch) => batch.as_mut_slice(),
            message => std::slice::from_mut(message),
        };
        let mut cleared = false;
        for message in messages {
            let update = message.pointer("/params/update/sessionUpdate");
            let notice: &[&str] = if update.and_then(Value::as_str) == Some("notice") {
                &NOTICE_TEXTS
            } else {
                &[]
            };
            for at in FAILURE_TEXTS.iter().chain(notice) {
                if let Some(told) = message.pointer_mut(at) {
                    cleared |= self.clear("", told);
                }
            }
        }
        if !cleared {
            return line;
        }
        serde_json::to_string(&message).unwrap_or(line)
    }

    /// `error` as the connection ends with it. That of an agent that exited
    /// has its stderr in it.
    fn out_of_error(&self, error: impl std::error::Error) -> agent_client_protocol::Error {
        let mut error = agent_client_protocol::Error::into_internal_error(error);
        if let Some(data) = error.data.as_mut() {
            self.clear("", data);
        }
        error
    }
}

/// `line` from the agent, without the `"data": null` of an error response.
///
/// agent-client-protocol 3 keeps an explicit `null` there as data
/// (`Some(Value::Null)`; 2.x read it as absent), and the error's `Display`
/// then ends in ": null", so every message codeg shows from such an error
/// would read "Authentication required: null". The Python ACP SDK writes the
/// key into every error it sends (`RequestError.to_error_obj`). A null carries
/// nothing to act on, so dropping the key loses nothing.
///
/// Only an error response's own `error.data` goes, alone or in a batch: a
/// message with a `method` keeps whatever it carries. JSON has one spelling of
/// `null`, so a line without it is passed on without being read. The rest are
/// first read without being built ([`has_null_error_data`]), and a line is
/// re-serialized only when a key actually went.
fn omit_null_error_data(line: String) -> String {
    if !line.contains("null") || has_null_error_data(&line) == Some(false) {
        return line;
    }
    let Ok(mut message) = serde_json::from_str::<serde_json::Value>(&line) else {
        return line;
    };
    let omit = |message: &mut serde_json::Value| {
        message.get("method").is_none()
            && message
                .get_mut("error")
                .and_then(serde_json::Value::as_object_mut)
                .filter(|error| error.get("data").is_some_and(serde_json::Value::is_null))
                .and_then(|error| error.remove("data"))
                .is_some()
    };
    let omitted = match &mut message {
        serde_json::Value::Array(batch) => batch
            .iter_mut()
            .fold(false, |any, message| omit(message) | any),
        message => omit(message),
    };
    if !omitted {
        return line;
    }
    serde_json::to_string(&message).unwrap_or(line)
}

/// Whether `line` is an error response whose `error.data` is null, or a batch
/// that holds one. Every value is skipped rather than built, and keys are
/// matched as JSON decodes them, escapes included. `None` when the line does
/// not read this way: a repeated key does that, and since the runtime takes the
/// last one, such a line is left to the full parse.
fn has_null_error_data(line: &str) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Message {
        method: Option<serde::de::IgnoredAny>,
        error: Option<ErrorObject>,
    }
    #[derive(serde::Deserialize)]
    struct ErrorObject {
        #[serde(default, rename = "data", deserialize_with = "is_null")]
        data_is_null: bool,
    }
    fn is_null<'de, D: serde::Deserializer<'de>>(data: D) -> Result<bool, D::Error> {
        Ok(<Option<serde::de::IgnoredAny> as serde::Deserialize>::deserialize(data)?.is_none())
    }
    let holds = |message: &Message| {
        message.method.is_none()
            && message
                .error
                .as_ref()
                .is_some_and(|error| error.data_is_null)
    };
    if line.trim_start().starts_with('[') {
        serde_json::from_str::<Vec<Message>>(line)
            .ok()
            .map(|batch| batch.iter().any(holds))
    } else {
        serde_json::from_str::<Message>(line)
            .ok()
            .map(|message| holds(&message))
    }
}

/// Roles that an ACP agent executable can potentially serve.
pub trait AcpAgentCounterpartRole: Role {}

impl AcpAgentCounterpartRole for Client {}

impl AcpAgentCounterpartRole for Conductor {}

impl<Counterpart: AcpAgentCounterpartRole> ConnectTo<Counterpart> for AcpAgent {
    async fn connect_to(
        self,
        client: impl ConnectTo<Counterpart::Counterpart>,
    ) -> Result<(), agent_client_protocol::Error> {
        use futures::AsyncBufReadExt;
        use futures::StreamExt;
        use futures::io::BufReader;

        let (child_stdin, child_stdout, child_stderr, child, extension_hold) =
            self.spawn_process_held()?;

        // Publish the OS pid to the spawn callback so the host can kill the
        // process tree deterministically at shutdown rather than relying solely
        // on `ChildGuard::drop` (which never runs if the driving thread is torn
        // down by process exit before the connect future unwinds).
        if let Some(callback) = self.spawn_callback.as_ref() {
            if let Some(pid) = child.id() {
                callback(pid);
            }
        }

        let keys = LaunchKeys::of(&self.server);

        // Read stderr on a task of its own, through the debug callback when
        // there is one, keeping its tail for the exit report.
        let in_stderr = keys.clone();
        let stderr_hook = self.debug_callback.clone().map(|callback| -> LineHook {
            Arc::new(move |line: &str| {
                callback(in_stderr.out_of(line).as_ref(), LineDirection::Stderr)
            })
        });
        let stderr_rx = process::pump_stderr(child_stderr, stderr_hook);

        // Create a future that monitors the child process for early exit. The
        // guard owning the child exists from this call on, so dropping either
        // future — polled or not — still kills and reaps the child
        // (`process::monitor_child`).
        let child_monitor = process::monitor_child(
            child,
            stderr_rx,
            self.exit_callback.clone(),
            extension_hold,
        );
        let in_report = keys.clone();
        let child_monitor = async move {
            child_monitor
                .await
                .map_err(|error| in_report.out_of_error(error))
        };

        // Convert stdio to line streams with optional debug inspection
        let stdout_lines = BufReader::new(child_stdout.compat())
            .lines()
            .map(move |line| line.map(|line| keys.out_of_failure(line)));
        let incoming_lines = if let Some(callback) = self.debug_callback.clone() {
            Box::pin(stdout_lines.inspect(move |result| {
                if let Ok(line) = result {
                    callback(line, LineDirection::Stdout);
                }
            }))
                as std::pin::Pin<Box<dyn futures::Stream<Item = std::io::Result<String>> + Send>>
        } else {
            Box::pin(stdout_lines)
        };
        let incoming_lines = incoming_lines.map(|line| line.map(omit_null_error_data));

        // Create a sink that writes lines (with newlines) to stdin with optional debug logging
        let outgoing_sink = if let Some(callback) = self.debug_callback.clone() {
            Box::pin(futures::sink::unfold(
                (JsonlWriter::new(child_stdin), callback),
                async move |(mut writer, callback), line: String| {
                    callback(&line, LineDirection::Stdin);
                    writer.send_line(line).await?;
                    Ok::<_, std::io::Error>((writer, callback))
                },
            ))
                as std::pin::Pin<Box<dyn futures::Sink<String, Error = std::io::Error> + Send>>
        } else {
            Box::pin(futures::sink::unfold(
                JsonlWriter::new(child_stdin),
                async move |mut writer, line: String| {
                    writer.send_line(line).await?;
                    Ok::<_, std::io::Error>(writer)
                },
            ))
        };

        // Race the protocol against child process exit
        // If the child exits early (e.g., with an error), we return that error
        let protocol_future = ConnectTo::<Counterpart>::connect_to(
            Lines::new(outgoing_sink, incoming_lines),
            client,
        );

        tokio::select! {
            result = protocol_future => result,
            result = child_monitor => result,
        }
    }
}

impl AcpAgent {
    /// Create an `AcpAgent` from an iterator of command-line arguments.
    ///
    /// Leading arguments of the form `NAME=value` are parsed as environment variables.
    /// The first non-env argument is the command, and the rest are arguments.
    ///
    pub fn from_args<I, T>(args: I) -> Result<Self, agent_client_protocol::Error>
    where
        I: IntoIterator<Item = T>,
        T: ToString,
    {
        let args: Vec<String> = args.into_iter().map(|s| s.to_string()).collect();

        if args.is_empty() {
            return Err(agent_client_protocol::util::internal_error("Arguments cannot be empty"));
        }

        let mut env = vec![];
        let mut command_idx = 0;

        // Parse leading FOO=bar arguments as environment variables
        for (i, arg) in args.iter().enumerate() {
            if let Some((name, value)) = parse_env_var(arg) {
                env.push(EnvVariable::new(name, value));
                command_idx = i + 1;
            } else {
                break;
            }
        }

        if command_idx >= args.len() {
            return Err(agent_client_protocol::util::internal_error(
                "No command found (only environment variables provided)",
            ));
        }

        let command = PathBuf::from(&args[command_idx]);
        let cmd_args = args[command_idx + 1..].to_vec();

        // Generate a name from the command
        let name = command
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("agent")
            .to_string();

        Ok(AcpAgent {
            server: McpServer::Stdio(
                McpServerStdio::new(name, command)
                    .args(cmd_args)
                    .env(env),
            ),
            debug_callback: None,
            current_dir: None,
            spawn_callback: None,
            exit_callback: None,
            extension_spawn: None,
        })
    }
}

/// Parse a string as an environment variable assignment (NAME=value).
/// Returns None if it doesn't match the pattern.
fn parse_env_var(s: &str) -> Option<(String, String)> {
    // Must contain '=' and the part before must be a valid env var name
    let eq_pos = s.find('=')?;
    if eq_pos == 0 {
        return None;
    }

    let name = &s[..eq_pos];
    let value = &s[eq_pos + 1..];

    // Env var names must start with a letter or underscore, and contain only
    // alphanumeric characters and underscores
    let mut chars = name.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() && first != '_' {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }

    Some((name.to_string(), value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_current_dir_sets_field() {
        let agent = AcpAgent::from_args(["python", "agent.py"])
            .unwrap()
            .with_current_dir("/some/dir");
        // The directory is private; surfaced via Debug so callers can confirm.
        assert!(format!("{agent:?}").contains("/some/dir"));
    }

    #[cfg(unix)]
    #[test]
    fn spawn_process_honors_current_dir() {
        use tokio::io::AsyncReadExt;
        // A real, canonical directory distinct from the test process's own cwd.
        let dir = std::env::temp_dir()
            .canonicalize()
            .expect("temp dir canonicalizes");
        let agent = AcpAgent::from_args(["/bin/sh", "-c", "pwd -P"])
            .unwrap()
            .with_current_dir(&dir);
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let out = rt.block_on(async {
            let (_stdin, mut stdout, _stderr, mut child) =
                agent.spawn_process().expect("spawn");
            let mut out = String::new();
            stdout.read_to_string(&mut out).await.expect("read stdout");
            let _ = child.wait().await;
            out
        });
        // The child ran `pwd -P` from `dir`, so it must print exactly `dir`.
        assert_eq!(out.trim(), dir.to_string_lossy());
    }

    /// The extension seam leaves every other agent's spawn as it was: a
    /// plain `cmd.spawn()` and no registration with the revocation gate.
    #[test]
    fn spawn_process_of_other_agents_is_unchanged() {
        let agent = if cfg!(windows) {
            AcpAgent::from_args(["cmd", "/C", "exit", "0"]).unwrap()
        } else {
            AcpAgent::from_args(["/bin/sh", "-c", "exit 0"]).unwrap()
        };
        assert!(format!("{agent:?}").contains("extension_spawn: false"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let (_stdin, _stdout, _stderr, mut child, extension_hold) =
                agent.spawn_process_held().expect("spawn");
            assert!(extension_hold.is_none());
            assert!(child.wait().await.expect("wait").success());
        });
    }

    #[test]
    fn an_error_responses_null_data_is_dropped() {
        // As the Python ACP SDK writes it, spaces included.
        assert_eq!(
            omit_null_error_data(
                r#"{"jsonrpc": "2.0", "id": 3, "error": {"code": -32000, "message": "Authentication required", "data": null}}"#
                    .to_string()
            ),
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"Authentication required"}}"#
        );
        // Wherever the words "method" or "error" appear, and however a key is
        // spelled, only the response's own decoded `error.data` decides.
        for (line, without) in [
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"method","data":null}}"#,
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"method"}}"#,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"\u0065rror":{"code":1,"message":"x","\u0064ata":null}}"#,
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"x"}}"#,
            ),
            (
                r#"[{"jsonrpc":"2.0","id":1,"result":{}},{"jsonrpc":"2.0","id":2,"error":{"code":1,"message":"x","data":null}}]"#,
                r#"[{"jsonrpc":"2.0","id":1,"result":{}},{"jsonrpc":"2.0","id":2,"error":{"code":1,"message":"x"}}]"#,
            ),
            (
                r#"[{"jsonrpc":"2.0","method":"session/update","params":{"error":{"data":null}}},{"jsonrpc":"2.0","id":2,"error":{"code":1,"message":"x","data":null}}]"#,
                r#"[{"jsonrpc":"2.0","method":"session/update","params":{"error":{"data":null}}},{"jsonrpc":"2.0","id":2,"error":{"code":1,"message":"x"}}]"#,
            ),
            // A repeated key reads as its last value, as the runtime reads it.
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"boom","data":0,"data":null}}"#,
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"boom"}}"#,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"a"},"error":{"code":2,"message":"b","data":null}}"#,
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":2,"message":"b"}}"#,
            ),
        ] {
            assert_eq!(omit_null_error_data(line.to_string()), without, "{line}");
        }
    }

    #[test]
    fn a_line_without_an_errors_null_data_passes_unchanged() {
        for line in [
            r#"{"jsonrpc": "2.0", "id": 3, "error": {"code": -32603, "message": "boom", "data": {"details": null}}}"#,
            r#"{"jsonrpc": "2.0", "id": 3, "error": {"code": -32603, "message": "boom"}}"#,
            r#"{"jsonrpc": "2.0", "id": 3, "result": {"error": {"data": null}}}"#,
            r#"{"jsonrpc": "2.0", "method": "session/update", "params": {"error": {"data": null}}}"#,
            r#"{"jsonrpc": "2.0", "method": "x/y", "error": {"data": null}}"#,
            r#"{"jsonrpc": "2.0", "id": 1, "method": null, "error": {"data": null}}"#,
            r#"{"jsonrpc": "2.0", "id": 1, "error": {"data": 0, "data": 1}, "x": null}"#,
            r#"[{"jsonrpc": "2.0", "id": 1, "result": null}, {"jsonrpc": "2.0", "method": "x/y", "params": null}]"#,
            r#"not json, "error": null"#,
        ] {
            assert_eq!(omit_null_error_data(line.to_string()), line);
        }
    }

    const KEY: &str = "gw-0123456789";

    #[test]
    fn a_failure_is_told_without_the_launch_s_keys() {
        let server = AcpAgent::from_args([
            "LONGER_API_KEY=gw-0123456789-b",
            "GW_API_KEY=gw-0123456789",
            "GW_MODEL=model-name",
            "agent",
        ])
        .unwrap()
        .server;
        let keys = LaunchKeys::of(&server);
        for line in [
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"401: no such key: KEY","data":{"details":["KEY for model-name"]}}}"#,
            r#"[{"jsonrpc":"2.0","id":1,"result":{}},{"jsonrpc":"2.0","id":2,"error":{"code":1,"message":"KEY"}}]"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn","_meta":{"jetbrains":{"air":{"version":1,"sessionFailure":{"id":"f","title":"Refused: KEY","details":"KEY"}}}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"notice","title":"Model request failed","description":"in 2s · 500 · KEY"}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"session_info_update","_meta":{"jetbrains":{"air":{"version":1,"sessionFailure":{"id":"f","details":"KEY"}}}}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"session_info_update","_meta":{"codex":{"error":{"message":"KEY","additionalDetails":"KEY","willRetry":true}}}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"session_info_update","_meta":{"opencode/retry":{"attempt":2,"error":{"message":"KEY","status":401}}}}}}"#,
        ] {
            let without = line.replace("KEY", "[redacted]");
            assert_eq!(keys.out_of_failure(line.replace("KEY", KEY)), without);
            // The longer one goes as a whole.
            let longer = format!("{KEY}-b");
            assert_eq!(keys.out_of_failure(line.replace("KEY", &longer)), without);
        }
        // What the agent read, wrote and answered, and a line without a key,
        // pass as they came.
        for line in [
            r#"{"jsonrpc": "2.0", "id": 4, "method": "fs/write_text_file", "params": {"path": "/w/.env", "content": "KEY"}}"#,
            r#"{"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "tool_call_update", "status": "failed", "rawOutput": "KEY"}}}"#,
            r#"{"jsonrpc": "2.0", "id": 5, "result": {"content": "KEY"}}"#,
            r#"{"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "\u0068i"}}}}"#,
            r#"{"jsonrpc": "2.0", "id": 6, "error": {"code": -32603, "message": "b\u006fom"}}"#,
        ] {
            let line = line.replace("KEY", KEY);
            assert_eq!(keys.out_of_failure(line.clone()), line);
        }

        let exited = std::io::Error::other(format!("Process exited: refused {KEY}"));
        let error = keys.out_of_error(exited);
        assert_eq!(error.data, Some("Process exited: refused [redacted]".into()));
    }

    #[test]
    fn a_key_that_is_a_word_of_the_protocol_leaves_the_protocol_alone() {
        let server = AcpAgent::from_args(["KIMI_MODEL_API_KEY=session", "agent"])
            .unwrap()
            .server;
        let keys = LaunchKeys::of(&server);
        for line in [
            r#"{"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "session_1", "update": {"sessionUpdate": "session_info_update", "title": "A session", "_meta": {"goal": {"objective": "end the session"}}}}}"#,
            r#"{"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "session_1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "this session"}}}}"#,
            r#"{"jsonrpc": "2.0", "id": 1, "error": {"code": -32600, "message": "Stale", "data": {"code": "session.stale", "sessionId": "session_1", "workspacePath": "/my session"}}}"#,
        ] {
            assert_eq!(keys.out_of_failure(line.to_string()), line);
        }
        for (line, without) in [
            (
                r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session_1","update":{"sessionUpdate":"session_info_update","title":"A session","_meta":{"jetbrains":{"air":{"version":1,"sessionFailure":{"id":"session-1","revision":1,"category":"session","title":"Refused: session"}}}}}}}"#,
                r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session_1","update":{"sessionUpdate":"session_info_update","title":"A session","_meta":{"jetbrains":{"air":{"version":1,"sessionFailure":{"id":"session-1","revision":1,"category":"session","title":"Refused: [redacted]"}}}}}}}"#,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"No such key: session","data":{"session":1,"code":"session.stale","reason":"session was refused","_meta":{"jetbrains":{"air":{"version":1,"sessionFailure":{"id":"session-1","actions":["new_session"],"details":"session"}}}}}}}"#,
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"No such key: [redacted]","data":{"session":1,"code":"session.stale","reason":"[redacted] was refused","_meta":{"jetbrains":{"air":{"version":1,"sessionFailure":{"id":"session-1","actions":["new_session"],"details":"[redacted]"}}}}}}}"#,
            ),
        ] {
            assert_eq!(keys.out_of_failure(line.to_string()), without);
        }
    }

    #[test]
    fn a_key_json_has_to_escape_is_taken_out_too() {
        let key = r#"gw-"01\23"#;
        let server = AcpAgent::from_args([format!("GW_API_KEY={key}"), "agent".into()])
            .unwrap()
            .server;
        let keys = LaunchKeys::of(&server);
        let refusal = |key: &str| {
            let error = serde_json::json!({ "code": -32000, "message": format!("401: {key}") });
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "error": error }).to_string()
        };
        assert_eq!(keys.out_of_failure(refusal(key)), refusal("[redacted]"));
        // As an agent logs it, bare or in JSON.
        assert_eq!(keys.out_of(&format!("refused {key}")), "refused [redacted]");
        assert_eq!(
            keys.out_of(r#"{"key":"gw-\"01\\23"}"#),
            r#"{"key":"[redacted]"}"#
        );
    }

    /// Neither the observer of the agent's stderr nor the client gets a key the
    /// agent was started with.
    #[cfg(unix)]
    #[test]
    fn a_key_the_agent_quotes_reaches_nobody() {
        use agent_client_protocol::schema::v1::InitializeRequest;
        use agent_client_protocol::schema::ProtocolVersion;
        use agent_client_protocol::{Agent, ConnectionTo};

        let script = r#"printf 'refused %s\n' "$GW_API_KEY" >&2
read -r line
id=$(printf '%s' "$line" | sed -E 's/.*"id":"([^"]*)".*/\1/')
printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32000,"message":"401: %s"}}\n' "$id" "$GW_API_KEY"
read -r _"#;
        let (heard, mut stderr) = tokio::sync::mpsc::unbounded_channel();
        let key = format!("GW_API_KEY={KEY}");
        let agent = AcpAgent::from_args([key.as_str(), "/bin/sh", "-c", script])
            .unwrap()
            .with_debug(move |line, direction| {
                if direction == LineDirection::Stderr {
                    let _ = heard.send(line.to_string());
                }
            });
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (answer, written) = rt
            .block_on(
                Client
                    .builder()
                    .connect_with(agent, async |cx: ConnectionTo<Agent>| {
                        let answer = cx
                            .send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task()
                            .await;
                        Ok((answer, stderr.recv().await))
                    }),
            )
            .expect("connection");
        let refused = answer.expect_err("the agent refused initialize");
        assert_eq!(refused.to_string(), "401: [redacted]");
        assert_eq!(written.as_deref(), Some("refused [redacted]"));
    }

    /// The agent answers `initialize` with the Python ACP SDK's error, whose
    /// `data` is null: the client sees no data, and the message alone.
    #[cfg(unix)]
    #[test]
    fn a_null_error_data_from_the_agent_reaches_the_client_as_none() {
        use agent_client_protocol::schema::v1::InitializeRequest;
        use agent_client_protocol::schema::ProtocolVersion;
        use agent_client_protocol::{Agent, ConnectionTo};

        let script = r#"read -r line
id=$(printf '%s' "$line" | sed -E 's/.*"id":"([^"]*)".*/\1/')
printf '{"jsonrpc": "2.0", "id": "%s", "error": {"code": -32000, "message": "Authentication required", "data": null}}\n' "$id"
read -r _"#;
        let agent = AcpAgent::from_args(["/bin/sh", "-c", script]).unwrap();
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let error = rt
            .block_on(
                Client
                    .builder()
                    .connect_with(agent, async |cx: ConnectionTo<Agent>| {
                        Ok(cx
                            .send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task()
                            .await)
                    }),
            )
            .expect("connection")
            .expect_err("the agent refused initialize");
        assert_eq!(error.data, None);
        assert_eq!(error.to_string(), "Authentication required");
    }
}
