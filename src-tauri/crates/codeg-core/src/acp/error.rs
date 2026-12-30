use serde::Serialize;

use crate::app_error::{AppCommandError, AppErrorCode};

/// The code of [`AcpError::SourceNotInEffect`], and the `native_code` of a
/// driver's failure that means the same.
pub const SOURCE_NOT_IN_EFFECT: &str = "source_not_in_effect";

#[derive(Debug, Clone, thiserror::Error)]
pub enum AcpError {
    #[error("agent process failed to spawn: {0}")]
    SpawnFailed(String),
    #[error("connection not found: {0}")]
    ConnectionNotFound(String),
    #[error("ACP protocol error: {0}")]
    Protocol(String),
    #[error("agent process exited unexpectedly")]
    ProcessExited,
    /// A prompt arrived while this connection already had a turn in flight.
    /// The connection loop processes one turn at a time; a second concurrent
    /// prompt (e.g. two co-controlling clients sending near-simultaneously)
    /// is rejected here rather than silently dropped after a false success.
    /// The frontend recognizes this (via the stable Display text, carried as
    /// the error message on both transports) and re-queues the draft in the
    /// message queue above the input box instead of surfacing an error.
    #[error("turn already in progress for this connection")]
    TurnInProgress,
    /// Live feedback was submitted while no turn was in flight. Feedback only
    /// makes sense while the agent is working (it is pulled mid-turn via the
    /// `check_user_feedback` MCP tool); with no active turn there is nothing to
    /// steer. The frontend recognizes this (stable Display text) and falls back
    /// to sending the text as an ordinary prompt instead.
    #[error("no active turn to send feedback to")]
    NoActiveTurn,
    /// Live feedback was submitted while the feature is disabled. The settings
    /// toggle gates both MCP tool injection and the UI affordance; this is the
    /// backend's defense-in-depth for a direct/stale call.
    #[error("live feedback is disabled")]
    FeedbackDisabled,
    /// The submitted feedback note is empty or exceeds the per-note size bound.
    /// The full text rides in the broadcast event + snapshot + MCP response, so
    /// a sanity bound keeps a single pathological note from bloating them.
    #[error("invalid feedback: {0}")]
    InvalidFeedback(String),
    /// An extension's `prompt.before` hook refused a prompt or note (plan
    /// §7.3), before anything changed. The UI shells never return it — they
    /// answer the refusal as `PromptSendOutcome::Denied` /
    /// `FeedbackSubmitOutcome::Denied` — it is what those outcomes amount to
    /// for an internal caller that only tells success from failure
    /// (`PromptSendOutcome::into_result`, `FeedbackSubmitOutcome::into_item`).
    /// Never produced while extensions are off.
    #[error("prompt refused by an extension: {0}")]
    PromptDenied(String),
    /// A one-shot prompt admission handle (`acp::types::PromptHandle`) that
    /// cannot be used: unknown, already used, expired, or minted for another
    /// conversation. Nothing was sent. Only reachable by sending a handle,
    /// which only an admission while extensions are on hands out.
    #[error("prompt handle rejected: {0}")]
    PromptHandleRejected(String),
    #[error("binary download failed: {0}")]
    DownloadFailed(String),
    #[error("platform not supported: {0}")]
    PlatformNotSupported(String),
    #[error("{0}")]
    SdkNotInstalled(String),
    #[error("Agent did not respond to Initialize within 60 seconds. The cached binary may be outdated or incompatible. Try upgrading it from Agent Settings.")]
    InitializeTimeout,
    #[error("Agent did not publish its configurable options within 60 seconds. The probe was aborted; the agent may be slow, idle, or not ACP-compliant — try again or check the agent binary.")]
    ProbeTimedOut,
    /// `session/new` failed on a **custom** agent that codeg had just handed
    /// MCP servers on the wire. That is the exact failure
    /// `CustomAgentDef::supports_mcp` exists to let the user avoid: an
    /// arbitrary third-party ACP binary may reject a non-empty `mcpServers`
    /// outright and never open a session.
    ///
    /// codeg cannot distinguish this from an unrelated `session/new` failure,
    /// so it is a *hint*, not a diagnosis — the payload stays the agent's own
    /// message and the frontend renders the suggestion alongside it.
    #[error("{0}")]
    McpRejectedByAgent(String),
    /// The agent refused to OPEN a session with ACP's `authRequired` (-32000):
    /// it launched fine and simply has no credential it can use. Distinct from
    /// the same rejection on `session/prompt`, which is turn-scoped and leaves
    /// the connection alive (`turn_failed_auth_required`).
    ///
    /// It earns a code of its own because the agent's own wording is the part
    /// the user cannot act on. cursor-agent, for one, answers `Please run
    /// 'agent login' first` — and `agent` is not a command that exists: the
    /// binary is `cursor-agent`, and codeg's managed copy is not on `$PATH`
    /// either. The frontend renders codeg's instruction from the code instead
    /// and points at the agent's own settings panel, which knows the path.
    #[error("{0}")]
    AgentAuthRequired(String),
    /// The agent's own runtime is too old for codeg, so no session can open: a
    /// native CLI below the oldest version its driver supports, or an OpenCode
    /// 1.x. Carries codeg's upgrade instructions — which version is needed and
    /// how to get it — shown as the notification's detail under the localized
    /// headline.
    #[error("{0}")]
    AgentRuntimeOutdated(String),
    /// The agent opened its session, or could only open it, on something else
    /// than the source it was started for, as when its own configuration
    /// leaves that provider out. The session is closed before anything is sent
    /// on it. Says what decides it, shown as the notification's detail under
    /// the localized headline.
    #[error("{0}")]
    SourceNotInEffect(String),
    /// The agent opened a session that lists no model to run on, and still
    /// listed none when asked again: any message on it would fail, so the
    /// session is closed before one is sent. The message is for a client that
    /// has no words of its own for the code.
    #[error("{0}")]
    NoModelListed(String),
    /// cursor-agent (from 2026.12.14-b001b4d) refused to open a session in a
    /// folder it does not trust: signed in, `session/new` and `session/load`
    /// answer -32600 "Workspace Trust Required" with the folder in
    /// `data.workspacePath` (see `acp::cursor_workspace_trust`). codeg does not
    /// trust folders on the user's behalf, so the session stays closed until
    /// the user trusts this one; the frontend offers that from the code.
    ///
    /// `path` is the folder Cursor named — the real path of the session's
    /// folder. The Display text is stable, and the frontend reads the path
    /// back from after its fixed prefix (both transports carry only the
    /// message and the code).
    #[error("Cursor workspace trust required: {path}")]
    CursorWorkspaceTrustRequired { path: String },
    /// A prompt for a conversation the user moved to another folder arrived on
    /// a connection that was started in the folder it left. Sending it would
    /// run the turn in the old directory, so it is refused before any side
    /// effect; the client re-points its tab at `folder_id` and the next
    /// connection starts there. The frontend recognizes the stable Display
    /// text (both transports carry it as the message).
    #[error("conversation moved to another folder (folder {folder_id})")]
    ConversationMoved {
        conversation_id: i32,
        folder_id: i32,
    },
    /// A prompt arrived on a connection the conversation left for another one,
    /// because the user switched its agent. Certainly not sent; the client looks
    /// the conversation up and sends it there.
    #[error("the conversation goes on at another connection (conversation {conversation_id})")]
    ConnectionReplaced { conversation_id: i32 },
    /// A message was sent before under the id it came with, and nobody knows
    /// whether the agent has it: Codeg went away, or the agent did, before it
    /// was confirmed. Nothing was sent now; to send it again it needs another id.
    #[error("it isn't known whether this message reached the agent")]
    DeliveryUnknown,
    /// An edited message's rewind (`crate::acp::rewind`) was declined: the
    /// agent's session is exactly as it was and the prompt was not sent.
    /// Carries the agent's `reason` (`busy`, `beforeCompaction`, …, or codeg's
    /// `unavailable`); the frontend recognizes the stable Display text and
    /// keeps the editor open.
    #[error("edited message refused: {0}")]
    RewindRefused(String),
    /// A message that continues a cut-off turn found no mark to claim: another
    /// client continued it first, or the conversation went on since. The
    /// `acp_prompt` shells answer `PromptSendOutcome::AlreadyContinued`; this is
    /// what that amounts to for a caller that only tells success from failure.
    #[error("the interrupted turn was already continued")]
    AlreadyContinued,
    /// A connection ended before the session it was started for opened: the
    /// session is gone or in use elsewhere, or the agent failed to start.
    /// Carries what the connection told its own clients, for a caller that
    /// was not among them: the message, and the code of its `Error` or
    /// `SessionLoadFailed` event ([`Self::told_code`]).
    #[error("{message}")]
    SessionNotOpened {
        message: String,
        code: Option<String>,
    },
    /// Nothing was sent or opened: what the conversation's agent runs on is the
    /// user's to choose first. Clients get the error inside as it is, on both
    /// transports, and ask by its code (`source_gone`, `source_ask`,
    /// `no_source`, `source_not_switched`, `source_busy`).
    #[error("{0}")]
    NoSource(Box<AppCommandError>),
}

