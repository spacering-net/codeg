//! The process protocol (plan §4): JSON-RPC 2.0 over the extension process's
//! stdin and stdout, one message per line ([`jsonrpc`]).
//!
//! # Handshake
//!
//! 1. The host sends `initialize` ([`InitializeParams`]).
//! 2. The extension answers with [`InitializeResult`]: what it has handlers
//!    for, and the initial status bar and navigation badge values.
//! 3. The host sends the `initialized` notification. Only now may either
//!    side send anything else.
//!
//! Without a completed handshake within [`HANDSHAKE_TIMEOUT`] the host ends
//! the process.
//!
//! # Host → extension
//!
//! Requests: `hook/run` ([`crate::hooks::HookPayload`], answered with the
//! hook's output, [`HookOutput`]), `command/invoke`, `panel/request`,
//! `tool/call`, `settings/migrate` (migration runs only), `contrib/request`
//! (phase-two mount points), `shutdown`. Notifications: `event/deliver`
//! ([`crate::events::ExtensionEvent`]), `settings/changed`
//! ([`crate::api::storage::SettingsValues`]), `locale/changed`
//! ([`LocaleChangedParams`]), `exit`.
//!
//! # Extension → host
//!
//! The host API ([`crate::api::METHODS`]): requests such as
//! `conversations/sendPrompt`, and the notifications `log`, `ui/panelPost`,
//! `ui/statusBar`, `ui/navBadge`.
//!
//! # Both ways
//!
//! `$/cancelRequest` ([`CancelParams`]): the sender gives up on a request. The
//! host sends it when its timeout runs out; the SDK sends it when the
//! extension aborts a host call.
//!
//! # Stopping
//!
//! The host sends `shutdown`, waits up to [`SHUTDOWN_GRACE`] for the answer,
//! sends `exit` and closes stdin, then ends the process group (or Job).

pub mod jsonrpc;
pub mod messages;

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::{EmptyParams, EmptyResult, MethodKind, SchemaFn};

pub use jsonrpc::{
    decode_line, encode_line, encode_line_with_limit, CancelParams, FrameError, JsonRpcVersion,
    LineDecoder, Message, Notification, Request, RequestId, Response, CANCEL_REQUEST,
    JSONRPC_VERSION, MAX_MESSAGE_BYTES,
};
pub use messages::{
    CommandInvokeParams, ContribRequestParams, Handlers, HookOutput, InitializeExtension,
    InitializeParams, InitializeResult, LocaleChangedParams, PanelContext, PanelRequestParams,
    SettingsMigrateParams, SettingsMigrateResult, ToolCallParams,
};

// ---------------------------------------------------------------------------
// Method names
// ---------------------------------------------------------------------------

/// `initialize` (host → extension, request).
pub const INITIALIZE: &str = "initialize";
/// `initialized` (host → extension, notification).
pub const INITIALIZED: &str = "initialized";
/// `hook/run` (host → extension, request).
pub const HOOK_RUN: &str = "hook/run";
/// `command/invoke` (host → extension, request).
pub const COMMAND_INVOKE: &str = "command/invoke";
/// `panel/request` (host → extension, request).
pub const PANEL_REQUEST: &str = "panel/request";
/// `tool/call` (host → extension, request).
pub const TOOL_CALL: &str = "tool/call";
/// `settings/migrate` (host → extension, request; migration runs only).
pub const SETTINGS_MIGRATE: &str = "settings/migrate";
/// `contrib/request` (host → extension, request; phase-two mount points).
pub const CONTRIB_REQUEST: &str = "contrib/request";
/// `shutdown` (host → extension, request).
pub const SHUTDOWN: &str = "shutdown";
/// `event/deliver` (host → extension, notification).
pub const EVENT_DELIVER: &str = "event/deliver";
/// `settings/changed` (host → extension, notification).
pub const SETTINGS_CHANGED: &str = "settings/changed";
/// `locale/changed` (host → extension, notification).
pub const LOCALE_CHANGED: &str = "locale/changed";
/// `exit` (host → extension, notification).
pub const EXIT: &str = "exit";

// ---------------------------------------------------------------------------
// Timeouts and limits (plan §5, §7.1)
// ---------------------------------------------------------------------------

/// The handshake must complete within this, or the process is ended.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// One hook handler's time when the manifest sets no `timeoutMs`.
pub const HOOK_TIMEOUT_DEFAULT: Duration = Duration::from_secs(3);

/// The longest `timeoutMs` a manifest may set for a hook handler.
pub const HOOK_TIMEOUT_MAX: Duration = Duration::from_secs(10);

/// One hook chain's total time, over all extensions.
pub const HOOK_CHAIN_BUDGET: Duration = Duration::from_secs(10);

/// How long a hook waits for a resident extension that is still starting
/// before applying its `onError`.
pub const HOOK_STARTUP_WAIT: Duration = Duration::from_secs(5);

/// `command/invoke`'s time.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// `panel/request`'s time.
pub const PANEL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// `tool/call`'s time.
pub const TOOL_CALL_TIMEOUT: Duration = crate::tools::TOOL_CALL_TIMEOUT;

/// `contrib/request`'s time.
pub const CONTRIB_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// `settings/migrate`'s time.
pub const SETTINGS_MIGRATE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `shutdown` may take before the host sends `exit` and ends the
/// process group (or Job).
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// How long a revocation waits for processes (the extension's, its MCP
/// servers', its agents') to exit before killing them; also the budget of
/// the server's shutdown path.
pub const STOP_BUDGET: Duration = Duration::from_secs(5);

/// An on-demand process with no request in flight is recycled after this
/// long idle. Resident processes are never recycled.
pub const IDLE_RECYCLE_AFTER: Duration = Duration::from_secs(5 * 60);

/// The delays before the restarts after a crash; after the last one the
/// extension is marked errored.
pub const CRASH_RESTART_DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Host API requests one extension may have in flight.
pub const MAX_IN_FLIGHT_CALLS: usize = 32;

/// Host API requests one extension may have queued behind those in flight;
/// beyond that a call fails with `rate_limited`.
pub const MAX_QUEUED_CALLS: usize = 256;

/// Events queued for one extension; when full the oldest is dropped (and a
/// log line written).
pub const EVENT_QUEUE_CAPACITY: usize = 256;

/// Log lines kept in memory per extension.
pub const LOG_RING_LINES: usize = 500;

/// Bytes of log lines kept in memory per extension.
pub const LOG_RING_BYTES: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// The protocol's own method table (for the schema)
// ---------------------------------------------------------------------------

/// Who sends a protocol method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    /// Codeg sends it to the extension.
    HostToExtension,
    /// The extension sends it to Codeg.
    ExtensionToHost,
    /// Either side sends it.
    Both,
}

/// One of the protocol's own methods (the host API methods are in
/// [`crate::api::METHODS`]).
#[derive(Debug, Clone, Copy)]
pub struct ProtocolMethod {
    /// The method name.
    pub name: &'static str,
    /// Who sends it.
    pub direction: Direction,
    /// Request or notification.
    pub kind: MethodKind,
    /// One line for the reference.
    pub summary: &'static str,
    /// How long the host waits for the answer, for a host request with a
    /// fixed timeout.
    pub timeout: Option<Duration>,
    /// The params' schema.
    pub params_schema: SchemaFn,
    /// The result's schema (unused for a notification).
    pub result_schema: SchemaFn,
}

fn schema_of<T: JsonSchema>(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    generator.subschema_for::<T>()
}