impl AcpError {
    pub fn protocol(raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let sanitized = sanitize_protocol_message(&raw);

        if is_executable_format_error(&sanitized) {
            return Self::Protocol(
                "Agent executable appears incompatible or corrupted. Please retry to re-download it."
                    .into(),
            );
        }

        Self::Protocol(sanitized)
    }

    /// [`Self::McpRejectedByAgent`] with the same sanitization
    /// [`Self::protocol`] applies — the agent's message is still shown, so it
    /// drops the spawn metadata too.
    pub fn mcp_rejected(raw: impl Into<String>) -> Self {
        Self::McpRejectedByAgent(sanitize_protocol_message(&raw.into()))
    }

    /// [`Self::AgentAuthRequired`] with the same sanitization. The payload is
    /// only a fallback (logs, and any surface that has no code mapping); the
    /// user-facing wording comes from the code.
    pub fn agent_auth_required(raw: impl Into<String>) -> Self {
        Self::AgentAuthRequired(sanitize_protocol_message(&raw.into()))
    }

    /// Stable machine-readable identifier for this error kind.
    ///
    /// Returned to the frontend alongside the human-readable message so
    /// the UI can render a localized message based on the code instead
    /// of parsing English text. `None` means "no stable code — show the
    /// raw message as a fallback".
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::SdkNotInstalled(_) => Some("sdk_not_installed"),
            Self::PlatformNotSupported(_) => Some("platform_not_supported"),
            Self::InitializeTimeout => Some("initialize_timeout"),
            Self::ProbeTimedOut => Some("probe_timed_out"),
            Self::ProcessExited => Some("process_exited"),
            Self::TurnInProgress => Some("turn_in_progress"),
            Self::NoActiveTurn => Some("no_active_turn"),
            Self::FeedbackDisabled => Some("feedback_disabled"),
            Self::InvalidFeedback(_) => Some("invalid_feedback"),
            Self::PromptDenied(_) => Some("prompt_denied"),
            Self::PromptHandleRejected(_) => Some("prompt_handle_rejected"),
            Self::SpawnFailed(_) => Some("spawn_failed"),
            Self::DownloadFailed(_) => Some("download_failed"),
            Self::ConnectionNotFound(_) => Some("connection_not_found"),
            Self::McpRejectedByAgent(_) => Some("mcp_rejected_by_agent"),
            Self::AgentAuthRequired(_) => Some("agent_auth_required"),
            Self::AgentRuntimeOutdated(_) => Some("agent_runtime_outdated"),
            Self::SourceNotInEffect(_) => Some(SOURCE_NOT_IN_EFFECT),
            Self::NoModelListed(_) => Some("no_model_listed"),
            Self::CursorWorkspaceTrustRequired { .. } => Some("cursor_workspace_trust_required"),
            Self::ConversationMoved { .. } => Some("conversation_moved"),
            Self::ConnectionReplaced { .. } => Some("connection_replaced"),
            Self::DeliveryUnknown => Some("delivery_unknown"),
            Self::RewindRefused(_) => Some("rewind_refused"),
            Self::AlreadyContinued => Some("already_continued"),
            Self::NoSource(refused) => Some(match refused.code {
                AppErrorCode::SourceGone => "source_gone",
                AppErrorCode::SourceAsk => "source_ask",
                AppErrorCode::SourceNotSwitched => "source_not_switched",
                AppErrorCode::SourceBusy => "source_busy",
                _ => "no_source",
            }),
            Self::SessionNotOpened { .. } | Self::Protocol(_) => None,
        }
    }

    /// The code a client is told: the connection's own for
    /// [`Self::SessionNotOpened`], else [`Self::code`].
    pub fn told_code(&self) -> Option<&str> {
        match self {
            Self::SessionNotOpened { code, .. } => code.as_deref(),
            other => other.code(),
        }
    }
}