/// The protocol's own methods.
pub static PROTOCOL_METHODS: &[ProtocolMethod] = &[
    ProtocolMethod {
        name: INITIALIZE,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Starts the handshake: who the extension is, what it was granted, its settings.",
        timeout: Some(HANDSHAKE_TIMEOUT),
        params_schema: schema_of::<InitializeParams>,
        result_schema: schema_of::<InitializeResult>,
    },
    ProtocolMethod {
        name: INITIALIZED,
        direction: Direction::HostToExtension,
        kind: MethodKind::Notification,
        summary: "Ends the handshake; from now on either side may send anything.",
        timeout: None,
        params_schema: schema_of::<EmptyParams>,
        result_schema: schema_of::<()>,
    },
    ProtocolMethod {
        name: HOOK_RUN,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Asks the extension's handler of a hook; the result is that hook's output.",
        timeout: Some(HOOK_TIMEOUT_DEFAULT),
        params_schema: schema_of::<crate::hooks::HookPayload>,
        result_schema: schema_of::<HookOutput>,
    },
    ProtocolMethod {
        name: COMMAND_INVOKE,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Runs one of the extension's commands; the result goes back to the caller.",
        timeout: Some(COMMAND_TIMEOUT),
        params_schema: schema_of::<CommandInvokeParams>,
        result_schema: schema_of::<serde_json::Value>,
    },
    ProtocolMethod {
        name: PANEL_REQUEST,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Serves a request from one of the extension's panels; the result goes back to the panel.",
        timeout: Some(PANEL_REQUEST_TIMEOUT),
        params_schema: schema_of::<PanelRequestParams>,
        result_schema: schema_of::<serde_json::Value>,
    },
    ProtocolMethod {
        name: TOOL_CALL,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Runs one of the extension's model tools for an agent.",
        timeout: Some(TOOL_CALL_TIMEOUT),
        params_schema: schema_of::<ToolCallParams>,
        result_schema: schema_of::<serde_json::Value>,
    },
    ProtocolMethod {
        name: SETTINGS_MIGRATE,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Migrates settings written under an older settings version (migration runs only).",
        timeout: Some(SETTINGS_MIGRATE_TIMEOUT),
        params_schema: schema_of::<SettingsMigrateParams>,
        result_schema: schema_of::<SettingsMigrateResult>,
    },
    ProtocolMethod {
        name: CONTRIB_REQUEST,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Serves one of the phase-two UI mount points.",
        timeout: Some(CONTRIB_REQUEST_TIMEOUT),
        params_schema: schema_of::<ContribRequestParams>,
        result_schema: schema_of::<serde_json::Value>,
    },
    ProtocolMethod {
        name: SHUTDOWN,
        direction: Direction::HostToExtension,
        kind: MethodKind::Request,
        summary: "Asks the extension to clean up; `exit` follows.",
        timeout: Some(SHUTDOWN_GRACE),
        params_schema: schema_of::<EmptyParams>,
        result_schema: schema_of::<EmptyResult>,
    },
    ProtocolMethod {
        name: EVENT_DELIVER,
        direction: Direction::HostToExtension,
        kind: MethodKind::Notification,
        summary: "Delivers an event the extension subscribed to.",
        timeout: None,
        params_schema: schema_of::<crate::events::ExtensionEvent>,
        result_schema: schema_of::<()>,
    },
    ProtocolMethod {
        name: SETTINGS_CHANGED,
        direction: Direction::HostToExtension,
        kind: MethodKind::Notification,
        summary: "The user changed the extension's settings; carries all of them.",
        timeout: None,
        params_schema: schema_of::<crate::api::storage::SettingsValues>,
        result_schema: schema_of::<()>,
    },
    ProtocolMethod {
        name: LOCALE_CHANGED,
        direction: Direction::HostToExtension,
        kind: MethodKind::Notification,
        summary: "Codeg's interface language changed; carries the new one.",
        timeout: None,
        params_schema: schema_of::<LocaleChangedParams>,
        result_schema: schema_of::<()>,
    },
    ProtocolMethod {
        name: EXIT,
        direction: Direction::HostToExtension,
        kind: MethodKind::Notification,
        summary: "The process should exit now; stdin closes next.",
        timeout: None,
        params_schema: schema_of::<EmptyParams>,
        result_schema: schema_of::<()>,
    },
    ProtocolMethod {
        name: CANCEL_REQUEST,
        direction: Direction::Both,
        kind: MethodKind::Notification,
        summary: "The sender gives up on one of its requests.",
        timeout: None,
        params_schema: schema_of::<CancelParams>,
        result_schema: schema_of::<()>,
    },
];

/// The protocol method called `name`.
pub fn protocol_method(name: &str) -> Option<&'static ProtocolMethod> {
    PROTOCOL_METHODS.iter().find(|method| method.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn protocol_method_names_are_unique_and_disjoint_from_the_host_api() {
        let mut names = BTreeSet::new();
        for method in PROTOCOL_METHODS {
            assert!(names.insert(method.name), "duplicate {}", method.name);
            assert!(
                crate::api::Method::from_name(method.name).is_none(),
                "{} is also a host API method",
                method.name
            );
            assert_eq!(
                protocol_method(method.name).map(|m| m.name),
                Some(method.name)
            );
            if method.kind == MethodKind::Notification {
                assert_eq!(method.timeout, None, "{}", method.name);
            }
        }
        assert_eq!(
            names,
            BTreeSet::from([
                "$/cancelRequest",
                "command/invoke",
                "contrib/request",
                "event/deliver",
                "exit",
                "hook/run",
                "initialize",
                "initialized",
                "locale/changed",
                "panel/request",
                "settings/changed",
                "settings/migrate",
                "shutdown",
                "tool/call",
            ])
        );
    }

    #[test]
    fn protocol_timeouts_and_limits_match_the_plan() {
        assert_eq!(HANDSHAKE_TIMEOUT, Duration::from_secs(10));
        assert_eq!(HOOK_TIMEOUT_DEFAULT, Duration::from_secs(3));
        assert_eq!(HOOK_TIMEOUT_MAX, Duration::from_secs(10));
        assert_eq!(HOOK_CHAIN_BUDGET, Duration::from_secs(10));
        assert_eq!(COMMAND_TIMEOUT, Duration::from_secs(30));
        assert_eq!(PANEL_REQUEST_TIMEOUT, Duration::from_secs(30));
        assert_eq!(TOOL_CALL_TIMEOUT, Duration::from_secs(30));
        assert_eq!(SHUTDOWN_GRACE, Duration::from_secs(2));
        assert_eq!(MAX_IN_FLIGHT_CALLS, 32);
        assert_eq!(MAX_QUEUED_CALLS, 256);
        assert_eq!(EVENT_QUEUE_CAPACITY, 256);
        assert_eq!(LOG_RING_LINES, 500);
        assert_eq!(LOG_RING_BYTES, 256 * 1024);
        assert_eq!(MAX_MESSAGE_BYTES, 4 * 1024 * 1024);
        assert_eq!(CRASH_RESTART_DELAYS.len(), 3);
        assert!(HOOK_TIMEOUT_DEFAULT <= HOOK_TIMEOUT_MAX);
        assert!(HOOK_TIMEOUT_MAX <= HOOK_CHAIN_BUDGET);
    }

    #[test]
    fn protocol_every_method_has_schemas() {
        let mut generator = schemars::SchemaGenerator::default();
        for method in PROTOCOL_METHODS {
            let params = (method.params_schema)(&mut generator);
            assert!(params.as_object().is_some(), "{}", method.name);
            if method.kind == MethodKind::Request {
                let result = (method.result_schema)(&mut generator);
                assert!(result.as_object().is_some() || result.as_bool() == Some(true));
            }
        }
        let definitions = generator.definitions();
        for name in [
            "InitializeParams",
            "InitializeResult",
            "HookPayload",
            "HookOutput",
            "ExtensionEvent",
            "CancelParams",
        ] {
            assert!(definitions.contains_key(name), "{name}");
        }
    }
}