impl Serialize for AcpError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::NoSource(refused) => refused.serialize(serializer),
            _ => serializer.serialize_str(&self.to_string()),
        }
    }
}

/// Drops the spawn metadata (`"spawned_at": "…"`) an error's JSON can carry,
/// which tells the user nothing.
///
/// Local paths are kept. codeg is run by the person whose machine it runs on,
/// and the path is often the part of the message they act on: Claude Code's
/// `config_file_invalid` names the settings file to fix, and codeg's own
/// messages name the file they could not lock or write. These paths used to be
/// replaced with `<local-path>`, which hid exactly that, swallowed the
/// punctuation after each path, and only ever caught `/Users/` and `/home/`
/// (a Windows path showed in full).
fn sanitize_protocol_message(raw: &str) -> String {
    let without_spawned_at = regex::Regex::new(r#"\s*,?\s*"spawned_at"\s*:\s*"[^"]*"\s*,?"#)
        .ok()
        .map(|re| re.replace_all(raw, "").into_owned())
        .unwrap_or_else(|| raw.to_string());

    regex::Regex::new(r#",\s*([}\]])"#)
        .ok()
        .map(|re| re.replace_all(&without_spawned_at, "$1").into_owned())
        .unwrap_or(without_spawned_at)
}

fn is_executable_format_error(message: &str) -> bool {
    let lowered = message.to_lowercase();
    lowered.contains("malformed mach-o file")
        || lowered.contains("exec format error")
        || lowered.contains("bad cpu type in executable")
        || lowered.contains("not a valid win32 application")
        || lowered.contains("is not a valid application for this os platform")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code 2.1.318 refusing to start over a broken settings file
    /// (claude-agent-acp 0.101.0, `startupFailureReason: config_file_invalid`).
    const CONFIG_FILE_INVALID: &str = "Internal error: Configuration error in \
        /Users/me/.claude/.claude.json: JSON Parse error: Expected '}'\n\
        No backup of this file was found.\n\
        Fix the JSON in /Users/me/.claude/.claude.json, or move the file aside \
        to start with default settings.";

    fn payload(err: AcpError) -> String {
        match err {
            AcpError::Protocol(message)
            | AcpError::McpRejectedByAgent(message)
            | AcpError::AgentAuthRequired(message) => message,
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn a_protocol_error_keeps_the_paths_it_names() {
        assert_eq!(
            payload(AcpError::protocol(CONFIG_FILE_INVALID)),
            CONFIG_FILE_INVALID
        );
        let raw = "ENOENT: no such file or directory, open '/home/me/.codex/config.toml'";
        assert_eq!(payload(AcpError::protocol(raw)), raw);
    }

    #[test]
    fn the_agent_worded_errors_keep_their_paths_too() {
        let raw = "Please run 'agent login' first (reading /Users/me/.cursor/cli-config.json)";
        assert_eq!(payload(AcpError::agent_auth_required(raw)), raw);
        let raw = "cannot start MCP server /home/me/bin/codeg-mcp: permission denied";
        assert_eq!(payload(AcpError::mcp_rejected(raw)), raw);
    }

    #[test]
    fn the_admission_errors_have_stable_codes_and_text() {
        let denied = AcpError::PromptDenied("secrets in the prompt".into());
        assert_eq!(denied.code(), Some("prompt_denied"));
        assert_eq!(
            denied.to_string(),
            "prompt refused by an extension: secrets in the prompt"
        );
        let rejected = AcpError::PromptHandleRejected("already used".into());
        assert_eq!(rejected.code(), Some("prompt_handle_rejected"));
        assert_eq!(rejected.to_string(), "prompt handle rejected: already used");
    }

    #[test]
    fn a_source_to_choose_reaches_clients_with_what_they_ask_by() {
        let refused = AppCommandError::new(AppErrorCode::SourceGone, "choose another one")
            .with_params(serde_json::json!({ "because": "removed" }));
        let error = AcpError::NoSource(Box::new(refused));
        assert_eq!(error.code(), Some("source_gone"));
        assert_eq!(error.to_string(), "choose another one");
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            serde_json::json!({
                "code": "source_gone",
                "message": "choose another one",
                "params": { "because": "removed" },
            })
        );
        // Every other one stays its text.
        assert_eq!(
            serde_json::to_value(AcpError::TurnInProgress).unwrap(),
            "turn already in progress for this connection"
        );
    }

    #[test]
    fn an_untrusted_cursor_folder_keeps_its_path_after_a_fixed_prefix() {
        // The frontend strips exactly this prefix to get the folder back, so a
        // path with spaces, colons or backslashes must come through verbatim.
        for path in ["/Users/me/my proj", r"C:\Users\me\a: b"] {
            let err = AcpError::CursorWorkspaceTrustRequired { path: path.into() };
            assert_eq!(err.code(), Some("cursor_workspace_trust_required"));
            assert_eq!(
                err.to_string(),
                format!("Cursor workspace trust required: {path}")
            );
        }
    }

    #[test]
    fn spawn_metadata_is_still_dropped() {
        assert_eq!(
            payload(AcpError::protocol(
                r#"{"error":"boom","spawned_at":"2026-11-06T01:02:03Z"}"#
            )),
            r#"{"error":"boom"}"#
        );
    }
}
